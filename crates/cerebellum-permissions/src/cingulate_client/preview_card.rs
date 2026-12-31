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

use crate::ability_grants::organizer::ChangeOffer;
use crate::cingulate_client::{
    desk::ConsentDesk,
    features::CingulateFeatures,
    live_call::LiveCall,
    route::{CallError, CingulateRoute},
    wire::{self, CardState, Record, RefusalCode},
};

const MAX_LIFETIME: Duration = Duration::from_secs(10 * 60);
const AWAIT_MS: u64 = 1_000;

/// The code of the refusal the call ends with.
pub type Stop = &'static str;

/// A route opened by the consent desk for the live call, not a supplied transport.
pub struct PreviewRoute(Box<dyn CingulateRoute>);

impl PreviewRoute {
    pub fn features(&self) -> Option<CingulateFeatures> {
        self.0.features()
    }
}

/// Refuse an Approvals service that doesn't tell every device to show the
/// complete text before it can allow anything.
pub async fn open(desk: &ConsentDesk, live: &LiveCall) -> Result<PreviewRoute, Stop> {
    let route = desk.open_live_route(live).await.map_err(call_failure)?;
    if !route
        .features()
        .is_some_and(|features| features.transient_preview_once)
    {
        return Err("consent_unavailable");
    }
    Ok(PreviewRoute(route))
}

/// A card to file. `params` is the whole request except for how long the card
/// lasts and the negotiated `words`. Its `requester_ref` must be used for no other card.
#[derive(Debug)]
pub struct Filing {
    pub params: Value,
    pub words: Option<Value>,
}

/// A choice that allows something, and that was on the card.
pub struct Answer {
    choice: String,
    standing: Option<StandingAnswer>,
    /// Send this once the answer counts. Without it the card is withdrawn.
    accepted: oneshot::Sender<()>,
}

impl Answer {
    pub fn choice(&self) -> &str {
        &self.choice
    }

    /// Accept this answer. Only a verified standing choice carries a permission
    /// receipt, and that receipt can be consumed only once.
    pub fn into_standing(self) -> Option<StandingAnswer> {
        let _ = self.accepted.send(());
        self.standing
    }
}

/// Proof from the consent desk of the standing choice on one complete preview.
/// A standing approval consumes its proof; it cannot be saved from the same
/// answer a second time.
///
/// ```compile_fail
/// use cerebellum_permissions::cingulate_client::preview_card::StandingAnswer;
/// fn copy(answer: StandingAnswer) -> StandingAnswer { answer.clone() }
/// ```
pub struct StandingAnswer(ChangeOffer);

impl StandingAnswer {
    pub(crate) fn into_offer(self) -> ChangeOffer {
        self.0
    }
}

pub type Decision = oneshot::Receiver<Result<Answer, Stop>>;

pub fn file(
    PreviewRoute(mut route): PreviewRoute,
    filing: Filing,
    cutoff: Instant,
    offer: Option<ChangeOffer>,
) -> Result<(Decision, Instant), Stop> {
    let always = filing.params["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|option| option["id"] == "always")
        .collect::<Vec<_>>();
    let valid_offer = matches!(always.as_slice(), [choice] if choice["require_presence"] == true && choice["effect"] == "grant");
    if (offer.is_some() && (!valid_offer || filing.params["transient_preview"]["complete"] != true))
        || (offer.is_none() && !always.is_empty())
    {
        return Err("consent_unavailable");
    }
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
        let filed = request(&mut *route, filing, millis, expires, &answer).await;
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
        if wait(&mut *route, &id, &expected, expires, answer, offer).await {
            let _ = route
                .call(wire::CONSENT_WITHDRAW, wire::id_params(&id))
                .await;
        }
    });
    Ok((received, expires))
}

