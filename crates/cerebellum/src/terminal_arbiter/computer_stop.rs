//! Desktop stop evidence and validation of the resulting reply.

use super::{
    rebuild_body, unknown_dispatch_reply, HeldState, TerminalArbiter, TerminalCause, TerminalState,
};
use crate::{
    computer::capability::ComputerCapability, computer_capability::Servable, flat_tools, Planes,
};
use serde_json::Value;
use subc_protocol::{Frame, FrameType};

impl TerminalState {
    pub(crate) fn stop_open_app_launch(&mut self) -> Option<bool> {
        let launch = self.open_app_launch.as_ref()?;
        let dispatched = launch.stop();
        #[cfg(any(windows, test))]
        if self.daemon_creation {
            use crate::computer_capability::app_launch::{CreationCleanup, WindowsLaunch};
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

    pub(crate) fn stop_refusal_fixed(&self) -> bool {
        #[cfg(any(windows, test))]
        if self.daemon_creation {
            return true;
        }
        self.reply_finalized || self.possibly_dispatched
    }

    pub(crate) fn unknown_stop_dispatch_reply(&self, cause: TerminalCause) -> Value {
        let reply = unknown_dispatch_reply(Some(cause), self.step, self.release.is_some());
        #[cfg(any(windows, test))]
        if self.daemon_creation {
            return uncertain_open_app_reply(reply);
        }
        reply
    }
}

impl TerminalArbiter {
    /// Record that this call's background typing or key worker stopped at a
    /// cancellation, after `posts_returned` of its post calls had returned.
    ///
    /// Call it before settling the call's held-input release: a stopped call
    /// waits for that release anyway, so its reply can then say how far the
    /// input got without waiting for the worker to return. A report made
    /// after that wait has ended changes nothing.
    pub(crate) fn report_stopped_typing(&self, posts_returned: u64) {
        self.state.lock().unwrap().stopped_typing = Some(posts_returned);
    }

    /// The remedy of a stopped typing or key call whose worker reported how
    /// far it got, with `held` as its settled release left the keys. `None`
    /// keeps the ordinary remedy: without a report nobody knows the count, and
    /// a call of another kind can hold several actions, so one count could
    /// not describe it.
    pub(crate) fn stopped_typing_remedy(&self, held: HeldState) -> Option<String> {
        let posts = self.state.lock().unwrap().stopped_typing?;
        let request = serde_json::from_slice::<Value>(&self.request.body).ok()?;
        let (input, again) = match computer_stop_capability(&request)?.capability() {
            ComputerCapability::Type => ("typing", "type"),
            ComputerCapability::Keys => ("key input", "send keys"),
            _ => return None,
        };
        let held = match held {
            HeldState::NoneHeld => "No key is still held.",
            HeldState::Released => "Every key it was holding was released.",
            HeldState::Unknown => {
                "A key may still be held down, because its release could not be confirmed."
            }
        };
        // Post calls that returned, which is neither a number of characters
        // nor proof that the application took any of them.
        let (sent, received) = match posts {
            0 => (
                format!("The {input} was stopped before any key event was sent."),
                "",
            ),
            1 => (
                format!(
                    "The {input} was stopped after 1 key event was sent, counting presses and \
                     releases, not characters."
                ),
                " The app may have received it.",
            ),
            _ => (
                format!(
                    "The {input} was stopped after {posts} key events were sent, counting \
                     presses and releases, not characters."
                ),
                " The app may have received some of them.",
            ),
        };
        Some(format!(
            "{sent} {held}{received} Read the app before you {again} again."
        ))
    }
}

#[cfg(any(windows, test))]
pub(crate) fn uncertain_open_app_reply(mut reply: Value) -> Value {
    reply["remedy"] = Value::String(
        "The initial thread may have run; read the current application state.".into(),
    );
    reply
}

pub(crate) fn computer_stop_capability(request: &Value) -> Option<Servable> {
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

/// A stop can answer without the computer plane's worker returning. Check the
/// result after held-input release and restore have added their disclosures.
pub(crate) fn finish_computer_stop_reply(request: &Frame, reply: Frame, planes: &Planes) -> Frame {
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
