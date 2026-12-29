import { readFile } from "node:fs/promises";
import vm from "node:vm";

const source = await readFile(new URL("../sentinel.js", import.meta.url), "utf8");

export function sentinel({ documentId = "document-one", onInteraction = () => {}, randomUUIDAvailable = true, documentAgeMs = 60000, wallFractionMs = 0, globals = {} } = {}) {
  const handlers = new Map();
  const runtimes = [];
  let clock = 0;
  const timers = new Map();
  let nextTimer = 0;
  const messages = [];
  let randomValuesCalls = 0;
  const tasks = [];
  // Fake clocks. `ticks` is the monotonic clock in milliseconds since the
  // document's time origin, which performance.now() returns unrounded. The
  // wall clock is clockOrigin + ticks + wallOffset, and Date.now() floors it
  // to whole milliseconds like Chrome. wallFractionMs puts the wall clock
  // that far past a millisecond edge when the monotonic clock is on one.
  // Time follows the host's Date.now() only when a test calls into the
  // fixture, less any steps made with stepWall. Within one call into the
  // sentinel, time moves only by `clocks.performanceReadMs` per
  // performance.now() read and by whatever `clocks.onRead` returns, never by
  // the host's real time, so the sentinel's measurement of the clocks is
  // deterministic.
  const clockOrigin = Date.now() - documentAgeMs;
  let ticks = documentAgeMs;
  let wallSteps = 0;
  const wallOffset = () => wallFractionMs + wallSteps;
  const clocks = {
    performanceReadMs: 1 / 16,
    // When set, Date.now() returns this value, as a stalled wall clock would.
    frozenWall: undefined,
    // Called after each clock read with "date" or "performance" and the value
    // read; returns extra milliseconds that pass before the next read, as when
    // the thread is preempted.
    onRead: undefined,
  };
  const sync = () => { ticks = Math.max(ticks, Date.now() - clockOrigin - wallSteps + clock); };
  const read = (kind, value) => {
    ticks += (kind === "performance" ? clocks.performanceReadMs : 0) + (clocks.onRead?.(kind, value) ?? 0);
    return value;
  };
  const monotonic = () => { sync(); return ticks; };
  const runtime = () => {
    const listeners = new Set();
    const value = { id: "extension-id", sendMessage(message) {
      const copy = structuredClone(message);
      messages.push(copy);
      onInteraction(copy);
      return Promise.resolve();
    }, onMessage: { listeners, addListener(fn) { listeners.add(fn); }, removeListener(fn) { listeners.delete(fn); } } };
    runtimes.push(value);
    return value;
  };
  const context = {
    crypto: { ...(randomUUIDAvailable ? { randomUUID: () => documentId } : {}), getRandomValues: bytes => { randomValuesCalls++; bytes.fill(0x5a); return bytes; } },
    Date: { now: () => read("date", clocks.frozenWall ?? clockOrigin + Math.floor(ticks + wallOffset())) },
    // Like Chrome's, the time origin is the wall clock when the document was
    // created and stays fixed for the document's lifetime.
    performance: { timeOrigin: clockOrigin + wallFractionMs, now: () => read("performance", ticks) },
    MessageChannel: class {
      port1 = { close() {} };
      port2 = { postMessage: value => tasks.push(() => this.port1.onmessage?.({ data: value })), close() {} };
    },
    document: { activeElement: null },
    setTimeout(fn, ms) { timers.set(++nextTimer, { fn, at: clock + ms }); return nextTimer; },
    clearTimeout(id) { timers.delete(id); },
    addEventListener(type, fn) {
      if (!handlers.has(type)) handlers.set(type, new Set());
      handlers.get(type).add(fn);
    },
    removeEventListener(type, fn) { handlers.get(type)?.delete(fn); },
    chrome: { runtime: runtime() },
    ...globals,
  };
  vm.createContext(context);
  const install = ({ reload = false } = {}) => {
    if (reload) context.chrome.runtime = runtime();
    vm.runInContext(source, context);
  };
  install();
  return {
    messages,
    install,
    get runtime() { return context.chrome.runtime; },
    get marker() { return context.__ckAgentSentinel; },
    set marker(value) { context.__ckAgentSentinel = value; },
    clocks,
    event(event) {
      sync();
      if (!("timeStamp" in event)) event.timeStamp = ticks;
      for (const fn of [...(handlers.get(event.type) ?? [])]) fn(event);
      return event;
    },
    // Calls a function of the extension in this world, as Runtime.callFunctionOn does.
    call(declaration, self, ...args) { sync(); return vm.runInContext(`(${declaration})`, context).apply(self, args); },
    // Chrome 152 and later convert a CDP stamp at dispatch with the live wall
    // and monotonic clocks, unrounded, so the event's timeStamp is the stamp
    // minus the current wall-to-monotonic offset.
    eventTimestamp(timestamp) { return timestamp * 1000 - clockOrigin - wallOffset(); },
    // Moves the wall clock without moving the monotonic clock, for every
    // Chrome process at once, as a sleep or a system clock step does. The
    // worker reads the host's Date.now(), so a test that runs the worker
    // moves that by the same amount; the fixture's monotonic clock then
    // stays continuous.
    stepWall(ms) { wallSteps += ms; },
    // How far the true wall clock is past its last whole millisecond.
    get wallFraction() { return (((ticks + wallOffset()) % 1) + 1) % 1; },
    get age() { return monotonic(); },
    nextTask() { sync(); for (const fn of tasks.splice(0)) fn(); },
    focus(element) { context.document.activeElement = element; },
    advance(ms) {
      clock += ms;
      sync();
      for (const [id, timer] of timers) if (timer.at <= clock) { timers.delete(id); timer.fn(); }
    },
    send(operation, fields = {}, sender = { id: "extension-id" }) {
      let result;
      sync();
      for (const fn of context.chrome.runtime.onMessage.listeners) {
        fn(structuredClone({ ...fields, kind: "agent-sentinel", operation }), sender, value => { result = structuredClone(value); });
      }
      return result;
    },
    get listeners() { return [...handlers.values()].reduce((count, listeners) => count + listeners.size, 0); },
    get messageListeners() { return runtimes.reduce((count, runtime) => count + runtime.onMessage.listeners.size, 0); },
    get randomValuesCalls() { return randomValuesCalls; },
  };
}
