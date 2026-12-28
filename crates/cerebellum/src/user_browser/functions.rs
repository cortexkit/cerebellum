//! Fixed DOM functions pinned by the extension protocol. The extension runs
//! focus checks, option selection and the press guard internally rather than
//! in plans supplied by the caller.
//! Never interpolate page or typed text into a declaration; CDP parameters
//! carry object identities and text separately. Whitespace is part of each digest.

#[cfg(test)]
pub(super) const SELECT: &str = "function() { if (typeof this.select === 'function') { this.select(); } else { const range = this.ownerDocument.createRange(); range.selectNodeContents(this); const selection = this.ownerDocument.getSelection(); selection.removeAllRanges(); selection.addRange(range); } }";
pub(super) const APPEND_CARET: &str = "function() { if (typeof this.setSelectionRange === 'function') { const end = this.value.length; this.setSelectionRange(end, end); } else { const range = this.ownerDocument.createRange(); range.selectNodeContents(this); range.collapse(false); const selection = this.ownerDocument.getSelection(); selection.removeAllRanges(); selection.addRange(range); } return true; }";
#[cfg(test)]
pub(super) const HAS_FOCUS: &str = "function() { return this.ownerDocument.hasFocus() && this.getRootNode().activeElement === this; }";
#[cfg(test)]
const CHOOSE_OPTION: &str = "function(select) { if (!(this instanceof HTMLOptionElement)) { throw new Error('target is not an option'); } if (!(select instanceof HTMLSelectElement) || !select.isConnected || this.closest('select') !== select || !Array.prototype.includes.call(select.options, this)) { throw new Error('option is not in the approved select'); } const group = this.closest('optgroup'); if (this.disabled || select.disabled || (group && group.disabled)) { throw new Error('option, optgroup or select is disabled'); } const requested = select.multiple ? !this.selected : true; this.selected = requested; select.dispatchEvent(new Event('input', {bubbles:true})); select.dispatchEvent(new Event('change', {bubbles:true})); if (!select.isConnected || !Array.prototype.includes.call(select.options, this) || this.selected !== requested) { return {selectionConfirmed:false}; } return {selectionConfirmed:true, value:select.value, selectedIndex:select.selectedIndex}; }";
pub(crate) const LABELLED_CHOOSE_OPTION: &str = r#"function(select, expectedLabel) { if (!(this instanceof HTMLOptionElement)) { throw new Error('target is not an option'); } if (!(select instanceof HTMLSelectElement) || !select.isConnected || this.closest('select') !== select || !Array.prototype.includes.call(select.options, this)) { throw new Error('option is not in the approved select'); } const group = this.closest('optgroup'); if (this.disabled || select.disabled || (group && group.disabled)) { throw new Error('option, optgroup or select is disabled'); } const label = (this.getAttribute('label') || this.text).split(/[ \t\n\r\f]+/).filter(Boolean).join(' '); if (label !== expectedLabel) { return {optionLabelChanged:true, optionLabel:Array.from(label.slice(0, 162)).slice(0, 81).join('')}; } const requested = select.multiple ? !this.selected : true; this.selected = requested; select.dispatchEvent(new Event('input', {bubbles:true})); select.dispatchEvent(new Event('change', {bubbles:true})); if (!select.isConnected || !Array.prototype.includes.call(select.options, this) || this.selected !== requested) { return {selectionConfirmed:false}; } return {selectionConfirmed:true, value:select.value, selectedIndex:select.selectedIndex}; }"#;
/// The element at a point of a page, through the open shadow roots of web components.
pub(crate) const ELEMENT_AT: &str = r#"function(x, y) {
  let node = document.elementFromPoint(x, y);
  for (let depth = 0; node?.shadowRoot && depth < 64; depth++) {
    const root = node.shadowRoot;
    const inner = root.elementFromPoint(x, y);
    if (inner && inner !== node) {
      node = inner;
      continue;
    }
    // For text that a component shows, both name the component. A press goes to
    // the slot that shows it, which often stands in a button of the component.
    if (root.elementsFromPoint(x, y)[0] === node) break;
    const text = [...node.childNodes].find(child => child.nodeType === 3 && child.assignedSlot);
    return text?.assignedSlot ?? node;
  }
  return node;
}"#;
// An earlier window capture listener can see the event before this listener.
// A rejected event does not reach the control or run its default action.
pub(crate) const PRESS_GUARD: &str = r#"function(mode, x, y, alternate, seen) {
  const receipts = globalThis.__ckPressReceipts ??= new WeakMap();
  if (mode === "read") {
    const receipt = receipts.get(this);
    receipt?.stop?.();
    receipts.delete(this);
    // Without its stopped release, a press can still become a click on the page.
    if (receipt?.result === "stopped" && !receipt.released) return "unseen";
    if (receipt && receipt.result !== "unseen") return receipt.result;
    if (receipt?.ownControls && this.isConnected) return "reached";
    return this.isConnected ? "unseen" : "gone";
  }
  const view = this.ownerDocument.defaultView;
  if (!view || !this.isConnected || alternate && alternate.ownerDocument !== this.ownerDocument) return false;
  globalThis.__ckStopPress?.();
  const types = ["pointerdown", "mousedown", "pointerup", "mouseup", "click", "auxclick"];
  const controlRoles = "button checkbox combobox link listbox menuitem menuitemcheckbox menuitemradio option radio searchbox slider spinbutton switch tab textbox";
  const roles = new Set(controlRoles.split(" "));
  // A role-less div with its own handler cannot be identified as a control.
  const isControl = node => node?.matches?.("a[href], area[href], button, input:not([type=hidden i]), select, textarea, summary, label, [contenteditable]:not([contenteditable=false i])")
    || (node?.getAttribute?.("role") ?? "").toLowerCase().split(/\s+/).some(role => roles.has(role));
  function opaqueHost(node) {
    let host;
    for (let root = node?.getRootNode(); root?.host; root = root.host.getRootNode()) {
      if (root.mode === "closed") host = root.host;
    }
    return host;
  }
  // CDP can hit text or a ::before, but Chrome dispatches the mouse event on
  // the element that has it. A pseudo-element isn't a node here, but names it.
  const eventNode = node => {
    const real = node?.nodeType ? node : node?.element;
    return real?.nodeType === 3 ? real.parentNode : real;
  };
  const textHit = this.nodeType === 3;
  const approved = eventNode(this);
  const substitute = eventNode(alternate);
  const boundary = node => node === approved || node === substitute;
  function* ancestors(node) {
    for (; node; node = node.assignedSlot ?? node.parentNode ?? node.host) yield node;
  }
  function nearest(path) {
    for (const node of path) {
      if (isControl(node)) return node;
      if (boundary(node)) break;
    }
  }
  const lookedAt = eventNode(seen === undefined ? alternate ?? this : seen);
  const seenControl = nearest(ancestors(lookedAt));
  // For the text of a web component, CDP names the component. The event starts
  // at the slot that shows the text, often inside a button of the component.
  const slot = [...lookedAt?.childNodes ?? []].find(node => node.nodeType === 3 && node.assignedSlot)?.assignedSlot;
  const slotControl = slot && nearest(ancestors(slot));
  const seenHost = opaqueHost(lookedAt);
  const visibleSeen = seenHost ?? lookedAt;
  const approvedHost = opaqueHost(this);
  const alternateHost = opaqueHost(alternate);
  // Chrome's own controls of a video keep the events of a press from the page.
  const ownControls = lookedAt?.matches?.("video[controls], audio[controls]") ?? false;
  const receipt = { result: "unseen", stop, ownControls };
  function listen(event) {
    if (!event.isTrusted || !(Math.abs(event.clientX - x) <= 1 && Math.abs(event.clientY - y) <= 1)) return;
    const path = event.composedPath();
    const leaf = path[0];
    // Two controls hidden by the same closed host cannot be told apart here.
    const hidesApproved = leaf === approvedHost || leaf === alternateHost;
    const sameHost = leaf === visibleSeen && (hidesApproved || leaf === seenHost);
    const allowed = boundary(leaf) || !textHit && path.includes(approved) || sameHost && hidesApproved;
    const current = allowed && !sameHost ? nearest(path) : undefined;
    const sameControl = lookedAt?.isConnected
      ? current === seenControl || slot && current === slotControl
      : !current || boundary(current);
    const wrong = !allowed || !sameHost && !sameControl;
    // A press that began at another control is stopped to its end. After a right
    // one, only events elsewhere are: a click may still come to the approved node.
    if (wrong || receipt.result === "stopped") {
      event.stopImmediatePropagation();
      event.preventDefault();
      if (receipt.result === "unseen") receipt.result = "stopped";
      if (["mouseup", "click", "auxclick"].includes(event.type)) receipt.released = true;
    } else {
      receipt.result = "reached";
    }
    if (event.type === "click" || event.type === "auxclick") stop();
  }
  function stop() {
    for (const type of types) view.removeEventListener(type, listen, true);
    view.clearTimeout(timer);
    receipt.stop = undefined;
    if (globalThis.__ckStopPress === stop) delete globalThis.__ckStopPress;
  }
  const timer = view.setTimeout(stop, 2000);
  receipts.set(this, receipt);
  globalThis.__ckStopPress = stop;
  for (const type of types) view.addEventListener(type, listen, { capture: true, passive: false });
  return true;
}"#;

