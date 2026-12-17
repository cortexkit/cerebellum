//! Carried streams (agent-data contract §7.11): flags this participant wrote
//! on an earlier computer, handed back by their exact stream names when this
//! computer's flags for the agent did not travel through a normal export.
//!
//! The driver names at most one stream per agent here, because prepare writes
//! one stream per marked agent and none for an unmarked one. The stream is
//! read with a plain `session.read` from offset 0, without a `cutId`, and
//! checked against the descriptor's end and digest before any flag is applied.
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
    crate::call_context::CALL_DEADLINE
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

/// Door refusals that say the descriptor does not match the stream. Anything
/// else is handled like an ordinary cut read, so temporary failures still
/// retry.
fn door_refusal(op: Op, stream: &CarriedStream, refusal: ErrorBody) -> ErrorBody {
    match refusal.code.as_str() {
        code @ (reason::DIGEST_UNINDEXED | reason::BELOW_FLOOR | reason::OFFSET_OUT_OF_RANGE) => {
            invalid(stream, code)
        }
        _ => transfer::read_refusal(op, refusal),
    }
}

/// A short page can make progress. Only the stream's reported end, not the
/// page size, can prove that the transferred range is no longer available.
fn carried_page(
    stream: &CarriedStream,
    offset: u64,
    limit: u64,
    reply: &Value,
) -> Result<Vec<u8>, ErrorBody> {
    let broken = || unavailable("inconsistent session.read page");
    if reply["streamEnd"].as_u64().ok_or_else(broken)? < stream.end {
        return Err(invalid(stream, reason::OFFSET_OUT_OF_RANGE));
    }
    let next = reply["endOffset"].as_u64().ok_or_else(broken)?;
    if reply["fromOffset"].as_u64() != Some(offset) || next <= offset || next > offset + limit {
        return Err(broken());
    }
    // Bound the allocation before decoding the two hex digits per byte.
    let text = reply["bytes"]
        .as_str()
        .filter(|text| text.len() as u64 == 2 * (next - offset))
        .ok_or_else(broken)?;
    door::unhex(text).map_err(|_| invalid(stream, reason::DIGEST_MISMATCH))
}

impl Participant {
    /// Reads and checks the carried stream for `agent`, the request's only
    /// ref. `streams: []` means the agent had no flags: nothing is read and
    /// the payload is empty.
    pub(super) async fn read_carried(
        &self,
        op: Op,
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
        if !(1..=transfer::MAX_MARKS_BYTES).contains(&stream.end) {
            return Err(invalid(stream, reason::OFFSET_OUT_OF_RANGE));
        }
        let door = self.door().map_err(|_| transfer::cut_not_ready())?;
        let end = stream.end;
        // Short pages must not multiply the time spent holding the checkpoint
        // lock. Keep the budget of the original full-page reads.
        let pages = end.div_ceil(transfer::READ_PAGE_BYTES) as u32;
        let deadline = deadline(door::REQUEST_LIMIT * pages);
        let mut bytes = Vec::with_capacity(end as usize);
        while (bytes.len() as u64) < end {
            if Instant::now() >= deadline {
                return Err(transfer::cut_not_ready());
            }
            let offset = bytes.len() as u64;
            let limit = (end - offset).min(transfer::READ_PAGE_BYTES);
            let read = door.call(
                "session.read",
                json!({"sessionRef":stream.session_ref,"fromOffset":offset,"limit":limit}),
            );
            let reply = tokio::time::timeout_at(deadline, read)
                .await
                .map_err(|_| transfer::cut_not_ready())?
                .map_err(|e| door_refusal(op, stream, e))?;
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
