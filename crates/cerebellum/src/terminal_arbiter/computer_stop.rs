use super::{rebuild_body, Frame, FrameType, Planes, TerminalCause, Value};
use crate::{computer::audit::ComputerCapability, computer_capability::Servable, flat_tools};

pub(super) fn computer_stop_capability(request: &Value) -> Option<Servable> {
    let name = request["name"].as_str()?;
    let translated;
    let name = if name == flat_tools::COMPUTER_USE {
        translated = flat_tools::computer_capability(request["arguments"]["action"].as_str()?)?;
        &translated
    } else {
        name
    };
    crate::computer_capability::servable(name)
}

pub(super) fn pre_dispatch_stop_body(
    request: &Frame,
    capability: Servable,
    cause: TerminalCause,
) -> Result<Value, Frame> {
    if capability.capability() == ComputerCapability::ListApps {
        // The inventory has neither a cancelled nor a draining result.
        let header = &request.header;
        let message = if matches!(cause, TerminalCause::Draining) {
            "the module stopped the application listing while draining"
        } else {
            "the application listing was cancelled"
        };
        return Err(crate::build_error_frame(
            header.ver,
            header.channel,
            header.epoch,
            header.corr,
            cause.name(),
            message,
        )
        .expect("terminal error frame fits"));
    }
    Ok(crate::computer_capability::stop_before_dispatch(
        capability,
        cause.name(),
    ))
}

/// A stop can answer without the computer plane's worker returning. Check the
/// result after held-input release and restore have added their disclosures.
pub(super) fn finish_computer_stop_reply(request: &Frame, reply: Frame, planes: &Planes) -> Frame {
    use crate::computer::platform::vocabulary::validate_capability_result;
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    use crate::computer_capability::ResultSchemaEnforcement::Withhold;

    if reply.header.ty != FrameType::Response {
        return reply;
    }
    let Ok(request_body) = serde_json::from_slice::<Value>(&request.body) else {
        return reply;
    };
    let Some(capability) = computer_stop_capability(&request_body).map(|row| row.capability())
    else {
        return reply;
    };
    let body = serde_json::from_slice::<Value>(&reply.body).expect("computer stop body is JSON");
    let result = 'validate: {
        #[cfg(all(test, target_os = "macos"))]
        if let Some(plane) = planes
            .computer_for_test
            .as_ref()
            .filter(|_| capability != ComputerCapability::OpenApp)
        {
            break 'validate plane.finish_reply_with(capability, body, Withhold);
        }
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        if let Ok(plane) = &planes.computer {
            break 'validate plane.finish_reply_with(capability, body, Withhold);
        }
        // A stop can beat the worker's refusal when no plane is available.
        validate_capability_result(capability.capability_id(), &body).map(|()| body)
    };
    match result {
        Ok(body) => rebuild_body(reply, |value| *value = body),
        Err(error) => crate::wire::build_error_frame(
            reply.header.ver, reply.header.channel, reply.header.epoch, reply.header.corr,
            "computer_result_schema_violation",
            &format!("the capability reply violated its frozen result schema ({error}); the operation may already have completed, so do not retry it based on this response"),
        ).expect("computer stop result schema error frame fits"),
    }
}
