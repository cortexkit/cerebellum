//! Which text field a conversation has been told about, for typing into a
//! Windows app that is behind.
//!
//! `read_state` of an app that is behind can't show where its focus is, and a
//! press there doesn't move it. So the first `type` or `keys` can find another
//! field than the agent expects. It then sends nothing and names the field, and
//! from then on that field counts as known.

use super::element_actions::quoted_title;
use cerebellum_computer::app_state::render::ObservedNode;
use cerebellum_computer::app_state::session::{AppStateSessions, ElementResolution};
use cerebellum_computer::app_state::source::{AppStateSource, ElementHandle};
use cerebellum_computer::platform::ProcessGrant;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

pub(super) const FOCUS_NOT_KNOWN: &str = "focus_not_known";

/// More apps than several conversations type into at once. Past it the oldest
/// is forgotten, which costs one more question to the agent.
const REMEMBERED: usize = 64;

/// A conversation and one run of an app.
#[derive(Clone, PartialEq, Eq)]
struct Place {
    conversation: String,
    pid: u32,
    generation: String,
}

impl Place {
    fn new(conversation: &str, target: &ProcessGrant) -> Self {
        Self {
            conversation: conversation.into(),
            pid: target.pid,
            generation: target.process_generation_evidence.clone(),
        }
    }
}

/// The field each conversation was last told that its typing goes to.
#[derive(Default)]
pub(super) struct NamedFields(Mutex<VecDeque<(Place, ElementHandle)>>);

impl NamedFields {
    pub(super) fn remember(&self, conversation: &str, target: &ProcessGrant, field: ElementHandle) {
        let place = Place::new(conversation, target);
        let mut fields = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        fields.retain(|(known, _)| *known != place);
        fields.push_back((place, field));
        if fields.len() > REMEMBERED {
            fields.pop_front();
        }
    }

    /// The fields that input may go to: the one named last, and the one that
    /// had the focus in the conversation's last read of the app.
    pub(super) fn known(
        &self,
        sessions: &AppStateSessions,
        conversation: &str,
        target: &ProcessGrant,
    ) -> Vec<ElementHandle> {
        let place = Place::new(conversation, target);
        let named = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(known, _)| *known == place)
            .map(|(_, field)| field.clone());
        let read = sessions
            .latest(conversation, target)
            .and_then(|read| read.focused_element_id)
            .and_then(|id| live(sessions, conversation, &id));
        named.into_iter().chain(read).collect()
    }
}

fn live(sessions: &AppStateSessions, conversation: &str, id: &str) -> Option<ElementHandle> {
    match sessions.resolve(conversation, id) {
        ElementResolution::Live { handle, .. } => Some(handle),
        _ => None,
    }
}

/// How a reply names the field: its element ID when the last read had one, its
/// role, and its name. Never its value.
pub(super) fn describe(
    source: &dyn AppStateSource,
    sessions: &AppStateSessions,
    conversation: &str,
    target: &ProcessGrant,
    field: &ElementHandle,
) -> String {
    let read = sessions.latest(conversation, target);
    let mut nodes: Vec<&ObservedNode> = read.iter().flat_map(|read| &read.roots).collect();
    while let Some(node) = nodes.pop() {
        nodes.extend(&node.children);
        let Some(id) = node.element_id.as_deref().filter(|_| !node.hazard) else {
            continue;
        };
        if live(sessions, conversation, id)
            .is_some_and(|handle| handle.same_element(field.as_ref()))
        {
            let name =
                quoted_title(Some(&node.description.label)).filter(|_| !node.description.secure);
            return named(Some(id), &node.description.role_words, name);
        }
    }
    let facts = source.element_facts(field).ok();
    let secure = facts.as_ref().is_none_or(|facts| facts.is_secure());
    let role = facts
        .as_ref()
        .and_then(|facts| facts.role.as_deref())
        .map_or_else(|| "element".to_owned(), spaced_role);
    let name = facts
        .as_ref()
        .and_then(|facts| quoted_title(facts.title.as_deref()))
        .filter(|_| !secure);
    named(None, &role, name)
}

