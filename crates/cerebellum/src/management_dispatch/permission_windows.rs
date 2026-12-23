//! `macos.permission_windows`: the questions macOS shows on this Mac now, so
//! that no other program has to recognise those windows itself.

use serde::Deserialize;
use serde_json::json;
use subc_protocol::{Frame, FrameType, Principal};
use tokio::sync::mpsc;

use super::ability_access;
use super::permission_status::Object;
use crate::permission_notice::OpenQuestion;
use crate::{AcceptedBindFacts, ModuleError, RouteSurface, TerminalArbiter};

pub(super) const METHOD: &str = "macos.permission_windows";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    method: String,
    #[allow(dead_code, reason = "only its form is checked")]
    params: Object<Params>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {}

/// The Alfonso desktop app, or another program on this computer that the daemon
/// reports as `direct` without naming its app, and neither of them on behalf of
/// an agent, a flow or a program run.
///
/// This is wider than `permission.status`, which only the desktop app may call.
/// The reader this operation was made for is a script on the same computer, for
/// which the daemon names no app. The answer holds no more than the same person sees
/// on the screen: macOS's sentence, the program's cleaned name and a time.
fn admitted(facts: &AcceptedBindFacts) -> bool {
    facts.surface == RouteSurface::Management
        && facts.scope.is_none()
        && facts.paired_device.is_none()
        && (ability_access::desktop_operator(facts)
            || (ability_access::outside_agent_run(facts)
                && facts.principal == Some(Principal::Direct)
                && facts.operator_app.is_none()))
}

fn well_formed(body: &[u8]) -> bool {
    std::str::from_utf8(body)
        .ok()
        .and_then(|body| serde_json::from_str::<Object<Request>>(body).ok())
        .is_some_and(|Object(request)| request.method == METHOD)
}

pub(super) async fn serve(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    questions: &[OpenQuestion],
) -> Result<(), ModuleError> {
    if frame.header.ty != FrameType::Request || frame.header.channel == 0 {
        return Ok(());
    }
    if TerminalArbiter::current().is_some_and(|call| call.gate.stopped()) {
        return Ok(());
    }
    let reply = if !admitted(facts) {
        ability_access::refusal("operator_authority_required")
    } else if !well_formed(&frame.body) {
        ability_access::refusal("invalid_request")
    } else {
        json!({"result": questions})
    };
    let h = &frame.header;
    crate::send_tool_response(writer, h.ver, h.channel, h.epoch, h.corr, reply).await
}

#[cfg(test)]
mod tests;
