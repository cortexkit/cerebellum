use super::{
    rebuild_body, unknown_dispatch_reply, Frame, FrameType, Planes, TerminalCause, TerminalState,
    Value,
};
use crate::{computer::audit::ComputerCapability, computer_capability::Servable, flat_tools};

impl TerminalState {
    pub(super) fn stop_open_app_launch(&mut self) -> Option<bool> {
        let launch = self.open_app_launch.as_ref()?;
        let dispatched = launch.stop();
        #[cfg(any(windows, test))]
        if self.daemon_creation {
            use super::windows_launch::{CreationCleanup, WindowsLaunch};
            if matches!(
                self.creation_cleanup,
                CreationCleanup::NotStarted | CreationCleanup::Pending
            ) && !launch.creation_committed()
            {
                // Once stopped, the create cannot commit. Record the proof
                // without waiting for the worker's reservation to drop.
                self.creation_cleanup = CreationCleanup::Released(tokio::time::Instant::now());
            }
            if self.windows_launch == WindowsLaunch::ResumeFailed {
                return Some(false);
            }
        }
        Some(dispatched)
    }

    pub(super) fn stop_refusal_fixed(&self) -> bool {
        #[cfg(any(windows, test))]
        if self.daemon_creation {
            return true;
        }
        self.reply_finalized || self.possibly_dispatched
    }

    pub(super) fn unknown_stop_dispatch_reply(&self, cause: TerminalCause) -> Value {
        let reply = unknown_dispatch_reply(Some(cause), self.step, self.release.is_some());
        #[cfg(any(windows, test))]
        if self.daemon_creation {
            return uncertain_open_app_reply(reply);
        }
        reply
    }
}

#[cfg(any(windows, test))]
pub(super) fn uncertain_open_app_reply(mut reply: Value) -> Value {
    reply["remedy"] = Value::String(
        "The initial thread may have run; read the current application state.".into(),
    );
    reply
}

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
    if capability.capability() == ComputerCapability::ListApps
        && matches!(cause, TerminalCause::Cancelled)
    {
        // The inventory schema admits module_draining but not cancelled.
        let header = &request.header;
        return Err(crate::build_error_frame(
            header.ver,
            header.channel,
            header.epoch,
            header.corr,
            cause.name(),
            "the application listing was cancelled",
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
