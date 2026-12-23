//! One approval card that shows the complete text of what is about to happen.
//!
//! Approvals keeps that text in memory only, and takes an answer that allows
//! something only from a device that has just opened the text of this card and
//! returns the challenge it got with it. The host checks that the answer
//! belongs to the card it filed and satisfies the chosen option's requirements.

use std::time::Duration;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::{sync::oneshot, time::Instant};

use crate::cingulate_client::{
    desk::ConsentDesk,
    live_call::LiveCall,
    route::{CallError, CingulateRoute},
    wire::{self, CardState, Record, RefusalCode},
};

const MAX_LIFETIME: Duration = Duration::from_secs(10 * 60);
const AWAIT_MS: u64 = 1_000;

/// The code of the refusal the call ends with.
pub(crate) type Stop = &'static str;

/// Refuse an Approvals service that doesn't tell every device to show the
/// complete text before it can allow anything.
pub(crate) async fn open(
    desk: &ConsentDesk,
    live: &LiveCall,
) -> Result<Box<dyn CingulateRoute>, Stop> {
    let route = desk.open_live_route(live).await.map_err(call_failure)?;
    if !route
        .features()
        .is_some_and(|features| features.transient_preview_once)
    {
        return Err("consent_unavailable");
    }
    Ok(route)
}

/// A card to file. `params` is the whole request except for how long the card
/// lasts. Its `requester_ref` must be used for no other card.
pub(crate) struct Filing {
    pub(crate) params: Value,
    /// Also require that the answer names the digest of exactly this text.
    pub(crate) check_digest: bool,
}

/// A choice that allows something, and that was on the card.
pub(crate) struct Answer {
    #[cfg_attr(
        not(any(test, organizer_changes_reviewed)),
        allow(dead_code, reason = "Apple Mail's card has only one such choice")
    )]
    pub(crate) choice: String,
    /// Send this once the answer counts. Without it the card is withdrawn.
    pub(crate) accepted: oneshot::Sender<()>,
}

pub(crate) type Decision = oneshot::Receiver<Result<Answer, Stop>>;

pub(crate) fn file(
    mut route: Box<dyn CingulateRoute>,
    filing: Filing,
    cutoff: Instant,
) -> Result<(Decision, Instant), Stop> {
    let now = Instant::now();
    let remaining = cutoff.saturating_duration_since(now).min(MAX_LIFETIME);
    let millis = remaining.as_millis() as u64;
    if millis == 0 {
        return Err("expired");
    }
    let expires = now + Duration::from_millis(millis);
    let (answer, received) = oneshot::channel();
    // Keep ownership of any in-flight filing on the opened route. If the
    // invocation stops first, the review and guard can end immediately and
    // this task can withdraw the card as soon as its id comes back.
    tokio::spawn(async move {
        if answer.is_closed() || Instant::now() >= expires {
            let _ = answer.send(Err("expired"));
            return;
        }
        let expected = Expected::of(&filing);
        let mut params = filing.params;
        params["expires_in_ms"] = json!(millis);
        let filed = route.call(wire::CONSENT_REQUEST, params).await;
        let id = match filed {
            Ok(value) => match value["elicitation_id"].as_str().filter(|id| !id.is_empty()) {
                Some(id) => id.to_owned(),
                None => {
                    let _ = answer.send(Err("consent_unavailable"));
                    return;
                }
            },
            Err(error) => {
                let _ = answer.send(Err(call_failure(error)));
                return;
            }
        };
        if wait(&mut *route, &id, &expected, expires, answer).await {
            let _ = route
                .call(wire::CONSENT_WITHDRAW, wire::id_params(&id))
                .await;
        }
    });
    Ok((received, expires))
}

/// What an answer to the filed card must match.
struct Expected {
    requester_ref: Value,
    digest: Option<String>,
    grants: Vec<Grant>,
    declines: Vec<String>,
}

struct Grant {
    id: String,
    require_presence: bool,
}

