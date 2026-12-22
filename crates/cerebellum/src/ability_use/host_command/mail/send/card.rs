use std::time::Duration;

use serde_json::{json, Value};
use tokio::{sync::oneshot, time::Instant};

use crate::{
    cingulate_client::{
        desk::ConsentDesk,
        live_call::LiveCall,
        route::{CallError, CingulateRoute},
        wire::{self, CardState, Record, RefusalCode},
    },
    consent_card::MAX_OPTION_LABEL_CHARS,
};

use super::{MailDraft, Refusal};

const APPROVE: &str = "approve";
const ALWAYS: &str = "always_exact";
const MAX_PREVIEW_BYTES: usize = 81_920;
const MAX_LIFETIME: Duration = Duration::from_secs(10 * 60);
const AWAIT_MS: u64 = 1_000;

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

/// The words of the answer that saves a rule for `recipient`, or `None` when
/// the whole address doesn't fit. A shortened one could look like another.
/// This is the only place that words it.
pub(super) fn always_label(recipient: &str) -> Option<String> {
    let label = format!("Always allow emails to {recipient}");
    (label.chars().count() <= MAX_OPTION_LABEL_CHARS).then_some(label)
}

/// The card names no Fonso in its own text. Browser and Computer Use knows
/// only the Fonso's internal id, and the apps already name the asking Fonso
/// in the card's header from the verified subject Approvals serves.
pub(super) struct Preview {
    pub(super) review_id: String,
    pub(super) text: String,
    /// The label of the answer that saves a rule, when the card offers it.
    pub(super) always: Option<String>,
}

impl Preview {
    fn render(self, expires_in_ms: u64) -> Value {
        let mut options = vec![json!({
            "id": APPROVE, "label": "Send", "effect": "grant", "once": true
        })];
        if let Some(label) = self.always {
            options.push(json!({
                "id": ALWAYS, "label": label, "effect": "grant", "require_presence": true
            }));
        }
        options.push(json!({"id": "deny", "label": "Don't send", "effect": "decline"}));
        json!({
            "kind": "consent",
            "title": "Send email with Apple Mail",
            "prompt": "Send this email with Apple Mail?",
            "target": {"kind": "app", "label": "Apple Mail"},
            "scope": {"operation": "mail.send"},
            "options": options,
            "default": "deny", "on_expiry": "deny", "urgency": "high",
            "material_damage": true, "late_execution": "notify_only",
            "requester_ref": self.review_id, "expires_in_ms": expires_in_ms,
            "transient_preview": {"label": "Email", "complete": true, "text": self.text},
        })
    }
}

pub(super) async fn open(
    desk: &ConsentDesk,
    live: &LiveCall,
) -> Result<Box<dyn CingulateRoute>, Refusal> {
    let route = desk.open_live_route(live).await.map_err(call_failure)?;
    if !route
        .features()
        .is_some_and(|features| features.transient_preview_once)
    {
        return Err(Refusal::new("consent_unavailable"));
    }
    Ok(route)
}

/// What a granting answer allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Grant {
    /// This email only.
    Once,
    /// A rule for this sender and recipient, and then this email.
    Always,
}

/// The answer, and the channel that says it was applied.
pub(super) type Granted = (Grant, oneshot::Sender<()>);
type Decision = oneshot::Receiver<Result<Granted, Refusal>>;

/// An answer that saves a rule counts only on a card that offered it, and only
/// with the device check that Approvals recorded with it.
fn grant(record: &Record, always_offered: bool) -> Option<Grant> {
    if record.state != CardState::Answered {
        return None;
    }
    match record.answered_choice_id.as_deref()? {
        APPROVE => Some(Grant::Once),
        ALWAYS if always_offered && record.raw["presence"] == "verified" => Some(Grant::Always),
        _ => None,
    }
}

