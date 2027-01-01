//! Carried streams (agent-data contract §7.11): flags this participant wrote
//! on an earlier computer, handed back by their exact stream names when this
//! computer's flags for the agent did not travel through a normal export.
//!
//! The driver names at most one stream per agent here, because prepare writes
//! one stream per marked agent and none for an unmarked one. The stream is
//! checked against the digest index at the descriptor's end, then read with
//! a plain `session.read` from offset 0, without a `cutId`. The bytes are
//! independently checked against the digest before any flag is applied.
//! Its name always comes from the descriptor, never from a cut id.
//!
//! This module also holds the two `agent.waiting_for` checks that guard moves
//! of an agent whose flags are still on their way: a source refuses to export
//! flags for an agent that is waiting, and a late import proceeds only for the
//! cut that is waiting.

use super::{transfer::Item, *};
use crate::agent_data::waiting::{Source as WaitingSource, Unread, Waiting, WaitingReader};
use cortexkit_role_agent_data::{
    errors::{carried_stream_invalid_reason as reason, CarriedStreamInvalidDetail, Detail},
    request::{Carried, CarriedKind, CarriedStream},
};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::time::Instant;

/// How long one agent-data request may spend asking Entorhinal whether its
/// agents are waiting, across all of its refs.
const WAITING_READ_LIMIT: Duration = Duration::from_secs(5);

fn deadline(limit: Duration) -> Instant {
    let end = Instant::now() + limit;
    cerebellum_core::call_context::CALL_DEADLINE
        .try_with(|inbound| end.min(*inbound))
        .unwrap_or(end)
}

/// The `carried` member of a request, on the ops that accept it.
pub(super) fn of(request: &Request) -> Option<&Carried> {
    match request {
        Request::Diverged(r) | Request::Import(r) | Request::Activate(r) => r.carried.as_ref(),
        _ => None,
    }
}

/// Refuses a `carried` value this participant could not have written: it
/// must name the request's only ref, and at most one stream.
pub(super) fn check_shape(
    refs: &cortexkit_role_agent_data::refs::Refs,
    carried: &Carried,
) -> Result<(), ErrorBody> {
    match refs.as_slice() {
        [only] if only.r#ref == carried.agent_id => {}
        _ => {
            return Err(error(
                RefusalCode::InvalidRequest,
                "carried must name the request's only agent ref",
            ))
        }
    }
    if carried.streams.len() > 1 {
        return Err(error(
            RefusalCode::InvalidRequest,
            "carried names more than the one stream this participant writes per agent",
        ));
    }
    Ok(())
}

fn invalid(stream: &CarriedStream, why: &str) -> ErrorBody {
    ErrorBody::with_typed_detail(
        Detail::CarriedStreamInvalid(CarriedStreamInvalidDetail::new(
            stream.session_ref.clone(),
            why,
        )),
        "carried marks stream cannot be read or verified",
    )
}

/// The reason given when the stream holds a valid flags payload for an agent
/// other than the one carried. The contract leaves `reason` open; a hash
/// that matches the descriptor is not a digest mismatch.
const WRONG_AGENT: &str = "wrong_agent";

fn door_refusal(stream: &CarriedStream, refusal: ErrorBody) -> ErrorBody {
    match refusal.code.as_str() {
        code @ (reason::DIGEST_UNINDEXED | reason::BELOW_FLOOR | reason::OFFSET_OUT_OF_RANGE) => {
            invalid(stream, code)
        }
        reason::DIGEST_MISMATCH | "verify_failed" => invalid(stream, reason::DIGEST_MISMATCH),
        _ => unavailable("session door did not verify or serve the carried stream"),
    }
}

async fn carried_call(
    door: &dyn door::Door,
    deadline: Instant,
    stream: &CarriedStream,
    method: &str,
    params: Value,
) -> Result<Value, ErrorBody> {
    let timed_out = || unavailable("carried stream read deadline exceeded");
    if Instant::now() >= deadline {
        return Err(timed_out());
    }
    let reply = tokio::time::timeout_at(deadline, door.call(method, params))
        .await
        .map_err(|_| timed_out())?;
    // A reply and its timeout can become ready on the same poll.
    if Instant::now() >= deadline {
        return Err(timed_out());
    }
    reply.map_err(|e| door_refusal(stream, e))
}

