//! The requester half of Cingulate's consent wire, as Cingulate's contract
//! `consent-requester-v2` (on top of `consent-requester-v1`) defines it.
//!
//! Requests are `{method, params}` envelopes; a success is `{result: ...}`;
//! a refusal is a transport Error frame whose body carries a string `code` and
//! `message`, never a result object. Nothing here decides what a card means:
//! this file only builds request bodies and reads the parts of a reply the
//! client branches on.

use serde_json::{json, Map, Value};

/// The module id of the consent module, the route target of every call.
pub const CINGULATE_MODULE_ID: &str = "cingulate";

pub const CONSENT_REQUEST: &str = "consent.request";
pub const CONSENT_AWAIT: &str = "consent.await";
pub const CONSENT_GET: &str = "consent.get";
pub const CONSENT_ANSWERS: &str = "consent.answers";
pub const CONSENT_ACK: &str = "consent.ack";
pub const CONSENT_WITHDRAW: &str = "consent.withdraw";
pub const CONSENT_REPORT_EXECUTION: &str = "consent.report_execution";
pub const CONSENT_DETACH: &str = "consent.detach";
pub const PERMISSIONS_REPORT_REMOVED: &str = "permissions.report_removed";
#[cfg(any(test, permission_fixtures))]
pub use given_method::PERMISSIONS_REPORT_GIVEN;
#[cfg(not(any(test, permission_fixtures)))]
pub(crate) use given_method::PERMISSIONS_REPORT_GIVEN;

mod given_method {
    pub const PERMISSIONS_REPORT_GIVEN: &str = "permissions.report_given";
}

/// The longest single `consent.await` Cingulate honours; a longer timeout is
/// capped to this, so asking for more only hides how long the wait really is.
pub const AWAIT_CAP_MS: u64 = 120_000;

/// The only kind cerebellum may raise. Cingulate refuses every other kind
/// from `reserved:cerebellum` with `elicitation_requester_refused`.
pub const KIND_CONSENT: &str = "consent";

/// One request body, serialized exactly as it goes on the wire.
pub fn envelope(method: &str, params: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({"method": method, "params": params}))
        .expect("a JSON value always serializes")
}

pub fn await_params(elicitation_id: &str, timeout_ms: u64) -> Value {
    json!({"elicitation_id": elicitation_id, "timeout_ms": timeout_ms.min(AWAIT_CAP_MS)})
}

pub fn id_params(elicitation_id: &str) -> Value {
    json!({"elicitation_id": elicitation_id})
}

pub fn answers_params(since: i64) -> Value {
    json!({"since": since})
}

pub fn ack_params(cursor: i64) -> Value {
    json!({"cursor": cursor})
}

/// The answers to every card of this module, on a route without a session.
pub fn own_answers_params(since: i64) -> Value {
    json!({"since": since, "all_scopes": true})
}

pub fn own_ack_params(cursor: i64) -> Value {
    json!({"cursor": cursor, "all_scopes": true})
}

/// What the requester did with an answered card, reported once it is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Execution {
    Executed,
    ApprovedNotExecuted,
    OutcomeUnknown,
}

/// These predefined execution reasons avoid sending arbitrary diagnostics to the phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionReason {
    SessionEnded,
    TargetGone,
    GrantStoreUnavailable,
    RefusedAtDispatch,
    /// The permission is saved, but whoever asked is gone, so this one use
    /// didn't happen.
    NobodyWaits,
}

impl ExecutionReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionEnded => "session_ended",
            Self::TargetGone => "target_gone",
            Self::GrantStoreUnavailable => "grant_store_unavailable",
            Self::RefusedAtDispatch => "refused_at_dispatch",
            Self::NobodyWaits => "nobody_waits",
        }
    }
}

impl Execution {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Executed => "executed",
            Self::ApprovedNotExecuted => "approved_not_executed",
            Self::OutcomeUnknown => "outcome_unknown",
        }
    }
}

pub fn report_execution_params(elicitation_id: &str, execution: Execution) -> Value {
    json!({"elicitation_id": elicitation_id, "execution": execution.as_str()})
}

pub fn report_execution_with_reason(
    elicitation_id: &str,
    execution: Execution,
    reason: Option<ExecutionReason>,
) -> Value {
    let mut params = report_execution_params(elicitation_id, execution);
    if execution == Execution::ApprovedNotExecuted {
        if let Some(reason) = reason {
            params["reason"] = Value::from(reason.as_str());
        }
    }
    params
}

/// Whether `value` may be sent as `requester_ref`: 1 to 128 printable ASCII
/// characters (bytes 0x20 to 0x7e). Cingulate refuses anything else, and a
/// refused request is a card nobody sees, so an unfit key is left off rather
/// than sent.
pub fn is_requester_ref(value: &str) -> bool {
    (1..=128).contains(&value.len()) && value.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
}

