// This isolated-world observer stays alive between debugger attachments. It never
// reads page text, field values or URLs.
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
  const taskEnd = new MessageChannel();
  let nextAnchor = 0;
  taskEnd.port1.onmessage = ({ data }) => {
    if (activeMark?.anchor?.id === data) delete activeMark.anchor;
  };
  const interactions = [];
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
    if (node?.localName !== "input" || !["text", "search", "tel", "url", "email", "password", "date", "month", "week", "time", "datetime-local", "number"].includes(node.type)) return;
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
      if (expected.target === "toggle" && toggle(focused)) elements.set(expected, focused);
      if (expected.target === "range" && focused?.localName === "input" && focused.type === "range") elements.set(expected, focused);
      if (expected.target === "focus") elements.set(expected, focused);
      if (expected.target === "anchor") elements.set(expected, target);
    }
    return elements;
  };
  const derivedMatch = (anchor, expected, event) => anchor?.event.type === expected.anchor
    && anchor.sequence === sequence - 1 && !anchor.event.defaultPrevented
    && (event.type !== "input" || !expected.requiresBeforeInput || (anchor.beforeInput && !anchor.beforeInput.defaultPrevented))
    && (!expected.inputTypes || expected.inputTypes.includes(event.inputType ?? null))
    && (expected.data === undefined || event.data === expected.data)
    && (expected.detail === undefined || event.detail === expected.detail);
  const match = event => {
    if (activeMark && performance.now() >= activeMark.expires) dropMark();
    const mark = activeMark;
    if (!mark) return;
    const target = event.composedPath?.()[0] ?? event.target;
    const index = mark.expectations.findIndex(expected => expected.kind === event.type
      && (expected.code === undefined || expected.code === event.code)
      && (expected.key === undefined || expected.key === event.key)
      && (expected.button === undefined || expected.button === event.button)
      && (expected.x === undefined || Math.abs(expected.x - Math.round(event.clientX)) <= 1 && Math.abs(expected.y - Math.round(event.clientY)) <= 1)
      && (expected.target === undefined || target && mark.anchor?.elements.get(expected) === target)
      && (expected.anchor ? derivedMatch(mark.anchor, expected, event)
        : mark.stamp !== undefined && event.timeStamp > 0 && Math.abs(event.timeStamp - mark.stamp) <= 2));
    if (index < 0) {
      delete mark.anchor;
      return;
    }
    const [expected] = mark.expectations.splice(index, 1);
    if (expected.anchor) {
      // Enter activation ends its chain. An implicit submit can follow
      // beforeinput, but it does not then insert a line break in the field.
      if (expected.target === "enter") {
        delete mark.anchor;
      } else {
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
    return mark.id;
  };
  const observe = (event) => {
    if (!event.isTrusted || !isAlive()) return;
    sequence += 1;
    const agent = match(event);
    // Matching fields and element references die with the mark. History keeps
    // only the fact that a declared event was consumed, not the event's data.
    interactions.push({ sequence, at: observationTime(), kind: event.type, ...(agent !== undefined ? { agent } : {}) });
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
      const age = performance.now();
      const wallStamp = Math.round(message.timestamp * 1000);
      const wall = Date.now();
      const stamp = wallStamp - (wall - age);
      const valid = Number.isFinite(stamp) && stamp > 2 && wall - wallStamp >= 1000
        && (lastStamp === undefined || wallStamp - lastStamp >= 5);
      if (valid) lastStamp = wallStamp;
      const mark = { id: message.mark, stamp: valid ? stamp : undefined, expectations: message.expectations, expires: age + 1000 };
      activeMark = mark;
      mark.timer = setTimeout(() => { if (activeMark === mark) dropMark(); }, 1000);
      reply({ ...observation(), age, mark: mark.id, stampAccepted: valid });
      return;
    }
    if (message.operation === "disable") teardown();
    reply(observation());
  };
  const state = { isAlive };
  globalThis.__ckAgentSentinel = state;
  if (!isAlive()) return;
  try {
    runtime.onMessage.addListener(receive);
    notify();
  } catch { teardown(); }
})();