/// `AXTextField` as `text field`.
fn spaced_role(role: &str) -> String {
    let mut words = String::new();
    for letter in role.strip_prefix("AX").unwrap_or(role).chars() {
        if letter.is_uppercase() && !words.is_empty() {
            words.push(' ');
        }
        words.extend(letter.to_lowercase());
    }
    words
}

fn named(id: Option<&str>, role: &str, name: Option<String>) -> String {
    let name = name.map(|name| format!(" \"{name}\"")).unwrap_or_default();
    match id {
        Some(id) => format!("{id}, {role}{name}"),
        None => format!("the {role}{name}"),
    }
}

/// Finish the reply of an action that found `field` in front: a refusal says
/// which field it is, and a delivery says where the input went.
pub(super) fn name_in_reply(reply: &mut Value, field: &str, shortcut: bool) {
    let refused = reply["outcome"] == FOCUS_NOT_KNOWN;
    let remedy = match (refused, shortcut) {
        (true, false) => format!(
            "Nothing was typed. Text would go into {field}. If that's the right field, call type \
             again. If not, use write_text with the field's element ID."
        ),
        (true, true) => format!(
            "Nothing was sent. The keys would go to {field}. If that's the right field, call \
             keys again."
        ),
        (false, _) => {
            let went = if shortcut {
                format!("The keys went to {field}.")
            } else {
                format!("The text went into {field}.")
            };
            match reply["remedy"].as_str() {
                Some(remedy) => format!("{went} {remedy}"),
                None => went,
            }
        }
    };
    reply["remedy"] = json!(remedy);
}

