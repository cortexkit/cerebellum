use std::{collections::BTreeMap, sync::Mutex as SyncMutex, time::Duration};

use serde_json::{json, Value};

use crate::cingulate_client::desk::Ending;

/// How long a question the person usually answers from a phone may stay open:
/// a browser grant, or re-identifying the profile root.
///
/// Both are scoped decisions that change nothing until answered, and the agent
/// is only waiting, so the deadline is sized to how long a person takes to
/// notice a phone prompt rather than to a desk session. Measured: an operator
/// answered a grant after about 12 minutes, after a 5-minute deadline had
/// already expired it.
pub const PHONE_CONSENT_DEADLINE: Duration = Duration::from_secs(30 * 60);

/// A card ready to be raised, separate from the evidence used to apply its answer.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedQuestion {
    pub ask_id: String,
    pub body: Value,
    pub deadline: Duration,
}

/// What a consent question settled by `ask_id` is reported as on the next
/// request for the same thing, when the carrier said it could put the question
/// to nobody. The remedy deliberately does not say to wait or to ask again:
/// the new question goes out anyway, and it reaches nobody either until the
/// caller's consent route can reach a person.
pub fn previous_request_not_put_to_anyone(ask_id: &str) -> Value {
    json!({
        "ask_id": ask_id,
        "disposition": "not_put_to_anyone",
        "remedy": "the previous question was shown to no one; this one is put the same way and reaches no one either until the caller's consent route can put it to a person",
    })
}

/// Note how a consent question about `key` ended, for the next request about
/// the same thing. Only a question nobody was shown is remembered. Any ending
/// that shows a person was reached (an answer, or silence from someone who was
/// asked) clears an earlier note, since it is now stale. A question that could
/// not be sent, or one withdrawn before it ended, says nothing about whether a
/// person is reachable, so it leaves the note as it was.
pub fn note_reachability<K: Ord>(
    unreached: &SyncMutex<BTreeMap<K, String>>,
    key: K,
    ask_id: &str,
    ending: Option<&Ending>,
) {
    match ending {
        Some(Ending::NotPutToAnyone) => {
            unreached.lock().unwrap().insert(key, ask_id.to_string());
        }
        Some(Ending::Granted { .. } | Ending::Declined { .. } | Ending::NoAnswer) => {
            unreached.lock().unwrap().remove(&key);
        }
        Some(Ending::DeliveryFailed | Ending::Withdrawn | Ending::NoCard(_)) | None => {}
    }
}

pub fn ending_from_answer(answer: &Value) -> Ending {
    Ending::Granted {
        choice_id: answer["decision"].as_str().unwrap_or_default().to_string(),
    }
}

/// A stateless description of a missing permission, not an authorization credential.
/// The checksum rejects damaged or edited descriptions; possession grants no access.
pub fn encode_grant(value: Value) -> String {
    let bytes = serde_json::to_vec(&value).expect("grant description serializes");
    use sha2::{Digest, Sha256};
    format!(
        "g1.{}.{:x}",
        cerebellum_core::serde_base64::encode(&bytes),
        Sha256::digest(&bytes)
    )
}
