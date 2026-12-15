// Only these exact UTF-8 declarations are admitted in caller Runtime plans.
// PROTOCOL.md lists the pins, and tests hash the declarations independently.
export const RUNTIME_FUNCTION_SHA256 = Object.freeze([
  "5642611a1b2f6289d347bf6b0182feca100bb1cd024a91730bf48236a9924689",
  "ac62bcd9e6db95e84a42a90a37f286117b8ce6d3b0760ae1d1083c084d96bba7",
]);

// The extension supplies these functions itself, only on isolated-world nodes.
export const HAS_FOCUS = "function() { return this.ownerDocument.hasFocus() && this.getRootNode().activeElement === this; }";
export const CHOOSE_OPTION = "function() { if (!(this instanceof HTMLOptionElement)) { throw new Error('target is not an option'); } const select = this.closest('select'); if (!select) { throw new Error('option has no select'); } const group = this.closest('optgroup'); if (this.disabled || select.disabled || (group && group.disabled)) { throw new Error('option, optgroup or select is disabled'); } const requested = select.multiple ? !this.selected : true; this.selected = requested; select.dispatchEvent(new Event('input', {bubbles:true})); select.dispatchEvent(new Event('change', {bubbles:true})); if (!select.isConnected || !Array.prototype.includes.call(select.options, this) || this.selected !== requested) { return {selectionConfirmed:false}; } return {selectionConfirmed:true, value:select.value, selectedIndex:select.selectedIndex}; }";