/// Every refusal code a requester can receive: the shared transport codes and
/// the requester-specific ones of the v2 contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefusalCode {
    RequestTooLarge,
    InvalidEnvelope,
    UnknownMethod,
    ConsentUnavailable,
    StoreError,
    Cancelled,
    RequesterRefused,
    InvalidRequest,
    UnknownKind,
    FailClosedRequired,
    ConsentRetired,
    AccessNoHead,
    AccessUnavailable,
    NotOwner,
    NotFound,
    InvalidExecution,
    RequestConflict,
    Expired,
    /// A code this client does not know. Read as a failure of the call,
    /// never as a grant.
    Unknown(String),
}

impl RefusalCode {
    pub fn parse(code: &str) -> Self {
        match code {
            "elicitation_request_too_large" => Self::RequestTooLarge,
            "invalid_request" => Self::InvalidEnvelope,
            "unknown_method" => Self::UnknownMethod,
            "consent_unavailable" => Self::ConsentUnavailable,
            "elicitation_store_error" => Self::StoreError,
            "cancelled" => Self::Cancelled,
            "elicitation_requester_refused" => Self::RequesterRefused,
            "elicitation_invalid_request" => Self::InvalidRequest,
            "elicitation_unknown_kind" => Self::UnknownKind,
            "elicitation_fail_closed_required" => Self::FailClosedRequired,
            "consent_retired" => Self::ConsentRetired,
            "access_no_head" => Self::AccessNoHead,
            "access_unavailable" => Self::AccessUnavailable,
            "elicitation_not_owner" => Self::NotOwner,
            "elicitation_not_found" => Self::NotFound,
            "elicitation_invalid_execution" => Self::InvalidExecution,
            "elicitation_request_conflict" => Self::RequestConflict,
            "elicitation_expired" => Self::Expired,
            other => Self::Unknown(other.to_string()),
        }
    }
}

/// A refusal as Cingulate sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: RefusalCode,
    pub message: String,
    /// The word in the refusal's `detail` that tells apart refusals with one code.
    pub reason: Option<String>,
}

impl Refusal {
    /// Whether the card's facts don't cover exactly its texts. Nothing was filed, and
    /// the same card without the facts is one that Cingulate takes.
    pub fn words_incomplete(&self) -> bool {
        self.code == RefusalCode::InvalidRequest
            && self.reason.as_deref() == Some("words_incomplete")
    }

    /// The refusal in an Error frame body, or `None` when the body is not
    /// shaped like one.
    pub fn from_error_body(body: &[u8]) -> Option<Self> {
        let value: Value = serde_json::from_slice(body).ok()?;
        Some(Self {
            code: RefusalCode::parse(value.get("code")?.as_str()?),
            message: value
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            reason: value
                .pointer("/detail/reason")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }
}

/// The `result` member of a success reply, or `None` when the reply has none.
pub fn result_of(body: &[u8]) -> Option<Value> {
    let mut value: Value = serde_json::from_slice(body).ok()?;
    value.get_mut("result").map(Value::take)
}

/// A card's lifecycle state as a requester record reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardState {
    Pending,
    Answered,
    Expired,
    Withdrawn,
    /// A state this client does not know: never read as answered.
    Other(String),
}

/// The parts of a requester record the client branches on. The whole record
/// is kept in `raw` for callers that need more.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub elicitation_id: String,
    pub state: CardState,
    /// Present only on an answered card.
    pub answered_choice_id: Option<String>,
    pub requester_ref: Option<String>,
    /// Set by `consent.detach` on a pending card.
    pub detached: bool,
    pub raw: Value,
    /// The suspend-inclusive elapsed reading, in nanoseconds, that the
    /// consent desk took when the reply carrying this record arrived, before
    /// any settlement or ordering. Not part of the wire format: `None` for a
    /// record parsed anywhere else, and never filled in later.
    pub received_uptime_ns: Option<u64>,
    answered_uptime_ms: Option<u64>,
    /// What became of the signed permission that came with the answer. Not part of the
    /// wire format either: it's set by whoever took it in, before the answer is applied.
    pub enclosed: Option<crate::fleet_permissions::Enclosed>,
}

impl Record {
    /// The signed permissions that came with the answer. `None` means that the choice
    /// counts on this computer only. Anything unreadable counts as something that came.
    pub fn grant_containers(&self) -> Option<&[Value]> {
        let containers = self.raw.get("grant_containers")?;
        let containers = containers.as_array().map_or(&[][..], Vec::as_slice);
        let none = self.raw["grant_containers"].is_array() && containers.is_empty();
        (!none).then_some(containers)
    }

