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

/// What the card says besides the email itself. None of it may come from the
/// Fonso or from an email: Approvals keeps it, unlike the preview.
pub(in super::super) struct Card {
    pub(in super::super) title: &'static str,
    pub(in super::super) prompt: &'static str,
    pub(in super::super) operation: &'static str,
    pub(in super::super) send: &'static str,
    pub(in super::super) decline: &'static str,
    /// The end of the call can come first.
    pub(in super::super) lifetime: Duration,
    /// All of them go into one fact in front of the other facts, so that a small
    /// screen shows it. Empty when there is nothing to say.
    pub(in super::super) note: Vec<Note>,
    /// Labels and values.
    pub(in super::super) facts: Vec<(&'static str, &'static str)>,
}

/// Something the person should know before they answer.
#[derive(Clone, Copy)]
pub(in super::super) struct Note {
    /// The journal's word for it.
    pub(in super::super) code: &'static str,
    pub(in super::super) label: &'static str,
    pub(in super::super) text: &'static str,
}

impl Card {
    pub(in super::super) const SEND: Self = Self {
        title: "Send email with Apple Mail",
        prompt: "Send this email with Apple Mail?",
        operation: "mail.send",
        send: "Send",
        decline: "Don't send",
        lifetime: Duration::from_secs(10 * 60),
        note: Vec::new(),
        facts: Vec::new(),
    };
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
    fn render(self, card: &Card, expires_in_ms: u64) -> Value {
        let mut options = vec![json!({
            "id": APPROVE, "label": card.send, "effect": "grant", "once": true
        })];
        if let Some(label) = self.always {
            options.push(json!({
                "id": ALWAYS, "label": label, "effect": "grant", "require_presence": true
            }));
        }
        options.push(json!({"id": "deny", "label": card.decline, "effect": "decline"}));
        let mut request = json!({
            "kind": "consent",
            "title": card.title,
            "prompt": card.prompt,
            "target": {"kind": "app", "label": "Apple Mail"},
            "scope": {"operation": card.operation},
            "options": options,
            "default": "deny", "on_expiry": "deny", "urgency": "high",
            "material_damage": true, "late_execution": "notify_only",
            "requester_ref": self.review_id, "expires_in_ms": expires_in_ms,
            "transient_preview": {"label": "Email", "complete": true, "text": self.text},
        });
        let mut facts: Vec<_> = card
            .facts
            .iter()
            .map(|(label, value)| json!({"label": label, "value": value}))
            .collect();
        if let Some(first) = card.note.first() {
            let value = card
                .note
                .iter()
                .map(|note| note.text)
                .collect::<Vec<_>>()
                .join(" ");
            facts.insert(0, json!({"label": first.label, "value": value}));
        }
        if !facts.is_empty() {
            request["facts"] = json!(facts);
        }
        request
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
    card: Card,
    preview: Preview,
    cutoff: Instant,
) -> Result<(Decision, Instant), Refusal> {
    let now = Instant::now();
    let remaining = cutoff.saturating_duration_since(now).min(card.lifetime);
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
            .call(wire::CONSENT_REQUEST, preview.render(&card, millis))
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
    .render(&Card::SEND, 10_000);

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

#[cfg(test)]
#[test]
fn every_note_goes_into_one_fact_that_approvals_accepts() {
    use cerebellum_ability::package::mail_address_texts as texts;

    // Answered, unchecked and automatic are the three longest sentences that
    // can apply at once: `unchecked` and `not_proven` never stand together.
    let card = Card {
        note: vec![
            Note {
                code: "answered",
                label: texts::REPLY_NOTE,
                text: texts::NOTE_ANSWERED,
            },
            Note {
                code: "unchecked",
                label: texts::REPLY_NOTE,
                text: texts::NOTE_UNCHECKED,
            },
            Note {
                code: "automatic",
                label: texts::REPLY_NOTE,
                text: texts::NOTE_AUTOMATIC,
            },
        ],
        facts: vec![("Original email", "Mail adds it below the reply.")],
        ..Card::SEND
    };
    let preview = Preview {
        review_id: "00000000000000000000000000000001".into(),
        text: "body".into(),
        always: None,
    };
    let mut params = preview.render(&card, 10_000);
    let value = format!(
        "{} {} {}",
        texts::NOTE_ANSWERED,
        texts::NOTE_UNCHECKED,
        texts::NOTE_AUTOMATIC
    );
    assert_eq!(
        params["facts"],
        json!([
            {"label": "Note", "value": value},
            {"label": "Original email", "value": "Mail adds it below the reply."},
        ])
    );
    // The longest possible Note value is 171 characters. Neither the consent
    // code nor Approvals' recorded request contract sets a length or count cap
    // on facts (unlike the 200-character option label cap).
    assert_eq!(value.chars().count(), 171);
    // The recorded contract is older than the preview and the one-time choice.
    params.as_object_mut().unwrap().remove("transient_preview");
    for option in params["options"].as_array_mut().unwrap() {
        option.as_object_mut().unwrap().remove("once");
    }
    assert_eq!(crate::consent_card::core_verdict(&params), Ok(()));
}
