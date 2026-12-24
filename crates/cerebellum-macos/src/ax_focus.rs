//! Which accessibility errors answer whether an element has the focus.
//!
//! The codes are plain numbers, so the rule is tested on every host.

/// kAXErrorInvalidUIElement: the element is gone.
const INVALID_ELEMENT: i32 = -25_202;
/// kAXErrorAttributeUnsupported.
const ATTRIBUTE_UNSUPPORTED: i32 = -25_205;
/// kAXErrorNoValue.
const NO_VALUE: i32 = -25_212;

/// Whether a read of an element's focus, or of the elements below it, that
/// failed with `code` left the focus unknown.
///
/// An element that has no such value or is gone doesn't have the focus, and
/// neither has anything below it. No other error says anything about it.
pub(crate) fn leaves_focus_unknown(code: i32) -> bool {
    !matches!(code, INVALID_ELEMENT | ATTRIBUTE_UNSUPPORTED | NO_VALUE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_no_value_unsupported_and_a_gone_element_answer_for_the_focus() {
        for answer in [NO_VALUE, ATTRIBUTE_UNSUPPORTED, INVALID_ELEMENT] {
            assert!(!leaves_focus_unknown(answer), "{answer}");
        }
        // Failure, illegal argument, cannot complete, not implemented, API
        // disabled, and one that no macOS has had so far.
        for silence in [-25_200, -25_201, -25_204, -25_208, -25_211, -25_299] {
            assert!(leaves_focus_unknown(silence), "{silence}");
        }
    }
}
