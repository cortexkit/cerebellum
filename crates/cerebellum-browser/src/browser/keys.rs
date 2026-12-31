use serde_json::{json, Value};

#[doc(hidden)]
pub use cerebellum_permissions::authorization::keys::Key;
use cerebellum_permissions::classification::NonTypeClassificationRecord;

tokio::task_local! {
    // Set only by the flat-tool boundary after it validates the key. A
    // granular browser.click call cannot send keyboard input.
    #[doc(hidden)]
    pub static PRESS_KEY: Key;
}

#[doc(hidden)]
pub fn event(key_value: Key, down: bool) -> Value {
    let (key, code, vk) = key_value.cdp_fields();
    let mut params = json!({
        "type": if down { "keyDown" } else { "keyUp" },
        "key":key,"code":code,"windowsVirtualKeyCode":vk,
    });
    if key_value == Key::ShiftTab {
        params["modifiers"] = json!(8); // The Shift bit in the Chrome DevTools Protocol's modifier mask.
    }
    if down && key_value == Key::Enter {
        // A Return character triggers the browser's native Enter default action.
        params["text"] = json!("\r");
    }
    params
}

#[derive(Clone)]
pub struct KeyTarget {
    pub shown: Option<crate::browser::navigation::shown::Shown>,
    pub(crate) key: Key,
    pub(crate) node: crate::snapshot_store::BackendNodeIdentity,
    pub(crate) origin: String,
    pub(crate) expected: NonTypeClassificationRecord,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(tag: &str, attributes: &[&str]) -> NonTypeClassificationRecord {
        let dom = json!({"nodes":[
            {"nodeId":1,"backendNodeId":1,"nodeType":9,"localName":"#document"},
            {"nodeId":2,"backendNodeId":2,"parentId":1,"nodeType":1,"localName":tag,
             "attributes":attributes}
        ]});
        let target = crate::snapshot_store::BackendNodeIdentity::new("target", "frame", 2).unwrap();
        crate::browser::navigation::classify_flattened_document(
            dom.as_object().unwrap(),
            &target,
            0,
            "https://example.com",
        )
        .unwrap()
    }

    #[test]
    fn escape_refuses_a_credential_search_input_before_focus() {
        let input = field(
            "input",
            &[
                "type",
                "search",
                "autocomplete",
                "one-time-code",
                "value",
                "123456",
            ],
        );
        assert_eq!(Key::Escape.field_refusal(&input), Some("credential_field"));
        assert!(!Key::Escape.matches_classification(&input, &input));
    }

    #[test]
    fn escape_refuses_a_payment_search_input_before_focus() {
        let input = field(
            "input",
            &[
                "type",
                "search",
                "autocomplete",
                "cc-number",
                "value",
                "example",
            ],
        );
        assert_eq!(Key::Escape.field_refusal(&input), Some("payment_field"));
        assert!(!Key::Escape.matches_classification(&input, &input));
    }

    #[test]
    fn escape_refuses_sensitive_input_pickers_before_focus() {
        for kind in ["month", "date", "time", "week", "datetime-local", "color"] {
            let input = field("input", &["type", kind, "autocomplete", "cc-exp"]);
            assert_eq!(
                Key::Escape.field_refusal(&input),
                Some("payment_field"),
                "{kind}"
            );
            assert!(
                !Key::Escape.matches_classification(&input, &input),
                "{kind}"
            );
        }
    }

    #[test]
    fn escape_refuses_a_sensitive_select_before_focus() {
        let select = field(
            "select",
            &["autocomplete", "cc-exp-month", "role", "textbox"],
        );
        assert_eq!(Key::Escape.field_refusal(&select), Some("payment_field"));
        assert!(!Key::Escape.matches_classification(&select, &select));
    }

    #[test]
    fn native_select_tag_does_not_change_the_frozen_click_record() {
        let select = field("select", &["autocomplete", "cc-exp-month"]);
        assert!(select.native_select);
        let without_tag = select.clone().with_native_select(false);
        assert_eq!(
            select.canonical_bytes().unwrap(),
            without_tag.canonical_bytes().unwrap()
        );
        assert_eq!(select.fingerprint(), without_tag.fingerprint());
        assert_eq!(select, without_tag);
    }

    #[test]
    fn enter_refuses_multiline_credential_and_payment_fields() {
        for (token, reason) in [
            ("one-time-code", "credential_field"),
            ("cc-number", "payment_field"),
        ] {
            let target = field("textarea", &["autocomplete", token]);
            assert_eq!(Key::Enter.field_refusal(&target), Some(reason));
            assert!(!Key::Enter.matches_classification(&target, &target));
        }
    }

    #[test]
    fn escape_still_accepts_ordinary_pickers_and_sensitive_non_picker_controls() {
        for control in [
            field("input", &["type", "search", "value", "example"]),
            field("input", &["type", "month"]),
            field("select", &[]),
            field("input", &["type", "number", "autocomplete", "cc-exp-month"]),
            field("input", &["type", "text", "autocomplete", "one-time-code"]),
            field("input", &["type", "tel", "autocomplete", "cc-number"]),
            field(
                "textarea",
                &["autocomplete", "cc-number", "role", "combobox"],
            ),
        ] {
            assert_eq!(Key::Escape.field_refusal(&control), None, "{control:?}");
            assert!(Key::Escape.matches_classification(&control, &control));
        }
    }
}
