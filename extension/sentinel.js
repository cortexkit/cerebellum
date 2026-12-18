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
  const documentId = typeof crypto.randomUUID === "function" ? crypto.randomUUID()
    : Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, "0")).join("");
  let sequence = 0;
  let enabled = true;
  let activeMark;
  const interactions = [];
  const now = () => performance.timeOrigin + performance.now();
  const observation = () => ({ documentId, sequence, enabled, observedAt: now(), interactions: interactions.slice() });
  const dropMark = () => {
    if (activeMark) clearTimeout(activeMark.timer);
    activeMark = undefined;
  };
  const teardown = () => {
    enabled = false;
    dropMark();
    for (const type of types) removeEventListener(type, observe, true);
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
  const focusedElement = () => {
    let node = document.activeElement;
    for (let depth = 0; node?.shadowRoot?.activeElement && depth < 64; depth++) node = node.shadowRoot.activeElement;
    return node;
  };
  const button = node => node?.localName === "button"
    || node?.localName === "input" && ["button", "submit", "reset", "image"].includes(node.type);
  const toggle = node => node?.localName === "input" && ["checkbox", "radio"].includes(node.type);
  const isValueControl = node => node?.localName === "select" || node?.localName === "input"
    && ["range", "number", "date", "datetime-local", "month", "week", "time"].includes(node.type);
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
  const bindFocus = mark => {
    mark.focused = focusedElement();
    for (const expected of mark.expectations) {
      if (expected.target === "enter") expected.element = enterTarget(mark.focused);
      if (expected.target === "space") expected.element = button(mark.focused) || toggle(mark.focused) ? mark.focused : undefined;
      if (expected.target === "value") expected.element = isValueControl(mark.focused) ? mark.focused : undefined;
      if (expected.target === "focus") expected.element = mark.focused;
    }
  };
  const match = event => {
    if (activeMark && performance.now() >= activeMark.expires) dropMark();
    const mark = activeMark;
    if (!mark) return;
    const index = mark.expectations.findIndex(expected => expected.kind === event.type
      && (expected.code === undefined || expected.code === event.code)
      && (expected.button === undefined || expected.button === event.button)
      && (expected.x === undefined || Math.abs(expected.x - Math.round(event.clientX)) <= 1 && Math.abs(expected.y - Math.round(event.clientY)) <= 1)
      && (expected.target === undefined || expected.element && expected.element === (event.composedPath?.()[0] ?? event.target)));
    if (index < 0) return;
    mark.expectations.splice(index, 1);
    if (event.type === "keydown" && mark.focus === "keydown") bindFocus(mark);
    return mark.id;
  };
  const observe = (event) => {
    if (!event.isTrusted || !isAlive()) return;
    sequence += 1;
    const agent = match(event);
    // Matching fields and element references die with the mark. History keeps
    // only the fact that a declared event was consumed, not the event's data.
    interactions.push({ sequence, at: now(), kind: event.type, ...(agent !== undefined ? { agent } : {}) });
    if (interactions.length > 256) interactions.shift();
    notify();
  };
  const types = ["pointerdown", "pointerup", "mousedown", "mouseup", "click", "dblclick", "keydown", "keyup", "beforeinput", "input", "wheel", "touchstart", "touchend"];
  for (const type of types) addEventListener(type, observe, { capture: true, passive: true });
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
      const mark = { id: message.mark, expectations: message.expectations, focus: message.focus, expires: performance.now() + 1000 };
      if (mark.focus === "receipt") bindFocus(mark);
      activeMark = mark;
      mark.timer = setTimeout(() => { if (activeMark === mark) dropMark(); }, 1000);
      reply({ ...observation(), mark: mark.id });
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
