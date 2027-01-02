//! Frame construction and egress for tool replies and route refusals.

use super::{bind_facts::AcceptedBindFacts, error::ModuleError};
use crate::{codemode, flat_tools, tool_result, wire::build_error_frame};
use serde_json::{json, Value};
use subc_protocol::{Flags, Frame, FrameType, Priority};
use tokio::sync::mpsc;

pub async fn send_tool_response(
    writer: &mpsc::Sender<Frame>,
    ver: u8,
    channel: u16,
    epoch: u32,
    corr: u64,
    body: Value,
) -> Result<(), ModuleError> {
    let response = tool_response_frame(ver, channel, epoch, corr, body)?;
    send(writer, response).await
}

pub(crate) fn tool_response_frame(
    ver: u8,
    channel: u16,
    epoch: u32,
    corr: u64,
    body: Value,
) -> Result<Frame, ModuleError> {
    let held = codemode::held(&body);
    let mut body = if held.is_some() {
        let mut body = body;
        codemode::word_held_consent(&mut body);
        body
    } else {
        codemode::unsupported(body)
    };
    let tool_result_v1 = cerebellum_core::reply_notes::RESULT_BIND
        .try_with(|binding| {
            binding.as_ref().is_some_and(|(tool, bind)| {
                flat_tools::answers_in_declared_format(tool)
                    && cortexkit_role_tool_provider::consumer_reads_tool_result_v1(
                        bind.consumer_capabilities(),
                    )
            })
        })
        .unwrap_or(false);
    let notes = tool_result_v1.then(tool_result::ProjectionNotes::current);
    let body = if let Some(notes) = &notes {
        tool_result::encode_with_notes(body, held, notes)?
    } else {
        if codemode::active() {
            // The image handle names the same bytes, so programmes this reply
            // can return a handle without the image being a round trip.
            if let Some(image) = body.get_mut("image").and_then(Value::as_object_mut) {
                image.remove("data_b64");
            }
        }
        serde_json::to_vec(&body).map_err(ModuleError::Json)?
    };
    let response = Frame::build_with_version(
        ver,
        FrameType::Response,
        Flags::new(false, Priority::Interactive, false),
        channel,
        epoch,
        corr,
        body,
    )
    .map_err(|e| ModuleError::Message(e.to_string()))?;
    if let Some(notes) = notes {
        if let Some(terminal) = crate::TerminalArbiter::current().filter(|terminal| {
            crate::egress::terminal_frame(&response, crate::egress::request_id(&terminal.request))
        }) {
            terminal.state.lock().unwrap().reply_projection_notes = Some(notes);
        }
    }
    Ok(response)
}

pub async fn send_route_error(
    writer: &mpsc::Sender<Frame>,
    ver: u8,
    channel: u16,
    epoch: u32,
    corr: u64,
    code: &str,
    message: &str,
) -> Result<(), ModuleError> {
    let frame = build_error_frame(ver, channel, epoch, corr, code, message)
        .map_err(|e| ModuleError::Message(e.to_string()))?;
    send(writer, frame).await
}

pub(crate) async fn send(writer: &mpsc::Sender<Frame>, frame: Frame) -> Result<(), ModuleError> {
    writer
        .send(frame)
        .await
        .map_err(|_| ModuleError::Message("egress channel closed".into()))
}

/// A scope stamp carrying `flow_id` marks a flow (see `AcceptedBindFacts::flow_id`).
/// The carrier must have been admitted at bind, and no call, tool or
/// management, may start on a stamp with a pending, ended or inconsistent
/// parent link.
pub(crate) fn session_flow_refusal(facts: &AcceptedBindFacts) -> Option<Value> {
    let stamp = facts.scope.as_ref()?;
    if stamp.attributes.flow_id.is_some() && facts.flow_id.is_none() {
        return Some(json!({
            "outcome": "consent_unavailable",
            "detail": {"reason": "flow_carrier_not_admitted"},
            "remedy": "This runs without a person, and it isn't registered as one of their own automations, so it has no permission. Stop here and report this.",
        }));
    }
    flow_parent_refusal(facts)
}

/// The refusal for a route whose flow stamp has a pending, ended or
/// inconsistent parent link, whoever holds the route. Bind refuses such a
/// stamp on every surface; this is the same check again at dispatch.
pub(crate) fn flow_parent_refusal(facts: &AcceptedBindFacts) -> Option<Value> {
    let stamp = facts.scope.as_ref()?;
    if !cerebellum_core::identity::flow_parent_not_admitted(stamp) {
        return None;
    }
    let refusal = crate::codemode::ParentRefusal::NotLinked;
    Some(json!({
        "outcome": "consent_unavailable",
        "detail": {"reason": refusal.code()},
        "remedy": refusal.message(),
    }))
}