/// Whether a reply tells the agent about the field, so that it is known from
/// now on: the refusal that names it, or a delivery. A call that stopped for
/// another reason, such as the person's own input, says nothing of the field.
pub(super) fn tells_the_field(reply: &Value) -> bool {
    matches!(
        reply["outcome"].as_str(),
        Some(FOCUS_NOT_KNOWN | "completed" | "delivery_unconfirmed")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use cerebellum_computer::app_state::source::{
        AppStateReadError, ElementActionError, ElementFacts, ElementValue, RawAppState, RawElement,
        ReadBounds,
    };

    fn target(pid: u32) -> ProcessGrant {
        ProcessGrant {
            pid,
            bundle_identity: "win:fixture".into(),
            process_generation_evidence: "7".into(),
        }
    }

    fn element(number: u64, role: &str, title: &str, value: &str) -> RawElement {
        RawElement {
            title: Some(title.into()),
            value: ElementValue::Text(value.into()),
            ..RawElement::fixture(number, role)
        }
    }

    fn sessions(focused: Option<u64>) -> AppStateSessions {
        let sessions = AppStateSessions::new();
        let mut window = RawElement::fixture(1, "AXWindow");
        let mut body = element(2, "AXTextField", "Body", "a private draft");
        body.focused = focused == Some(2);
        let mut secret = element(3, "AXTextField", "Vault key", "hunter2");
        secret.subrole = Some("AXSecureTextField".into());
        window.children = vec![body, secret];
        sessions.observe(
            "talk",
            &target(4),
            &RawAppState {
                roots: vec![window],
                focused: focused.map(|number| RawElement::fixture(number, "AXTextField").handle),
                unreadable_subtrees: 0,
                limits_hit: Default::default(),
            },
        );
        sessions
    }

    struct Facts(ElementFacts);

    impl AppStateSource for Facts {
        fn read_app_state(
            &self,
            _: &ProcessGrant,
            _: ReadBounds,
        ) -> Result<RawAppState, AppStateReadError> {
            panic!("naming a field reads no tree")
        }

        fn element_facts(&self, _: &ElementHandle) -> Result<ElementFacts, ElementActionError> {
            Ok(self.0.clone())
        }
    }

    fn holds(known: &[ElementHandle], number: u64) -> bool {
        let field = RawElement::fixture(number, "AXTextField").handle;
        known.iter().any(|known| known.same_element(field.as_ref()))
    }

    #[test]
    fn windows_known_fields_are_the_last_read_focus_and_the_named_one() {
        let named = NamedFields::default();
        assert!(named.known(&sessions(None), "talk", &target(4)).is_empty());
        let read = sessions(Some(2));
        assert!(holds(&named.known(&read, "talk", &target(4)), 2));

        named.remember(
            "talk",
            &target(4),
            RawElement::fixture(3, "AXTextField").handle,
        );
        let known = named.known(&read, "talk", &target(4));
        assert!(holds(&known, 2) && holds(&known, 3));
        assert!(!holds(&known, 5));
        // Another conversation, another app and a restarted app know nothing.
        let mut restarted = target(4);
        restarted.process_generation_evidence = "8".into();
        for (conversation, target) in [
            ("other", target(4)),
            ("talk", target(5)),
            ("talk", restarted),
        ] {
            assert!(named.known(&read, conversation, &target).is_empty());
        }
    }

    #[test]
    fn windows_named_fields_stay_bounded_and_keep_the_newest() {
        let named = NamedFields::default();
        let nothing = AppStateSessions::new();
        for pid in 0..=REMEMBERED as u32 {
            named.remember(
                "talk",
                &target(pid),
                RawElement::fixture(3, "AXTextField").handle,
            );
        }
        assert!(named.known(&nothing, "talk", &target(0)).is_empty());
        assert!(holds(&named.known(&nothing, "talk", &target(1)), 3));
        assert!(holds(
            &named.known(&nothing, "talk", &target(REMEMBERED as u32)),
            3
        ));
    }

    #[test]
    fn windows_field_names_carry_no_value_and_no_password_name() {
        let sessions = sessions(None);
        let source = Facts(ElementFacts {
            role: Some("AXTextArea".into()),
            title: Some("Notes".into()),
            ..Default::default()
        });
        let name = |source: &Facts, number| {
            describe(
                source,
                &sessions,
                "talk",
                &target(4),
                &RawElement::fixture(number, "AXTextField").handle,
            )
        };
        let body = name(&source, 2);
        assert!(body.ends_with(", text field \"Body\""), "{body}");
        assert!(!body.contains("draft"));
        let secret = name(&source, 3);
        assert!(
            !secret.contains("Vault") && !secret.contains("hunter2"),
            "{secret}"
        );
        assert_eq!(name(&source, 9), "the text area \"Notes\"");
        let hidden = Facts(ElementFacts {
            role: Some("AXTextField".into()),
            subrole: Some("AXSecureTextField".into()),
            title: Some("Vault key".into()),
            ..Default::default()
        });
        assert_eq!(name(&hidden, 9), "the text field");
    }

    #[test]
    fn windows_unknown_field_replies_say_what_to_do_next() {
        let mut reply = json!({"outcome": "focus_not_known", "remedy": "Confirmed pieces: 0."});
        assert!(tells_the_field(&reply));
        name_in_reply(&mut reply, "ab12, text field \"Body\"", false);
        assert_eq!(
            reply["remedy"],
            "Nothing was typed. Text would go into ab12, text field \"Body\". If that's the right \
             field, call type again. If not, use write_text with the field's element ID."
        );
        name_in_reply(&mut reply, "ab12, text field \"Body\"", true);
        assert_eq!(
            reply["remedy"],
            "Nothing was sent. The keys would go to ab12, text field \"Body\". If that's the \
             right field, call keys again."
        );
        let mut done = json!({"outcome": "completed", "remedy": "Confirmed pieces: 1."});
        name_in_reply(&mut done, "ab12, text field \"Body\"", false);
        assert_eq!(
            done["remedy"],
            "The text went into ab12, text field \"Body\". Confirmed pieces: 1."
        );
        for silent in [
            "state_changed_by_person",
            "restore_failed",
            "secure_field_refused",
        ] {
            assert!(!tells_the_field(&json!({"outcome": silent})));
        }
    }
}
