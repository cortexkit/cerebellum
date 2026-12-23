use serde_json::{json, Value};

use super::{MailDraft, Refusal};
use crate::ability_use::host_command::preview_card::Filing;

const MAX_PREVIEW_BYTES: usize = 81_920;

pub(super) fn preview(sender: &str, draft: &MailDraft) -> Result<String, Refusal> {
    complete_preview(format!(
        "From: {sender}\nTo: {}\nSubject: {}\n\n{}",
        draft.to().join(", "),
        draft.subject(),
        draft.body(),
    ))
}

fn complete_preview(text: String) -> Result<String, Refusal> {
    if text.len() <= MAX_PREVIEW_BYTES {
        Ok(text)
    } else {
        Err(Refusal::new("internal_error"))
    }
}

/// The card names no Fonso in its own text. Browser and Computer Use knows
/// only the Fonso's internal id, and the apps already name the asking Fonso
/// in the card's header from the verified subject Approvals serves.
pub(super) struct Preview {
    pub(super) review_id: String,
    pub(super) text: String,
}

impl Preview {
    pub(super) fn filing(self) -> Filing {
        Filing {
            params: self.render(),
            check_digest: false,
        }
    }

    fn render(self) -> Value {
        json!({
            "kind": "consent",
            "title": "Send email with Apple Mail",
            "prompt": "Send this email with Apple Mail?",
            "target": {"kind": "app", "label": "Apple Mail"},
            "scope": {"operation": "mail.send"},
            "options": [
                {"id": "approve", "label": "Send", "effect": "grant", "once": true},
                {"id": "deny", "label": "Don't send", "effect": "decline"},
            ],
            "default": "deny", "on_expiry": "deny", "urgency": "high",
            "material_damage": true, "late_execution": "notify_only",
            "requester_ref": self.review_id,
            "transient_preview": {"label": "Email", "complete": true, "text": self.text},
        })
    }
}

#[cfg(test)]
#[test]
fn send_card_names_mail_without_the_fonso_id_or_the_answering_device() {
    let card = Preview {
        review_id: "review".into(),
        text: "message".into(),
    }
    .render();

    assert_eq!(card["title"], "Send email with Apple Mail");
    assert_eq!(card["prompt"], "Send this email with Apple Mail?");
}

#[cfg(test)]
#[test]
fn complete_preview_never_truncates() {
    let text = "🧪".repeat(20_480);
    assert_eq!(text.len(), 81_920);
    assert_eq!(complete_preview(text.clone()).ok(), Some(text.clone()));
    let Err(refusal) = complete_preview(text + "x") else {
        panic!("a preview one byte over the cap must be refused");
    };
    assert_eq!(refusal.code, "internal_error");
}