impl Expected {
    fn of(filing: &Filing) -> Self {
        let params = &filing.params;
        let choices = |effect: &'static str| {
            let options = params["options"].as_array().into_iter().flatten();
            options.filter_map(move |option| {
                let id = option["id"].as_str()?;
                (option["effect"] == effect).then_some((id, option))
            })
        };
        Self {
            requester_ref: params["requester_ref"].clone(),
            digest: filing
                .check_digest
                .then(|| digest(&params["transient_preview"])),
            grants: choices("grant")
                .map(|(id, option)| Grant {
                    id: id.to_owned(),
                    require_presence: option["require_presence"] == true,
                })
                .collect(),
            declines: choices("decline").map(|(id, _)| id.to_owned()).collect(),
        }
    }

    fn allows(&self, choice: &str, record: &Value) -> bool {
        self.grants.iter().any(|grant| {
            grant.id == choice && (!grant.require_presence || record["presence"] == "verified")
        })
    }

    fn is_answer_to(&self, record: &Record, id: &str) -> bool {
        record.elicitation_id == id
            && record.requester_ref.as_deref() == self.requester_ref.as_str()
            && record.requester_ref.is_some()
            && self
                .digest
                .as_ref()
                .is_none_or(|digest| record.raw["preview_digest"] == digest.as_str())
    }
}

/// The digest Approvals serves for a preview: SHA-256 over the label and the
/// text as canonical JSON (RFC 8785). For two strings that is JSON without
/// spaces and with the members in this order.
fn digest(preview: &Value) -> String {
    let canonical = format!(
        r#"{{"label":{},"text":{}}}"#,
        preview["label"], preview["text"]
    );
    format!("{:x}", Sha256::digest(canonical))
}

/// Return true when the filed card still needs a withdrawal request.
async fn wait(
    route: &mut dyn CingulateRoute,
    id: &str,
    expected: &Expected,
    expires: Instant,
    mut answer: oneshot::Sender<Result<Answer, Stop>>,
) -> bool {
    loop {
        let remaining = expires
            .saturating_duration_since(Instant::now())
            .as_millis() as u64;
        if remaining == 0 || answer.is_closed() {
            let _ = answer.send(Err("expired"));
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
                Some(record) if expected.is_answer_to(&record, id) => record,
                _ => {
                    let _ = answer.send(Err("consent_unavailable"));
                    return true;
                }
            },
            Err(error) => {
                let _ = answer.send(Err(call_failure(error)));
                return true;
            }
        };
        let (code, withdraw) = match (record.state, record.answered_choice_id) {
            (CardState::Pending, _) => {
                tokio::select! {
                    _ = answer.closed() => return true,
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {},
                }
                continue;
            }
            (CardState::Answered, Some(choice)) if expected.allows(&choice, &record.raw) => {
                let (accepted, applied) = oneshot::channel();
                // Only the invocation that owns the matching open review can
                // turn this answer into approval. No other consumer sees it.
                return answer.send(Ok(Answer { choice, accepted })).is_err()
                    || applied.await.is_err();
            }
            (CardState::Answered, Some(choice)) if expected.declines.contains(&choice) => {
                ("declined", false)
            }
            (CardState::Expired, _) => ("expired", false),
            (CardState::Withdrawn, _) => ("withdrawn", false),
            _ => ("consent_unavailable", true),
        };
        let _ = answer.send(Err(code));
        return withdraw;
    }
}

fn call_failure(error: CallError) -> Stop {
    match error {
        CallError::NotLive => "withdrawn",
        CallError::Refused(refused) => match refused.code {
            RefusalCode::Expired => "expired",
            RefusalCode::Cancelled => "cancelled",
            RefusalCode::Unknown(code) if code == "preview_unavailable" => "withdrawn",
            _ => "consent_unavailable",
        },
        _ => "consent_unavailable",
    }
}

#[cfg(test)]
#[test]
fn the_digest_is_the_one_approvals_serves() {
    for (set, file, filing, read) in [
        (
            "transient-preview-once-v1",
            "phone.json",
            "/new_reader/file/params/transient_preview",
            "/new_reader/requester_get/reply/result/preview_digest",
        ),
        (
            "transient-preview-v1",
            "requester-reads.json",
            "/file/params/transient_preview",
            "/get_answered/reply/result/preview_digest",
        ),
    ] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/vectors")
            .join(set)
            .join(file);
        let sample: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let preview = sample.pointer(filing).unwrap();
        assert_eq!(
            digest(preview),
            sample.pointer(read).unwrap().as_str().unwrap()
        );
    }
}