    /// The choice a person made in the Alfonso app on this computer.
    ///
    /// That app asks the vault first and answers the card afterwards, so its
    /// answer has no envelope. The record still has the vault requests that the
    /// card was raised for, and the answer counts only when that is exactly the
    /// one asked about. Taking its Allow releases nothing: the vault is asked
    /// again and decides from its own record.
    fn local_app_decision(&self, request_id: &str) -> Option<&'static str> {
        let items = self.raw["secret_use"]["items"].as_array()?;
        if self.raw["answered_surface"] != "operator_app"
            || self.raw.get("answered_device").is_some()
            || items.len() != 1
            || items[0]["request_id"] != request_id
        {
            return None;
        }
        match self.answered_choice_id.as_deref() {
            Some("allow") => Some("allow"),
            Some("decline") => Some("decline"),
            _ => None,
        }
    }

    /// Select the effective answer for one vault request, including a declined
    /// item omitted from a batch's allow envelope.
    /// An Allow without the vault's details counts only from the Alfonso app on
    /// this computer. A missing item or a mismatched request_id never grants
    /// it. Allows also require a recognized duration and envelope-hash shape.
    pub fn secret_use_decision(&self, request_id: &str) -> Option<&'static str> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Answer {
            decision: String,
            duration: Option<String>,
            items: Vec<Item>,
            envelope_sha256: Option<String>,
        }
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Item {
            request_id: String,
            decision: String,
        }
        let Some(answer) = self.raw.get("secret_use_answer") else {
            return self.local_app_decision(request_id);
        };
        let answer: Answer = serde_json::from_value(answer.clone()).ok()?;
        if answer.items.is_empty()
            || answer.items.len() > 16
            || answer.items.iter().enumerate().any(|(index, item)| {
                !matches!(item.decision.as_str(), "allow" | "decline")
                    || answer.items[..index]
                        .iter()
                        .any(|previous| previous.request_id == item.request_id)
            })
        {
            return None;
        }
        let item = answer
            .items
            .iter()
            .find(|item| item.request_id == request_id)?;
        match answer.decision.as_str() {
            "allow"
                if matches!(
                    answer.duration.as_deref(),
                    Some("once" | "hour" | "session" | "permanent")
                ) && answer.envelope_sha256.as_deref().is_some_and(|hash| {
                    hash.len() == 64
                        && hash
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                }) =>
            {
                Some(if item.decision == "allow" {
                    "allow"
                } else {
                    "decline"
                })
            }
            "decline"
                if answer.items.iter().all(|item| item.decision == "decline")
                    && answer.duration.is_none()
                    && answer.envelope_sha256.is_none() =>
            {
                Some("decline")
            }
            _ => None,
        }
    }

    pub fn parse(value: Value) -> Option<Self> {
        let object: &Map<String, Value> = value.as_object()?;
        let elicitation_id = object.get("elicitation_id")?.as_str()?.to_string();
        let state = match object.get("state")?.as_str()? {
            "pending" => CardState::Pending,
            "answered" => CardState::Answered,
            "expired" => CardState::Expired,
            "withdrawn" => CardState::Withdrawn,
            other => CardState::Other(other.to_string()),
        };
        let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_string);
        Some(Self {
            elicitation_id,
            state,
            answered_choice_id: text("answered_choice_id"),
            requester_ref: text("requester_ref"),
            detached: object.get("detached").and_then(Value::as_bool) == Some(true),
            raw: value,
            received_uptime_ns: None,
            answered_uptime_ms: None,
            enclosed: None,
        })
    }

    /// This record as delivered in a reply that arrived when the consent
    /// desk's elapsed clock read `received_uptime_ns`.
    pub fn received_at(mut self, received_uptime_ns: Option<u64>) -> Self {
        self.received_uptime_ns = received_uptime_ns;
        self.answered_uptime_ms = self.raw.get("answered_uptime_ms").and_then(Value::as_u64);
        self
    }

    /// The suspend-inclusive uptime, in whole milliseconds since boot rounded
    /// down, at which the local computer first accepted the answer. `None`
    /// unless the received record carried an unsigned integer.
    pub fn answered_uptime_ms(&self) -> Option<u64> {
        self.answered_uptime_ms
    }

    pub fn is_settled(&self) -> bool {
        !matches!(self.state, CardState::Pending)
    }
}

/// One page of `consent.answers`.
#[derive(Debug, Clone, PartialEq)]
pub struct AnswersPage {
    /// After 24 hours Cingulate replaces an unacknowledged answer with only its
    /// id, expired state and settlement time. This tombstone clears the local
    /// pending card as an answer lost; it contains no evidence of a choice.
    pub records: Vec<Record>,
    /// Rows that cannot be interpreted by this reader. The cursor is still
    /// usable for paging, but must not be acknowledged past any of these rows.
    pub unread: usize,
    pub cursor: i64,
    /// Present on a partial page: pass it as the next `since`.
    pub continuation: Option<i64>,
}

impl AnswersPage {
    pub fn parse(value: &Value) -> Option<Self> {
        let rows = value.get("records")?.as_array()?;
        let records: Vec<_> = rows
            .iter()
            .filter_map(|row| Record::parse(row.clone()))
            .filter(|record| {
                !record.elicitation_id.is_empty() && !matches!(record.state, CardState::Other(_))
            })
            .collect();
        Some(Self {
            unread: rows.len() - records.len(),
            records,
            cursor: value.get("cursor")?.as_i64()?,
            continuation: value.get("continuation").and_then(Value::as_i64),
        })
    }
}
