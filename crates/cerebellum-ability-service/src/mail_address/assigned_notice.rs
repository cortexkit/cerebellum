//! The parameters and management replies of `mail.next_batch`. A notice
//! describes a group of arrivals, never an address or a message.

#[cfg(test)]
use serde_json::json;
use serde_json::Value;

use super::assigned_fields::{revision, token, MAX_ASSIGNMENT};
use super::batches::{Disposition, Request, SettlementRequest};
#[cfg(test)]
use super::batches::{Refusal, Reply};

#[cfg(test)]
mod tests;

pub(super) struct Query<'a> {
    pub assignment_id: &'a str,
    pub request: Request<'a>,
}

fn settlement(value: &Value) -> Option<SettlementRequest<'_>> {
    let fields = value.as_object()?;
    if fields.len() != 4 {
        return None;
    }
    Some(SettlementRequest {
        revision: revision(fields.get("revision")?)?,
        position: fields.get("position")?.as_str()?,
        batch_ref: fields.get("batch_ref")?.as_str()?,
        disposition: match fields.get("disposition")?.as_str()? {
            "accepted" => Disposition::Accepted,
            "discard" => Disposition::Discard,
            _ => return None,
        },
    })
}

pub(super) fn parse(params: &Value) -> Option<Query<'_>> {
    let fields = params.as_object()?;
    let assignment_id = token(fields.get("assignment_id")?, MAX_ASSIGNMENT)?;
    // Null requests the provider's current position. It is not the default
    // for a missing or malformed acknowledgment.
    let accepted_position = match fields.get("accepted_position")? {
        Value::Null => None,
        other => Some(other.as_str()?),
    };
    let discard_batch_ref = match fields.get("discard_batch_ref") {
        None => None,
        Some(value) => Some(value.as_str()?),
    };
    let settle_previous = match fields.get("settle_previous") {
        None => None,
        Some(value) => Some(settlement(value)?),
    };
    if fields.len()
        != 3 + usize::from(discard_batch_ref.is_some()) + usize::from(settle_previous.is_some())
    {
        return None;
    }
    let request = Request {
        revision: revision(fields.get("revision")?)?,
        accepted_position,
        discard_batch_ref,
        settle_previous,
    };
    request.validate().ok()?;
    Some(Query {
        assignment_id,
        request,
    })
}

#[cfg(test)]
pub(super) fn response(reply: Result<Reply, Refusal>) -> Value {
    serde_json::from_slice(&super::source::service::wire::notice(reply)).unwrap()
}