pub(super) fn file(
    mut route: Box<dyn CingulateRoute>,
    preview: Preview,
    cutoff: Instant,
) -> Result<(Decision, Instant), Refusal> {
    let now = Instant::now();
    let remaining = cutoff.saturating_duration_since(now).min(MAX_LIFETIME);
    let millis = remaining.as_millis() as u64;
    if millis == 0 {
        return Err(Refusal::new("expired"));
    }
    let expires = now + Duration::from_millis(millis);
    let (answer, received) = oneshot::channel();
    // Keep ownership of any in-flight filing on the opened route. If the
    // invocation stops first, the review and guard can end immediately and
    // this task can withdraw the card as soon as its id comes back.
    tokio::spawn(async move {
        if answer.is_closed() || Instant::now() >= expires {
            let _ = answer.send(Err(Refusal::new("expired")));
            return;
        }
        let review_id = preview.review_id.clone();
        let always_offered = preview.always.is_some();
        let filed = route
            .call(wire::CONSENT_REQUEST, preview.render(millis))
            .await;
        let id = match filed {
            Ok(value) => match value["elicitation_id"].as_str().filter(|id| !id.is_empty()) {
                Some(id) => id.to_owned(),
                None => {
                    let _ = answer.send(Err(Refusal::new("consent_unavailable")));
                    return;
                }
            },
            Err(error) => {
                let _ = answer.send(Err(call_failure(error)));
                return;
            }
        };
        if wait(
            &mut *route,
            &id,
            &review_id,
            always_offered,
            expires,
            answer,
        )
        .await
        {
            let _ = route
                .call(wire::CONSENT_WITHDRAW, wire::id_params(&id))
                .await;
        }
    });
    Ok((received, expires))
}

/// Return true when the filed card still needs a withdrawal request.
async fn wait(
    route: &mut dyn CingulateRoute,
    id: &str,
    review_id: &str,
    always_offered: bool,
    expires: Instant,
    mut answer: oneshot::Sender<Result<Granted, Refusal>>,
) -> bool {
    loop {
        let remaining = expires
            .saturating_duration_since(Instant::now())
            .as_millis() as u64;
        if remaining == 0 || answer.is_closed() {
            let _ = answer.send(Err(Refusal::new("expired")));
            return true;
        }
        let read = route
            .call(
                wire::CONSENT_AWAIT,
                wire::await_params(id, remaining.min(AWAIT_MS)),
            )
            .await;
        let record = match read {
            Ok(value) => match Record::parse(value) {
                Some(record)
                    if record.elicitation_id == id
                        && record.requester_ref.as_deref() == Some(review_id) =>
                {
                    record
                }
                _ => {
                    let _ = answer.send(Err(Refusal::new("consent_unavailable")));
                    return true;
                }
            },
            Err(error) => {
                let _ = answer.send(Err(call_failure(error)));
                return true;
            }
        };
        if let Some(grant) = grant(&record, always_offered) {
            let (registered, applied) = oneshot::channel();
            // Only the invocation that owns the matching open review can
            // turn this answer into approval. No other consumer sees it.
            return answer.send(Ok((grant, registered))).is_err() || applied.await.is_err();
        }
        match (record.state, record.answered_choice_id.as_deref()) {
            (CardState::Pending, _) => {
                tokio::select! {
                    _ = answer.closed() => return true,
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {},
                }
            }
            (state, choice) => {
                let (code, withdraw) = match (state, choice) {
                    (CardState::Answered, Some("deny")) => ("declined", false),
                    (CardState::Expired, _) => ("expired", false),
                    (CardState::Withdrawn, _) => ("withdrawn", false),
                    _ => ("consent_unavailable", true),
                };
                let _ = answer.send(Err(Refusal::new(code)));
                return withdraw;
            }
        }
    }
}

fn call_failure(error: CallError) -> Refusal {
    Refusal::new(match error {
        CallError::NotLive => "withdrawn",
        CallError::Refused(refused) => match refused.code {
            RefusalCode::Expired => "expired",
            RefusalCode::Cancelled => "cancelled",
            RefusalCode::Unknown(code) if code == "preview_unavailable" => "withdrawn",
            _ => "consent_unavailable",
        },
        _ => "consent_unavailable",
    })
}

#[cfg(test)]
#[test]
fn send_card_names_mail_without_the_fonso_id_or_the_answering_device() {
    let card = Preview {
        review_id: "review".into(),
        text: "message".into(),
        always: None,
    }
    .render(10_000);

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