async fn request(
    route: &mut dyn CingulateRoute,
    filing: Filing,
    millis: u64,
    expires: Instant,
    answer: &oneshot::Sender<Result<Answer, Stop>>,
) -> Result<Value, CallError> {
    let Filing { mut params, words } = filing;
    params["expires_in_ms"] = json!(millis);
    let takes_words = route.features().is_some_and(|features| features.card_words);
    let Some(words) = words.filter(|_| takes_words) else {
        return route.call(wire::CONSENT_REQUEST, params).await;
    };

    let mut translated = params.clone();
    translated["words"] = words;
    let filed = route.call(wire::CONSENT_REQUEST, translated).await;
    let left = expires
        .saturating_duration_since(Instant::now())
        .as_millis() as u64;
    // The rejection leaves no card. Retry just once, without the facts, while the
    // invocation can still take an answer.
    if matches!(&filed, Err(CallError::Refused(refusal)) if refusal.words_incomplete())
        && left > 0
        && !answer.is_closed()
    {
        params["expires_in_ms"] = json!(left);
        return route.call(wire::CONSENT_REQUEST, params).await;
    }
    filed
}

/// What an answer to the filed card must match.
struct Expected {
    requester_ref: Value,
    digest: String,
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
            digest: digest(&params["transient_preview"]),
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
            && record.raw["preview_digest"] == self.digest.as_str()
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
    offer: Option<ChangeOffer>,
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
                let standing = if choice == "always" {
                    match offer {
                        Some(offer) if offer.is_withdrawn() => {
                            let _ = answer.send(Err("withdrawn"));
                            return true;
                        }
                        Some(offer) => Some(StandingAnswer(offer)),
                        None => None,
                    }
                } else {
                    None
                };
                let (accepted, applied) = oneshot::channel();
                // Only the invocation that owns the matching open review can
                // turn this answer into approval. No other consumer sees it.
                return answer
                    .send(Ok(Answer {
                        choice,
                        accepted,
                        standing,
                    }))
                    .is_err()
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
            .join("../cerebellum/tests/vectors")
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

#[cfg(test)]
#[tokio::test]
async fn preview_card_negotiates_words_and_retries_only_once_without_them() {
    use crate::cingulate_client::{route::BoxFuture, wire::Refusal};

    struct Peer {
        card_words: bool,
        refusals: usize,
        sent: Vec<Value>,
    }

    impl CingulateRoute for Peer {
        fn features(&self) -> Option<CingulateFeatures> {
            Some(CingulateFeatures {
                card_words: self.card_words,
                ..Default::default()
            })
        }

        fn call<'a>(
            &'a mut self,
            method: &'a str,
            params: Value,
        ) -> BoxFuture<'a, Result<Value, CallError>> {
            assert_eq!(method, wire::CONSENT_REQUEST);
            self.sent.push(params);
            let refused = self.sent.len() <= self.refusals;
            Box::pin(async move {
                if refused {
                    Err(CallError::Refused(Refusal {
                        code: RefusalCode::InvalidRequest,
                        message: "words.title does not match".into(),
                        reason: Some("words_incomplete".into()),
                    }))
                } else {
                    Ok(json!({"elicitation_id": "el"}))
                }
            })
        }
    }

    let preview = json!({"label": "Change", "complete": true, "text": "Title: “Dinner”"});
    let params = json!({"title": "Delete an event", "transient_preview": preview, "requester_ref": "review"});
    let words = json!({"title": {"code": "change_item", "values": {"change": "events.delete"}}});
    for (card_words, refusals, requests) in
        [(false, 0, 1), (true, 0, 1), (true, 1, 2), (true, 2, 2)]
    {
        let mut peer = Peer {
            card_words,
            refusals,
            sent: vec![],
        };
        let (answer, _receiver) = oneshot::channel();
        let expires = Instant::now() + Duration::from_secs(60);
        let filing = Filing {
            params: params.clone(),
            words: Some(words.clone()),
        };
        let expected = Expected::of(&filing);
        let filed = request(&mut peer, filing, 60_000, expires, &answer).await;
        assert_eq!(filed.is_ok(), refusals < 2);
        assert_eq!(peer.sent.len(), requests);
        for (index, mut sent) in peer.sent.into_iter().enumerate() {
            let object = sent.as_object_mut().unwrap();
            assert_eq!(
                object.remove("words"),
                (card_words && index == 0).then(|| words.clone())
            );
            let life = object.remove("expires_in_ms").unwrap().as_u64().unwrap();
            assert!((1..=60_000).contains(&life));
            assert_eq!(sent.to_string(), params.to_string());
            assert_eq!(digest(&sent["transient_preview"]), expected.digest);
        }
    }

    let mut altered = preview.clone();
    altered["text"] = json!("Title: “Lunch”");
    assert_ne!(digest(&preview), digest(&altered));
}
