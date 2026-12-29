// This isolated-world observer stays alive between debugger attachments. It never
// reads page text, field values or URLs. checked-edit.mjs, which runs in this
// same isolated world, reads the one field it edits and asks here for the
// attribution of its edit.
(() => {
  const previous = globalThis.__ckAgentSentinel;
  try {
    if (typeof previous?.isAlive === "function" && previous.isAlive()) return;
  } catch {}
  // Keep the original bindings so a new injection cannot make an orphan look live.
  const runtime = chrome.runtime;
  // randomUUID is secure-context-only; getRandomValues also works on HTTP.
  // Keep a cryptographically random identity even on an insecure document.
  const instance = typeof crypto.randomUUID === "function" ? crypto.randomUUID()
    : Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, "0")).join("");
  let documentId = instance;
  let restores = 0;
  let sequence = 0;
  let enabled = true;
  let activeMark;
  let lastStamp;
  const DEFAULT_STAMP_WINDOW_MS = 2;
  // Windows Chrome processes can sample the system clock up to a minute
  // apart while it slews. The agent's stamp is at least a second old. To
  // match it, a person's event would have to wait behind a page hung for
  // about a second, arrive after the mark, and have the same key or point.
  const MAX_STAMP_WINDOW_MS = 32;
  const MIN_STAMP_BACKDATE_MS = 1000;
  // As long as the worker waits for a command's reply (DEADLINES.reply in
  // errors.mjs). A page can take seconds between the events of one click, in
  // its own handlers or on a busy computer. Time isn't what tells the agent's
  // events apart, the stamp is. So this only bounds a mark whose close was lost.
  const MARK_LIFE_MS = 30000;
  // Only a worker with the probe's diagnostics opt-in asks, in its marks, for
  // stamp offsets and the miss code of unattributed events. Without it, history
  // carries no per-event timing of the person's input relative to the agent's
  // marks. The latest mark decides, so the opt-in also covers events after it.
  let diagnostics = false;
  const taskEnd = new MessageChannel();
  let nextAnchor = 0;
  taskEnd.port1.onmessage = ({ data }) => {
    if (activeMark?.anchor?.id === data) delete activeMark.anchor;
    if (activeMark?.edits?.id === data) delete activeMark.edits;
  };
  const interactions = [];
  // Chrome 152 and later convert the agent's CDP wall-clock stamp W when they
  // dispatch the event, with the browser's live clocks: the event happens on
  // the monotonic clock at W minus (wall clock - monotonic clock) at that
  // moment, and timeStamp counts from the document's time origin on the
  // monotonic clock. So the sentinel predicts timeStamp as W minus the live
  // Date.now() - performance.now(), read when the mark arrives, a few
  // milliseconds before dispatch. performance.timeOrigin, which revision 33
  // used, is fixed when the document is created: a sleep, a wall clock step or
  // hours of clock slewing since then shift it, and every agent event in that
  // tab then misses. Chrome 151 and earlier converted with an offset fixed
  // once per browser process instead; there, after a sleep, the agent's
  // events miss until Chrome restarts, which fails closed.
  //
  // Date.now() is floored to whole milliseconds, so the plain difference can
  // be up to 1 ms off (revision 32). Instead the offset is read where
  // Date.now() ticks over to the next millisecond. That tick happened after
  // the performance.now() read taken just before the last unchanged
  // Date.now() read, and before the performance.now() read just after the
  // changed one. A tick counts only when those two reads are at most 0.2 ms
  // apart, so a thread preempted anywhere between them cannot move the
  // offset by the length of the preemption. The error is then at most that
  // 0.2 ms plus Chrome's 100 microsecond rounding of performance.now(). Only
  // a change of exactly one millisecond is a tick; any other change is a wall
  // clock step. With no clean tick within 3 ms, this returns undefined and
  // the mark refuses its stamp, so the worker sends no input.
  const edgeOffset = () => {
    let before = performance.now();
    const start = before;
    let wall = Date.now();
    for (;;) {
      const now = performance.now();
      if (now - start > 3) return undefined;
      const next = Date.now();
      if (next !== wall) {
        const after = performance.now();
        if (next === wall + 1 && after - before <= 0.2) return next - after;
        wall = next;
      }
      before = now;
    }
  };
  const observationTime = (age = performance.now()) => performance.timeOrigin + age;
  const observation = () => {
    const age = performance.now();
    return { documentId, sequence, enabled, age, observedAt: observationTime(age), interactions: interactions.slice() };
  };
  const dropMark = () => {
    if (activeMark) clearTimeout(activeMark.timer);
    activeMark = undefined;
  };
  const teardown = () => {
    enabled = false;
    dropMark();
    taskEnd.port1.close();
    taskEnd.port2.close();
    for (const type of types) removeEventListener(type, observe, true);
    removeEventListener("pageshow", restore, true);
    // Invalidated bindings can throw even while removing a listener.
    try { runtime?.onMessage.removeListener(receive); } catch {}
    if (globalThis.__ckAgentSentinel === state) delete globalThis.__ckAgentSentinel;
  };
  const isAlive = () => {
    if (!enabled) return false;
    try { if (runtime?.id) return true; } catch {}
    teardown();
    return false;
  };
  const notify = () => {
    if (!isAlive()) return;
    try {
      runtime.sendMessage({ kind: "agent-interaction", ...observation() }).catch(() => {});
    } catch { teardown(); }
  };
  // Chrome can reuse its document ID when restoring an isolated world. The
  // old observation and its pending mark must not authorize more input.
  const restore = event => {
    if (!event.isTrusted || !event.persisted || !isAlive()) return;
    documentId = `${instance}:${++restores}`;
    sequence = 0;
    dropMark();
    interactions.length = 0;
    notify();
  };
  const focusedElement = () => {
    let node = document.activeElement;
    for (let depth = 0; node?.shadowRoot?.activeElement && depth < 64; depth++) node = node.shadowRoot.activeElement;
    return node;
  };
  const button = node => node?.localName === "button"
    || node?.localName === "input" && ["button", "submit", "reset", "image"].includes(node.type);
  const toggle = node => node?.localName === "input" && ["checkbox", "radio"].includes(node.type);
  const submit = node => node.localName === "button" && node.type === "submit"
    || node.localName === "input" && ["submit", "image"].includes(node.type);
  const enterTarget = node => {
    if (button(node) || ["a", "area"].includes(node?.localName) && node.hasAttribute("href")) return node;
    // Only the click of an implicit submission needs its exact button here. It
    // has the current time; one on the focused element has the key's stamp.
    if (node?.localName !== "input" || !["checkbox", "radio", "text", "search", "tel", "url", "email", "password", "date", "month", "week", "time", "datetime-local", "number"].includes(node.type)) return;
    const form = node?.form;
    if (!form) return;
    // Implicit submission chooses the first submit button in tree order with
    // this form owner. form.elements omits input[type=image].
    for (const candidate of form.getRootNode().querySelectorAll("button,input")) {
      if (submit(candidate) && candidate.form === form) return candidate.matches(":disabled") ? undefined : candidate;
    }
  };
  const bindTargets = (mark, focused, target) => {
    const elements = new Map();
    for (const expected of mark.expectations) {
      if (expected.target === "enter") elements.set(expected, enterTarget(focused));
      if (expected.target === "space" && (button(focused) || toggle(focused))) elements.set(expected, focused);
      if (expected.target === "range" && focused?.localName === "input" && focused.type === "range") elements.set(expected, focused);
      if (expected.target === "focus") elements.set(expected, focused);
      if (expected.target === "anchor") elements.set(expected, target);
    }
    return elements;
  };
  const fieldsMatch = (expected, event) => (expected.code === undefined || expected.code === event.code)
    && (expected.key === undefined || expected.key === event.key)
    && (expected.button === undefined || expected.button === event.button)
    && (expected.x === undefined || Math.abs(expected.x - Math.round(event.clientX)) <= 1 && Math.abs(expected.y - Math.round(event.clientY)) <= 1);
  const stampMatch = (mark, event) => mark.stamp !== undefined && event.timeStamp > 0
    && Math.abs(event.timeStamp - mark.stamp) <= mark.stampWindowMs;
  // When an event makes Chrome click something else, that click is trusted and
  // keeps the first event's timeStamp: a label's click on its control, Enter on
  // a link, Space on a summary. Neither a page nor a person can give an event
  // the agent's stamp. It must follow the agent's event directly.
  const echoes = (mark, expected, event) => expected.kind === "click" && (expected.echo || expected.detail === 0)
    && mark.last === sequence - 1 && stampMatch(mark, event);
  // A toolbar button often edits text with document.execCommand while the page
  // handles the click. That sends a trusted `input` without a `beforeinput`,
  // still in the task of the agent's event. What a person types, pastes, drops
  // or dictates has a `beforeinput` first, which ends the chain.
  const pageEdit = (mark, event) => event.type === "input" && typeof event.inputType === "string"
    && mark.edits?.sequence === sequence - 1;
  // Probe diagnostics only (see `diagnostics`): name the first rule an
  // unattributed event failed, and how far its timeStamp was from the mark's
  // stamp, in tenths of a millisecond. Neither carries page content.
  const diagnosticOffset = (mark, event) => diagnostics && mark.stamp !== undefined && event.timeStamp > 0
    ? { offsetTenthsMs: Math.max(-600000, Math.min(600000, Math.round((event.timeStamp - mark.stamp) * 10))) } : {};
  const missed = (mark, event) => {
    const offset = diagnosticOffset(mark, event);
    const declared = mark.expectations.filter(expected => expected.kind === event.type);
    if (!declared.length) return { miss: "undeclared", ...offset };
    const fitting = declared.filter(expected => fieldsMatch(expected, event));
    if (!fitting.length) return { miss: "fields", ...offset };
    if (fitting.some(expected => !expected.anchor)) return { miss: "stamp", ...offset };
    return { miss: mark.anchor ? "derived" : "no_anchor", ...offset };
  };
  const derivedMatch = (anchor, expected, event) => anchor?.event.type === expected.anchor
    && anchor.sequence === sequence - 1 && !anchor.event.defaultPrevented
    && (event.type !== "input" || !expected.requiresBeforeInput || (anchor.beforeInput && !anchor.beforeInput.defaultPrevented))
    && (!expected.inputTypes || expected.inputTypes.includes(event.inputType ?? null))
    && (expected.data === undefined || event.data === expected.data);
  // A checked edit runs in one synchronous task, between `run` below setting and
  // clearing `target`. No event of the person can arrive in that time, so a
  // trusted `input` on that element is the edit's own.
  const checkedEdit = event => {
    const target = activeMark?.edit?.target;
    return !!target && performance.now() < activeMark.expires && event.type === "input"
      && typeof event.inputType === "string" && event.composedPath()[0] === target;
  };
  const match = event => {
    if (activeMark && performance.now() >= activeMark.expires) dropMark();
    const mark = activeMark;
    if (!mark) return diagnostics ? { miss: "no_mark" } : {};
    const target = event.composedPath?.()[0] ?? event.target;
    if (pageEdit(mark, event)) {
      mark.last = mark.edits.sequence = sequence;
      delete mark.anchor;
      return { agent: mark.id };
    }
    const index = mark.expectations.findIndex(expected => expected.kind === event.type && fieldsMatch(expected, event)
      && (expected.detail === undefined || event.detail === expected.detail)
      && (echoes(mark, expected, event) || !expected.echo
        && (expected.target === undefined || target && mark.anchor?.elements.get(expected) === target)
        && (expected.anchor ? derivedMatch(mark.anchor, expected, event) : stampMatch(mark, event))));
    if (index < 0) {
      const miss = diagnostics ? missed(mark, event) : {};
      delete mark.anchor;
      delete mark.edits;
      return miss;
    }
    const [expected] = mark.expectations.splice(index, 1);
    mark.last = sequence;
    if (mark.pageEdits) {
      mark.edits = { id: ++nextAnchor, sequence };
      taskEnd.port2.postMessage(mark.edits.id);
    }
    if (expected.anchor) {
      // Enter activation ends its chain. An implicit submit can follow
      // beforeinput, but it does not then insert a line break in the field.
      if (expected.target === "enter") {
        delete mark.anchor;
      } else if (mark.anchor) {
        mark.anchor.sequence = sequence;
        if (event.type === "beforeinput") mark.anchor.beforeInput = event;
      }
    } else {
      delete mark.anchor;
      if (mark.expectations.some(expected => expected.anchor === event.type)) {
        mark.anchor = { id: ++nextAnchor, event, sequence, elements: bindTargets(mark, focusedElement(), target) };
        taskEnd.port2.postMessage(mark.anchor.id);
      }
    }
    return { agent: mark.id, ...(!expected.anchor && diagnosticOffset(mark, event)) };
  };
  const observe = (event) => {
    if (!event.isTrusted || !isAlive()) return;
    // Chrome sends this `input` for every change of a checkbox or radio, also
    // when a page's script clicks it, which it may do at any time. A person's
    // change comes with a trusted `click`, or the press or key before it, and
    // those count. So this event alone says nothing about a person.
    if (event.type === "input" && toggle(event.composedPath?.()[0] ?? event.target)) return;
    const edit = activeMark?.edit;
    const own = checkedEdit(event);
    // Chrome sends an `input` for every line of the edit. A run of them is one
    // entry, so that many lines can't push the person's events out of the history.
    if (own && edit.recorded === sequence) return;
    sequence += 1;
    const outcome = own ? { agent: activeMark.id } : match(event);
    if (own) edit.recorded = sequence;
    else if (edit?.target) edit.mixed = true;
    // Matching fields and element references die with the mark. History keeps
    // only the fact that a declared event was consumed or, for the probe, the
    // closed code and stamp offset of the rule it missed, never the event's data.
    interactions.push({ sequence, at: observationTime(), kind: event.type, ...outcome });
    if (interactions.length > 256) interactions.shift();
    notify();
  };
  const types = ["pointerdown", "pointerup", "mousedown", "mouseup", "click", "dblclick", "keydown", "keypress", "keyup", "beforeinput", "input", "wheel", "touchstart", "touchend"];
  for (const type of types) addEventListener(type, observe, { capture: true, passive: true });
  addEventListener("pageshow", restore, { capture: true, passive: true });
  const receive = (message, sender, reply) => {
    if (!isAlive() || sender.id !== runtime.id || !message || message.kind !== "agent-sentinel") return;
    if (message.operation === "mark" || message.operation === "close") {
      if (sender.tab || message.documentId !== documentId || typeof message.mark !== "string") return;
      if (message.operation === "close") {
        if (activeMark?.id === message.mark) dropMark();
        reply(true);
        return;
      }
      if (!Array.isArray(message.expectations)) return;
      dropMark();
      diagnostics = message.diagnostics === true;
      const age = performance.now();
      const stampWindowMs = Number.isFinite(message.stampWindowMs)
        && message.stampWindowMs >= DEFAULT_STAMP_WINDOW_MS && message.stampWindowMs <= MAX_STAMP_WINDOW_MS
        ? message.stampWindowMs : DEFAULT_STAMP_WINDOW_MS;
      const wallStamp = Math.round(message.timestamp * 1000);
      const wall = Date.now();
      const offset = Number.isFinite(message.timestamp) ? edgeOffset() : undefined;
      const stamp = offset === undefined ? NaN : message.timestamp * 1000 - offset;
      const valid = Number.isFinite(stamp) && stamp > stampWindowMs && wall - wallStamp >= MIN_STAMP_BACKDATE_MS
        && (!lastStamp || wallStamp - lastStamp.wallStamp >= stampWindowMs + lastStamp.stampWindowMs + 1);
      if (valid) lastStamp = { wallStamp, stampWindowMs };
      const mark = { id: message.mark, stamp: valid ? stamp : undefined, stampWindowMs, expectations: message.expectations, pageEdits: message.pageEdits === true, edit: message.edit === true ? { sequence } : undefined, expires: age + MARK_LIFE_MS };
      activeMark = mark;
      mark.timer = setTimeout(() => { if (activeMark === mark) dropMark(); }, MARK_LIFE_MS);
      reply({ ...observation(), age, mark: mark.id, stampAccepted: valid });
      return;
    }
    if (message.operation === "disable") teardown();
    reply(observation());
  };
  // The page can't reach this world, and the mark's identity comes only from the
  // extension's own call. `ready` holds until an edit has used the mark, and only
  // while nothing at all was observed since the mark was acknowledged.
  const ready = ({ mark, documentId: expected, sequence: at } = {}) => {
    const edit = isAlive() && activeMark?.id === mark ? activeMark.edit : undefined;
    return !!edit && !edit.used && performance.now() < activeMark.expires
      && expected === documentId && at === sequence && edit.sequence === sequence;
  };
  // Returns undefined without running `write` if the mark doesn't allow it.
  // Otherwise returns whether every event of the write was the write's own.
  const run = (request, target, write) => {
    if (!ready(request)) return undefined;
    const mark = activeMark;
    const { edit } = mark;
    edit.used = true;
    edit.target = target;
    try { write(); } finally { edit.target = undefined; }
    return isAlive() && activeMark === mark && performance.now() < mark.expires
      && !edit.mixed && edit.recorded === sequence;
  };
  const state = { isAlive, edit: { ready, run } };
  globalThis.__ckAgentSentinel = state;
  if (!isAlive()) return;
  try {
    runtime.onMessage.addListener(receive);
    notify();
  } catch { teardown(); }
})();
