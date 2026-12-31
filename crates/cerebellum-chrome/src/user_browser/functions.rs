//! Fixed DOM functions pinned by the extension protocol. The extension runs
//! focus checks, option selection and the press guard internally rather than
//! in plans supplied by the caller.
//! Never interpolate page or typed text into a declaration; CDP parameters
//! carry object identities and text separately. Whitespace is part of each digest.

#[cfg(any(test, chrome_fixtures))]
pub const SELECT: &str = "function() { if (typeof this.select === 'function') { this.select(); } else { const range = this.ownerDocument.createRange(); range.selectNodeContents(this); const selection = this.ownerDocument.getSelection(); selection.removeAllRanges(); selection.addRange(range); } }";
pub const APPEND_CARET: &str = "function() { if (typeof this.setSelectionRange === 'function') { const end = this.value.length; this.setSelectionRange(end, end); } else { const range = this.ownerDocument.createRange(); range.selectNodeContents(this); range.collapse(false); const selection = this.ownerDocument.getSelection(); selection.removeAllRanges(); selection.addRange(range); } return true; }";
#[cfg(test)]
pub(super) const HAS_FOCUS: &str = "function() { return this.ownerDocument.hasFocus() && this.getRootNode().activeElement === this; }";
#[cfg(test)]
const CHOOSE_OPTION: &str = "function(select) { if (!(this instanceof HTMLOptionElement)) { throw new Error('target is not an option'); } if (!(select instanceof HTMLSelectElement) || !select.isConnected || this.closest('select') !== select || !Array.prototype.includes.call(select.options, this)) { throw new Error('option is not in the approved select'); } const group = this.closest('optgroup'); if (this.disabled || select.disabled || (group && group.disabled)) { throw new Error('option, optgroup or select is disabled'); } const requested = select.multiple ? !this.selected : true; this.selected = requested; select.dispatchEvent(new Event('input', {bubbles:true})); select.dispatchEvent(new Event('change', {bubbles:true})); if (!select.isConnected || !Array.prototype.includes.call(select.options, this) || this.selected !== requested) { return {selectionConfirmed:false}; } return {selectionConfirmed:true, value:select.value, selectedIndex:select.selectedIndex}; }";
#[cfg(test)]
use cerebellum_browser::browser::functions::LABELLED_CHOOSE_OPTION;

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