#[cfg(test)]
pub(super) const ALL: [(&str, &str); 5] = [
    ("SELECT", SELECT),
    ("APPEND_CARET", APPEND_CARET),
    ("HAS_FOCUS", HAS_FOCUS),
    ("CHOOSE_OPTION", CHOOSE_OPTION),
    ("LABELLED_CHOOSE_OPTION", LABELLED_CHOOSE_OPTION),
];

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn extension_protocol_pins_every_runtime_function_when_present() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extension/PROTOCOL.md");
        let protocol = match std::fs::read_to_string(path) {
            Ok(protocol) => Some(protocol),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => panic!("cannot read the extension's function pins: {error}"),
        };
        for (name, declaration) in ALL {
            let digest = format!("{:x}", Sha256::digest(declaration.as_bytes()));
            let expected = match name {
                "SELECT" => "5642611a1b2f6289d347bf6b0182feca100bb1cd024a91730bf48236a9924689",
                "APPEND_CARET" => {
                    "ac62bcd9e6db95e84a42a90a37f286117b8ce6d3b0760ae1d1083c084d96bba7"
                }
                "HAS_FOCUS" => "2cd006d8e531e4e1c03b2e4bfebec513fe642134af0ddc6d7fb602ca9c835ffe",
                "CHOOSE_OPTION" => {
                    "3279e7cf210068d4788752c43e025784258a6347a98fa59697e5ec4d6957be0f"
                }
                "LABELLED_CHOOSE_OPTION" => {
                    "f6f2cf6bc6491595472d1fedbeb0ddff9773aa3eac50bbd671d59d6f418341de"
                }
                _ => unreachable!("fixed function list"),
            };
            assert_eq!(
                digest, expected,
                "{name} differs from the extension's pinned declaration"
            );
            println!("{name}: {digest}");
            if let Some(protocol) = &protocol {
                assert!(
                    protocol.contains(&digest),
                    "extension protocol is missing {name}: {digest}"
                );
            }
        }
        if protocol.is_none() {
            println!("extension/PROTOCOL.md is not present; digest cross-check awaits extension integration");
        }
    }
}
