// Only these exact UTF-8 declarations are admitted in caller Runtime plans.
// PROTOCOL.md lists the pins, and tests hash the declarations independently.
export const RUNTIME_FUNCTION_SHA256 = Object.freeze([
  "5642611a1b2f6289d347bf6b0182feca100bb1cd024a91730bf48236a9924689",
  "ac62bcd9e6db95e84a42a90a37f286117b8ce6d3b0760ae1d1083c084d96bba7",
]);

// The extension supplies these functions itself, only on isolated-world nodes.
export const HAS_FOCUS = "function() { return this.ownerDocument.hasFocus() && this.getRootNode().activeElement === this; }";
// A page may answer a key by moving the focus, for example from a menu's button
// into the menu. So whether the key reached its element is seen when it arrives:
// this checks the focus and then notes where the next trusted keydown lands. It
// runs in the isolated world of the focus checks, which the page can't reach.
export const WATCH_KEY = `function() {
  if (!this.ownerDocument.hasFocus() || this.getRootNode().activeElement !== this) return false;
  const watch = globalThis.__ckKeyWatch = { target: this, received: false };
  const listener = event => {
    if (!event.isTrusted) return;
    removeEventListener("keydown", listener, true);
    watch.received = event.composedPath()[0] === this;
  };
  addEventListener("keydown", listener, { capture: true, passive: true });
  return true;
}`;
export const CONFIRM_KEY = `function() {
  const watch = globalThis.__ckKeyWatch;
  return watch?.target === this && watch.received
    || this.ownerDocument.hasFocus() && this.getRootNode().activeElement === this;
}`;
export const LINE_BREAK_FOCUS = `function() {
  if (!this.ownerDocument.hasFocus() || this.getRootNode().activeElement !== this) return false;
  if (this instanceof HTMLInputElement) return "single_line";
  return this instanceof HTMLTextAreaElement || this.isContentEditable === true ? "multiline" : false;
}`;
// Blink subtracts one step for ArrowDown on a default horizontal range. Only
// use simple integer bounds and a unit step, so clamping cannot erase the edit.
export const RANGE_DOWN_FOCUS = `function() {
  if (!this.ownerDocument.hasFocus() || this.getRootNode().activeElement !== this) return false;
  if (!(this instanceof HTMLInputElement) || this.type !== "range" || this.matches(":disabled")
      || this.readOnly || this.list !== null || !["", "1"].includes(this.step)) return true;
  const { direction, writingMode, appearance } = getComputedStyle(this);
  if (direction !== "ltr" || writingMode !== "horizontal-tb" || appearance !== "auto") return true;
  const integer = (attribute, fallback) => attribute === "" ? fallback
    : /^-?(?:0|[1-9][0-9]*)$/.test(attribute) ? Number(attribute) : NaN;
  const min = integer(this.min, 0), max = integer(this.max, 100), value = this.valueAsNumber;
  return [min, max, value].every(n => Number.isInteger(n) && Math.abs(n) <= 2147483647)
    && value > min && value <= max ? "can_step_down" : true;
}`;
export const CONFIRM_TAB_FOCUS = `function() {
  if (document.hasFocus() !== true || this.ownerDocument !== document || this.isConnected !== true) return false;
  // The original node can reveal its own shadow roots, including closed ones.
  const originalRoots = new Map();
  for (let root = this.getRootNode(); root instanceof ShadowRoot; root = root.host.getRootNode()) {
    originalRoots.set(root.host, root);
  }
  let active = document.activeElement;
  while (active instanceof Element && active.ownerDocument === document && active.isConnected === true) {
    if (active === document.body || active === document.documentElement
        || ["frame", "iframe", "fencedframe", "object", "embed", "portal"].includes(active.localName)) return false;
    const root = active.shadowRoot ?? originalRoots.get(active);
    const deeper = root?.activeElement;
    if (deeper) {
      active = deeper;
      continue;
    }
    if (active === this) return true;
    // At a different opaque author shadow host, activeElement may represent
    // a focused descendant (even a frame owner), not focus on the host itself.
    if (!root && active.namespaceURI === "http://www.w3.org/1999/xhtml"
        && (active.localName.includes("-") || ["article", "aside", "blockquote", "div", "footer", "h1", "h2", "h3",
          "h4", "h5", "h6", "header", "main", "nav", "p", "section", "span"].includes(active.localName))) return false;
    return active.matches(":focus");
  }
  return false;
}`;
export const CHOOSE_OPTION = "function(select) { if (!(this instanceof HTMLOptionElement)) { throw new Error('target is not an option'); } if (!(select instanceof HTMLSelectElement) || !select.isConnected || this.closest('select') !== select || !Array.prototype.includes.call(select.options, this)) { throw new Error('option is not in the approved select'); } const group = this.closest('optgroup'); if (this.disabled || select.disabled || (group && group.disabled)) { throw new Error('option, optgroup or select is disabled'); } const requested = select.multiple ? !this.selected : true; this.selected = requested; select.dispatchEvent(new Event('input', {bubbles:true})); select.dispatchEvent(new Event('change', {bubbles:true})); if (!select.isConnected || !Array.prototype.includes.call(select.options, this) || this.selected !== requested) { return {selectionConfirmed:false}; } return {selectionConfirmed:true, value:select.value, selectedIndex:select.selectedIndex}; }";

// Old services send no select ID. Only a negotiated older contract can use this helper.
export const LEGACY_CHOOSE_OPTION = "function() { if (!(this instanceof HTMLOptionElement)) { throw new Error('target is not an option'); } const select = this.closest('select'); if (!select) { throw new Error('option has no select'); } const group = this.closest('optgroup'); if (this.disabled || select.disabled || (group && group.disabled)) { throw new Error('option, optgroup or select is disabled'); } const requested = select.multiple ? !this.selected : true; this.selected = requested; select.dispatchEvent(new Event('input', {bubbles:true})); select.dispatchEvent(new Event('change', {bubbles:true})); if (!select.isConnected || !Array.prototype.includes.call(select.options, this) || this.selected !== requested) { return {selectionConfirmed:false}; } return {selectionConfirmed:true, value:select.value, selectedIndex:select.selectedIndex}; }";
