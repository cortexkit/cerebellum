use super::{ability_access, permission_status::Object};
use crate::journal::call_records::CallRecords;
use crate::{AcceptedBindFacts, ModuleError, TerminalArbiter};
use serde::Deserialize;
use subc_protocol::{Frame, FrameType};
use tokio::sync::mpsc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    method: String,
    #[serde(rename = "params")]
    _params: Object<Params>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {}

pub(super) async fn serve(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    calls: &CallRecords,
) -> Result<(), ModuleError> {
    if frame.header.ty != FrameType::Request
        || frame.header.channel == 0
        || TerminalArbiter::current().is_some_and(|call| call.gate.stopped())
    {
        return Ok(());
    }
    // `ck` binds with the session "restore". A session label is the caller's
    // own choice, so it neither admits nor refuses anybody here.
    let reply = if !ability_access::local_operator(facts) {
        ability_access::refusal("operator_authority_required")
    } else if !serde_json::from_slice::<Object<Request>>(&frame.body)
        .is_ok_and(|Object(request)| request.method == crate::management::RESTORE_HERE)
    {
        ability_access::refusal("invalid_request")
    } else {
        crate::restored::here(calls)
    };
    let h = &frame.header;
    crate::send_tool_response(writer, h.ver, h.channel, h.epoch, h.corr, reply).await
}

#[cfg(test)]
mod tests;
