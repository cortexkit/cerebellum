//! The parameters and management replies of `mail.next_batch`. A notice
//! describes a group of arrivals, never an address or a message.

use serde_json::{json, Value};

use super::assigned_fields::{revision, token, MAX_ASSIGNMENT};
use super::batches::{Disposition, NotNow, Refusal, Reply, Request, SettlementRequest};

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

/// For a change to notice progress, save the new state first. Only then
/// call `Proposal::publish` to obtain the reply for this envelope.
pub(super) fn response(reply: Result<Reply, Refusal>) -> Value {
    let result = match reply {
        Ok(Reply::Batch {
            position,
            batch_ref,
            count,
            checked_at_ms,
        }) => json!({
            "outcome":"batch", "position":position, "batch_ref":batch_ref,
            "count":count, "checked_at_ms":checked_at_ms
        }),
        Ok(Reply::Nothing { position, more }) => json!({
            "outcome":"nothing", "position":position, "more":more
        }),
        Ok(Reply::NotNow(NotNow::BatchChanged {
            revision,
            position,
            batch_ref,
        })) => {
            let mut state = json!({"code":"batch_changed"});
            if let Some(old) = revision {
                state["revision"] = json!(old.to_string());
            }
            json!({"outcome":"not_now", "state":state, "position":position, "batch_ref":batch_ref})
        }
        Ok(Reply::NotNow(NotNow::PositionReset)) => json!({
            "outcome":"not_now", "state":{"code":"position_reset"}
        }),
        Err(Refusal::SettlementRefused) => {
            return json!({"error":{
                "code":"settlement_refused",
                "message":"The earlier notice could not be confirmed. Check this assignment again."
            }})
        }
        Err(Refusal::WrongBinding | Refusal::StaleRevision) => {
            return json!({"error":{
                "code":"assignment_not_current",
                "message":"Read the current assignment before checking this address."
            }})
        }
        Err(Refusal::WrongRequest) => {
            return json!({"error":{
                "code":"invalid_request", "message":"Check the mail notice request."
            }})
        }
        Ok(Reply::NotNow(NotNow::Unavailable))
        | Err(
            Refusal::InvalidScan | Refusal::InvalidImage | Refusal::Entropy | Refusal::Collision,
        ) => {
            json!({"outcome":"not_now", "state":{"code":"unknown"}})
        }
    };
    json!({"result":result})
}
