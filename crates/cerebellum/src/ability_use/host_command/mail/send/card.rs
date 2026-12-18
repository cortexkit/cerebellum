use std::time::Duration;

use serde_json::{json, Value};
use tokio::{sync::oneshot, time::Instant};

use crate::cingulate_client::{
    desk::ConsentDesk,
    live_call::LiveCall,
    route::{CallError, CingulateRoute},
    wire::{self, CardState, Record, RefusalCode},
};

use super::{MailDraft, Refusal};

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

pub(super) struct Preview {
    pub(super) agent: String,
    pub(super) review_id: String,
    pub(super) text: String,
}

impl Preview {
    fn render(self, expires_in_ms: u64) -> Value {
        let agent = &self.agent;
        json!({
            "kind": "consent",
            "title": format!("Send email for {agent} with Apple Mail"),
            "prompt": format!("Allow {agent} to send this email with Apple Mail?"),
            "target": {"kind": "app", "label": "Apple Mail"},
            "scope": {"operation": "mail.send"},
            "options": [
                {"id": "approve", "label": "Send", "effect": "grant", "once": true},
                {"id": "deny", "label": "Don't send", "effect": "decline"},
            ],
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

type Decision = oneshot::Receiver<Result<oneshot::Sender<()>, Refusal>>;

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
        if wait(&mut *route, &id, &review_id, expires, answer).await {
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
    expires: Instant,
    mut answer: oneshot::Sender<Result<oneshot::Sender<()>, Refusal>>,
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
        match (record.state, record.answered_choice_id.as_deref()) {
            (CardState::Pending, _) => {
                tokio::select! {
                    _ = answer.closed() => return true,
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {},
                }
            }
            (CardState::Answered, Some("approve")) => {
                let (registered, applied) = oneshot::channel();
                // Only the invocation that owns the matching open review can
                // turn this answer into approval. No other consumer sees it.
                return answer.send(Ok(registered)).is_err() || applied.await.is_err();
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
fn send_card_names_mail_without_assuming_the_answering_device() {
    let card = Preview {
        agent: "fixture-agent".into(),
        review_id: "review".into(),
        text: "message".into(),
    }
    .render(10_000);

    assert_eq!(
        card["title"],
        "Send email for fixture-agent with Apple Mail"
    );
    assert_eq!(
        card["prompt"],
        "Allow fixture-agent to send this email with Apple Mail?"
    );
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
