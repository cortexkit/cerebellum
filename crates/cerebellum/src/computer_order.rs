//! Reads a frame's declared order before handing it to the desktop queue.

use cerebellum_computer::capability::ComputerCapability;
use cerebellum_core::call_queue::ConversationPosition;
use cerebellum_core::journal::message_position_from_request_member;
use serde_json::Value;

#[cfg(all(any(test, module_fixtures), target_os = "macos"))]
use crate::computer_capability::ScriptedComputerPlane;
use crate::computer_capability::{servable, valid_request, RunningComputerPlane, Servable};

pub(crate) struct ArrivalInputs<'a> {
    pub(crate) routes: &'a crate::RouteBindings,
    pub(crate) computer: Option<&'a RunningComputerPlane>,
    #[cfg(not(target_os = "linux"))]
    pub(crate) computer_admitted: &'a std::collections::BTreeSet<String>,
    #[cfg(all(any(test, module_fixtures), target_os = "macos"))]
    pub(crate) computer_for_test: Option<&'a ScriptedComputerPlane>,
}

fn arrival_candidate(
    frame: &subc_protocol::Frame,
    planes: &ArrivalInputs<'_>,
) -> Option<(
    Servable,
    String,
    Option<subc_protocol::tool_call::MessagePosition>,
)> {
    let body: Value = serde_json::from_slice(&frame.body).ok()?;
    let name = body.get("name")?.as_str()?;
    let arguments = body.get("arguments")?;
    let translated;
    let (capability, arguments) = if name == crate::flat_tools::COMPUTER_USE {
        translated = crate::flat_tools::translate_computer(arguments).ok()?;
        match &translated {
            crate::flat_tools::FlatDispatch::Computer {
                capability,
                arguments,
            } => (servable(capability)?, arguments),
            _ => return None,
        }
    } else {
        (servable(name)?, arguments)
    };
    let position = message_position_from_request_member(body.get("origin"));
    if (matches!(capability.capability(), ComputerCapability::ListApps) && position.is_none())
        || valid_request(capability, arguments).is_err()
    {
        return None;
    }
    #[cfg(not(target_os = "linux"))]
    if !planes
        .computer_admitted
        .contains(capability.capability().capability_id())
    {
        return None;
    }
    let facts = planes
        .routes
        .get(frame.header.channel, frame.header.epoch)?;
    #[cfg(not(target_os = "linux"))]
    let declared = crate::dispatchable_tool(name)?;
    #[cfg(target_os = "linux")]
    let declared = name;
    if !facts.admits_session_calls()
        || crate::session_flow_refusal(&facts).is_some()
        || !facts.allows_capability(declared)
        || (facts.flow_id.is_some()
            && (!facts.acts_as_agent
                || matches!(
                    capability.capability(),
                    ComputerCapability::TakeoverMove
                        | ComputerCapability::TakeoverClick
                        | ComputerCapability::TakeoverDrag
                        | ComputerCapability::TakeoverScroll
                )))
    {
        return None;
    }
    Some((capability, facts.identity.conversation_key, position))
}

/// Register an arrival without resolving a target or waiting for a predecessor.
/// This runs on the frame loop, so it must never wait for the platform.
/// Refused calls still use the normal reply handler.
pub(crate) fn arrive(
    frame: &subc_protocol::Frame,
    planes: &ArrivalInputs<'_>,
) -> Option<ConversationPosition> {
    let (capability, conversation, position) = arrival_candidate(frame, planes)?;
    let computer = planes.computer?;
    #[cfg(all(any(test, module_fixtures), target_os = "macos"))]
    if let Some(script) = planes.computer_for_test {
        return Some(cerebellum_desktop::for_tests::reserve_arrival_on_script(
            script,
            conversation,
            position,
        ));
    }
    computer.reserve_arrival(capability, conversation, position)
}