fn check_index(stream: &CarriedStream, reply: &Value) -> Result<(), ErrorBody> {
    let broken = || unavailable("inconsistent session.digest reply");
    let floor = reply["floor"].as_u64().ok_or_else(broken)?;
    if reply["end"].as_u64() != Some(stream.end) || floor > stream.end {
        return Err(broken());
    }
    let digest = reply["digest"]
        .as_str()
        .filter(|text| text.len() == 64 && door::is_lower_hex(text))
        .ok_or_else(broken)?;
    if digest != stream.digest {
        return Err(invalid(stream, reason::DIGEST_MISMATCH));
    }
    // The index retains the digest of the original bytes after a trim, but
    // the reader can no longer retrieve the whole document from offset zero.
    if floor > 0 {
        return Err(invalid(stream, reason::BELOW_FLOOR));
    }
    Ok(())
}

/// A short page can make progress. Only a coherent reply that reports an
/// earlier stream end can prove that the transferred range is no longer available.
fn carried_page(
    stream: &CarriedStream,
    offset: u64,
    limit: u64,
    reply: &Value,
) -> Result<Vec<u8>, ErrorBody> {
    let broken = || unavailable("inconsistent session.read page");
    let stream_end = reply["streamEnd"].as_u64().ok_or_else(broken)?;
    let next = reply["endOffset"].as_u64().ok_or_else(broken)?;
    if reply["fromOffset"].as_u64() != Some(offset)
        || next < offset
        || (next == offset && next != stream_end)
        || next > offset + limit
        || next > stream_end
    {
        return Err(broken());
    }
    // Bound the allocation before decoding the two hex digits per byte.
    let text = reply["bytes"]
        .as_str()
        .filter(|text| text.len() as u64 == 2 * (next - offset))
        .ok_or_else(broken)?;
    let bytes = door::unhex(text).map_err(|_| broken())?;
    if stream_end < stream.end {
        return Err(invalid(stream, reason::OFFSET_OUT_OF_RANGE));
    }
    Ok(bytes)
}

impl Participant {
    /// Reads and checks the carried stream for `agent`, the request's only
    /// ref. `streams: []` means the agent had no flags: nothing is read and
    /// the payload is empty.
    pub(super) async fn read_carried(
        &self,
        agent: &str,
        carried: &Carried,
    ) -> Result<(Option<Item>, Payload), ErrorBody> {
        let Some(stream) = carried.streams.first() else {
            return Ok((None, transfer::empty_payload(agent)));
        };
        if stream.floor > 0 {
            // The flags are one JSON document: a trimmed stream cannot be
            // decoded, so nothing is read.
            return Err(error(
                RefusalCode::FloorUnsupported,
                "marks stream must be read whole",
            ));
        }
        if stream.end > transfer::MAX_MARKS_BYTES {
            return Err(invalid(stream, reason::OFFSET_OUT_OF_RANGE));
        }
        let door = self.door()?;
        let end = stream.end;
        // Short pages must not multiply the time spent holding the checkpoint
        // lock. Budget one index call and the original full-page reads.
        let pages = end.div_ceil(transfer::READ_PAGE_BYTES) as u32;
        let deadline = deadline(door::REQUEST_LIMIT * (1 + pages));
        let indexed = carried_call(
            door.as_ref(),
            deadline,
            stream,
            "session.digest",
            json!({"sessionRef":stream.session_ref,"end":end}),
        )
        .await?;
        check_index(stream, &indexed)?;

        let mut bytes = Vec::with_capacity(end as usize);
        while (bytes.len() as u64) < end {
            let offset = bytes.len() as u64;
            let limit = (end - offset).min(transfer::READ_PAGE_BYTES);
            let reply = carried_call(
                door.as_ref(),
                deadline,
                stream,
                "session.read",
                json!({"sessionRef":stream.session_ref,"fromOffset":offset,"limit":limit}),
            )
            .await?;
            bytes.extend(carried_page(stream, offset, limit, &reply)?);
        }
        if door::hex(&Sha256::digest(&bytes)) != stream.digest {
            return Err(invalid(stream, reason::DIGEST_MISMATCH));
        }
        let payload = transfer::decode_payload(&bytes)?;
        if payload.agent_id != agent {
            return Err(invalid(stream, WRONG_AGENT));
        }
        let item = Item {
            session_ref: stream.session_ref.clone(),
            stream: STREAM.into(),
            end_offset: end,
            digest: stream.digest.clone(),
        };
        Ok((Some(item), payload))
    }

