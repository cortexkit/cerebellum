use serde_json::{json, Value};
use std::collections::BTreeSet;

use crate::authorization::{self, Action, AuthorizationError, HazardClass, Severity};
use crate::classification::NonTypeClassificationRecord;

tokio::task_local! {
    // Set only by the flat-tool boundary after it validates the key. A
    // granular browser.click call cannot send keyboard input.
    pub(crate) static PRESS_KEY: Key;
}

macro_rules! browser_keys {
    ($($variant:ident => ($name:literal, $key:literal, $code:literal, $vk:literal)),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Key { $($variant),+ }

        impl Key {
            pub(crate) const NAMES: &'static [&'static str] = &[$($name),+];

            pub(crate) fn parse(name: &str) -> Option<Self> {
                match name { $($name => Some(Self::$variant),)+ _ => None }
            }

            pub(crate) const fn name(self) -> &'static str {
                match self { $(Self::$variant => $name),+ }
            }

            fn cdp_fields(self) -> (&'static str, &'static str, u32) {
                match self { $(Self::$variant => ($key, $code, $vk)),+ }
            }
        }
    };
}

browser_keys! {
    Enter => ("enter", "Enter", "Enter", 13),
    Escape => ("escape", "Escape", "Escape", 27),
    Tab => ("tab", "Tab", "Tab", 9),
    ShiftTab => ("shift_tab", "Tab", "Tab", 9),
    Up => ("up", "ArrowUp", "ArrowUp", 38),
    Down => ("down", "ArrowDown", "ArrowDown", 40),
    Left => ("left", "ArrowLeft", "ArrowLeft", 37),
    Right => ("right", "ArrowRight", "ArrowRight", 39),
    Home => ("home", "Home", "Home", 36),
    End => ("end", "End", "End", 35),
    PageUp => ("page_up", "PageUp", "PageUp", 33),
    PageDown => ("page_down", "PageDown", "PageDown", 34),
    Backspace => ("backspace", "Backspace", "Backspace", 8),
    Delete => ("delete", "Delete", "Delete", 46),
}

impl Key {
    pub(crate) fn schema() -> Value {
        json!({"type":"string","enum":Self::NAMES,"description":"Key to press."})
    }

    pub(crate) fn field_refusal(
        self,
        record: &NonTypeClassificationRecord,
    ) -> Option<&'static str> {
        match self {
            // Navigation keys can also change the value of controls such as number inputs.
            Self::Up
            | Self::Down
            | Self::Left
            | Self::Right
            | Self::Home
            | Self::End
            | Self::PageUp
            | Self::PageDown
            | Self::Backspace
            | Self::Delete => {}
            // Chrome can clear a search input on Escape or write a value through
            // an open picker. We know the control, not whether its picker is open.
            // The page's own script could still swap the element between the last
            // check and the key event, but a page can write its own fields anyway;
            // this guard only stops the agent from changing them.
            Self::Escape
                if record.native_select
                    || matches!(
                        record.effective_input_type.as_deref(),
                        Some(
                            "search"
                                | "date"
                                | "time"
                                | "month"
                                | "week"
                                | "datetime-local"
                                | "color"
                        )
                    ) => {}
            Self::Enter if record.native_multiline => {}
            Self::Enter | Self::Escape | Self::Tab | Self::ShiftTab => return None,
        }
        crate::classification::type_field_reason(record)
            .filter(|reason| matches!(*reason, "credential_field" | "payment_field"))
    }

    pub(crate) fn policy(
        self,
        record: &NonTypeClassificationRecord,
    ) -> Result<KeyPolicy<'_>, AuthorizationError> {
        let mut policy = KeyPolicy {
            severity: Action::Click.floor(),
            hazards: BTreeSet::new(),
            destinations: [None; 2],
        };
        if self != Self::Enter {
            return Ok(policy);
        }
        for (index, record) in [
            Some(record),
            record
                .implicit_submit
                .as_ref()
                .map(|submit| submit.as_ref().map(|submit| submit.activation.as_ref()))
                .transpose()
                .map_err(|_| AuthorizationError::SeverityUnclassifiable)?,
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(record) = record {
                let (severity, _) =
                    authorization::computed_required_severity(Action::Click, Some(record))?;
                policy.severity = if index == 0 && severity.tier == authorization::OBSERVE {
                    severity
                } else {
                    policy.severity.maximum(severity)
                };
                policy
                    .hazards
                    .extend(authorization::target_hazards(Action::Click, Some(record))?);
                policy.destinations[index] = record.activation_destination_origin.as_deref();
            }
        }
        Ok(policy)
    }

    pub(crate) fn matches_classification(
        self,
        expected: &NonTypeClassificationRecord,
        live: &NonTypeClassificationRecord,
    ) -> bool {
        expected == live
            && (self != Self::Enter || expected.implicit_submit == live.implicit_submit)
            && self.field_refusal(live).is_none()
    }

    pub(crate) fn event(self, down: bool) -> Value {
        let (key, code, vk) = self.cdp_fields();
        let mut params = json!({
            "type": if down { "keyDown" } else { "keyUp" },
            "key":key,"code":code,"windowsVirtualKeyCode":vk,
        });
        if self == Self::ShiftTab {
            params["modifiers"] = json!(8); // The Shift bit in the Chrome DevTools Protocol's modifier mask.
        }
        if down && self == Self::Enter {
            // A Return character triggers the browser's native Enter default action.
            params["text"] = json!("\r");
        }
        params
    }
}

pub(crate) struct KeyPolicy<'a> {
    pub(crate) severity: Severity,
    pub(crate) hazards: BTreeSet<HazardClass>,
    pub(crate) destinations: [Option<&'a str>; 2],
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
