import { readFile } from "node:fs/promises";
import vm from "node:vm";

const source = await readFile(new URL("../sentinel.js", import.meta.url), "utf8");

export function sentinel({ documentId = "document-one", onInteraction = () => {}, randomUUIDAvailable = true, documentAgeMs = 60000 } = {}) {
  const handlers = new Map();
  const runtimes = [];
  let clock = 0;
  const timers = new Map();
  let nextTimer = 0;
  const messages = [];
  let randomValuesCalls = 0;
  const tasks = [];
  const clockOrigin = Date.now() - documentAgeMs;
  let sampledAge = documentAgeMs;
  // Moves the renderer's wall clock without moving its monotonic clock, as a
  // system clock resynchronization or a sleep does after the document starts.
  let wallSkew = 0;
  const monotonic = () => (sampledAge = Date.now() - clockOrigin + clock);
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
    Date: { now: () => clockOrigin + sampledAge + wallSkew },
    // Like Chrome's, the time origin stays fixed for the document's lifetime.
    performance: { timeOrigin: clockOrigin, now: monotonic },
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
    event(event) {
      if (!("timeStamp" in event)) event.timeStamp = monotonic();
      for (const fn of [...(handlers.get(event.type) ?? [])]) fn(event);
      return event;
    },
    // Chrome converts a CDP stamp with an offset it fixed earlier, so a later
    // wall-clock skew does not move the event's timeStamp.
    eventTimestamp(timestamp) { return Math.round(timestamp * 1000) - clockOrigin; },
    skewWall(ms) { wallSkew += ms; },
    get age() { return monotonic(); },
    nextTask() { for (const fn of tasks.splice(0)) fn(); },
    focus(element) { context.document.activeElement = element; },
    advance(ms) {
      clock += ms;
      for (const [id, timer] of timers) if (timer.at <= clock) { timers.delete(id); timer.fn(); }
    },
    send(operation, fields = {}, sender = { id: "extension-id" }) {
      let result;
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