    fn waiting_reader(&self) -> Result<Option<WaitingReader>, ErrorBody> {
        let deadline = deadline(WAITING_READ_LIMIT);
        match self.waiting_source() {
            WaitingSource::Isolated => Ok(None),
            // Startup wires the route before serving moves; until then, retry.
            WaitingSource::Unwired => Err(unavailable("agent.waiting_for route not configured")),
            WaitingSource::Wired(opener) => Ok(Some(WaitingReader::new(opener, deadline))),
        }
    }

    /// A source exports flags only for agents Entorhinal confirms are not
    /// waiting for a move: until the waiting cut is imported, the flags here
    /// may be missing what the agent read elsewhere. An answer that cannot be
    /// read never lets the export go ahead. Only an isolated participant,
    /// which no move reaches, skips the check.
    pub(super) async fn refuse_waiting_source(
        &self,
        refs: &cortexkit_role_agent_data::refs::Refs,
    ) -> Result<(), ErrorBody> {
        let Some(mut reader) = self.waiting_reader()? else {
            return Ok(());
        };
        for r in refs.as_slice() {
            match reader.read(&r.r#ref).await {
                Ok(Waiting::NotWaiting) => {}
                // Retried: the answer may come once the store or route is up.
                Err(Unread::Deadline | Unread::Route | Unread::StoreUnavailable) => {
                    return Err(unavailable("agent.waiting_for could not be read"))
                }
                // A refused or unreadable answer counts as waiting.
                Ok(Waiting::Pending { .. })
                | Err(Unread::Refused | Unread::OtherAgent | Unread::Malformed) => {
                    return Err(error(
                        RefusalCode::AgentDataWaiting,
                        "this agent's flags are still waiting for a move to arrive here",
                    ))
                }
            }
        }
        Ok(())
    }

    /// A late import or its activate goes ahead only while Entorhinal records
    /// exactly this cut as waiting for the agent. Other kinds need no check.
    ///
    /// Only a well-formed answer refuses `not_waiting`: `waiting: false`, or
    /// `waiting: true` naming another cut. A read that gives no such answer
    /// (refused, malformed, about another agent, timed out, or with no route
    /// to ask) refuses `unavailable`, which the driver retries.
    pub(super) async fn require_late_cut(
        &self,
        carried: &Carried,
        cut: &str,
    ) -> Result<(), ErrorBody> {
        if carried.kind != CarriedKind::Late {
            return Ok(());
        }
        let not_waiting = || {
            error(
                RefusalCode::NotWaiting,
                "the cut is not waiting for this agent's flags",
            )
        };
        let unread = || unavailable("agent.waiting_for gave no answer for this agent");
        // An isolated participant has no route to ask.
        let Some(mut reader) = self.waiting_reader()? else {
            return Err(unread());
        };
        match reader.read(&carried.agent_id).await {
            Ok(Waiting::Pending { cut_id, .. }) if cut_id == cut => Ok(()),
            Ok(Waiting::Pending { .. }) => Err(not_waiting()),
            Ok(Waiting::NotWaiting) => Err(not_waiting()),
            Err(Unread::Deadline) => Err(unread()),
            Err(Unread::Route) => Err(unread()),
            Err(Unread::StoreUnavailable) => Err(unread()),
            Err(Unread::Refused) => Err(unread()),
            Err(Unread::OtherAgent) => Err(unread()),
            Err(Unread::Malformed) => Err(unread()),
        }
    }
}
