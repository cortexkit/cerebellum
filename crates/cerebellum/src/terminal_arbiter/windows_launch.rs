use super::{rebuild_body, TerminalArbiter, TerminalCause};
use cerebellum_computer::app_state::source::WindowsResumeFailure;
use serde_json::{json, Value};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum WindowsLaunch {
    OtherCall,
    Preparing,
    ImageRefused,
    ResumeFailed,
    MayHaveResumed,
}

impl WindowsLaunch {
    pub(super) fn may_have_resumed(self) -> Option<bool> {
        match self {
            Self::OtherCall => None,
            Self::Preparing | Self::ImageRefused | Self::ResumeFailed => Some(false),
            Self::MayHaveResumed => Some(true),
        }
    }

    pub(super) fn refusal_reply(self) -> Option<Value> {
        match self {
            Self::ImageRefused => Some(image_refusal_reply()),
            Self::ResumeFailed => Some(resume_failure_reply()),
            _ => None,
        }
    }
}

pub(crate) fn image_refusal_reply() -> Value {
    json!({
        "outcome": "launch_failed",
        "detail": {"reason": "identity_indeterminate"},
        "remedy": "The application identity could not be confirmed. This launch did not run the application."
    })
}

pub(crate) fn resume_failure_reply() -> Value {
    json!({
        "outcome": "launch_failed",
        "detail": {"dispatched": false, "step": "dispatch"},
        "remedy": "The initial thread could not be resumed. This launch did not run the application."
    })
}

pub(crate) fn mark_exit_unconfirmed(body: &mut Value) {
    body["detail"]["exit_confirmed"] = json!(false);
}

impl TerminalArbiter {
    pub(crate) fn prepare_windows_launch(&self) {
        let mut state = self.state.lock().unwrap();
        if state.chosen.is_none() && state.windows_launch == WindowsLaunch::OtherCall {
            state.windows_launch = WindowsLaunch::Preparing;
        }
    }

    pub(crate) fn refuse_windows_launch_image(&self) {
        let mut state = self.state.lock().unwrap();
        if state.windows_launch != WindowsLaunch::Preparing || state.reply_finalized {
            return;
        }
        state.windows_launch = WindowsLaunch::ImageRefused;
        // A pre-resume stop can race the image check. While the route waits
        // for cleanup, retain the more specific proof that the app did not run.
        if matches!(state.cause, Some(TerminalCause::Cancelled)) {
            if let Some(reply) = &mut state.chosen {
                *reply = rebuild_body(reply.clone(), |body| *body = image_refusal_reply());
            }
        }
    }

    pub(crate) fn resume_windows_launch(
        &self,
        resume: impl FnOnce() -> Result<(), WindowsResumeFailure>,
    ) -> Option<Result<(), WindowsResumeFailure>> {
        let mut state = self.state.lock().unwrap();
        if state.chosen.is_some()
            || self.gate.stopped()
            || state.windows_launch != WindowsLaunch::Preparing
        {
            return None;
        }
        // ResumeThread does not wait for the child to run. Hold the lock only
        // across that call and publication so stop cannot precede an issued
        // resume or mistake a known failure for a possibly dispatched launch.
        let result = resume();
        state.windows_launch = match result {
            Ok(()) | Err(WindowsResumeFailure::AlreadyRunnable) => WindowsLaunch::MayHaveResumed,
            Err(WindowsResumeFailure::NotResumed) => WindowsLaunch::ResumeFailed,
        };
        Some(result)
    }

    pub(crate) fn note_unconfirmed_windows_exit(&self) {
        let mut state = self.state.lock().unwrap();
        state.windows_exit_unconfirmed = true;
        if !state.reply_finalized && state.cause.is_some() {
            if let Some(reply) = &mut state.chosen {
                *reply = rebuild_body(reply.clone(), mark_exit_unconfirmed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{control_flags, CancelHandle, Frame, FrameType, PROTOCOL_VERSION};
    use std::sync::Arc;

    fn prepared() -> (Arc<TerminalArbiter>, CancelHandle) {
        let frame = Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::Request,
            control_flags(),
            1,
            1,
            1,
            serde_json::to_vec(&json!({"name": crate::flat_tools::COMPUTER_USE,
                "arguments": {"action": "open_app"}}))
            .unwrap(),
        )
        .unwrap();
        let terminal = Arc::new(TerminalArbiter::new(frame));
        let cancel = CancelHandle::pending();
        *cancel.0.terminal.lock().unwrap() = Some(Arc::downgrade(&terminal));
        terminal.prepare_windows_launch();
        assert!(terminal.gate.begin_mutation());
        terminal.witness.mark_committed();
        (terminal, cancel)
    }

    fn reply(terminal: &TerminalArbiter) -> Value {
        serde_json::from_slice(&terminal.state.lock().unwrap().chosen.as_ref().unwrap().body)
            .unwrap()
    }

    #[test]
    fn windows_launch_cancel_before_resume_is_definite_even_after_audit_commit() {
        let (terminal, cancel) = prepared();
        cancel.cancel();
        assert_eq!(terminal.resume_windows_launch(|| panic!("stop won")), None);
        assert_eq!(
            reply(&terminal),
            json!({"outcome":"cancelled", "attempts":0})
        );
        assert!(terminal
            .witness_committed
            .load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn windows_launch_cancel_preserves_negative_image_on_either_side_of_cleanup() {
        for cancel_first in [false, true] {
            let (terminal, cancel) = prepared();
            if cancel_first {
                cancel.cancel();
                terminal.refuse_windows_launch_image();
            } else {
                terminal.refuse_windows_launch_image();
                cancel.cancel();
            }
            assert_eq!(terminal.resume_windows_launch(|| panic!("stop won")), None);
            let body = reply(&terminal);
            assert_eq!(body["outcome"], "launch_failed", "{body}");
            assert_eq!(body["detail"]["reason"], "identity_indeterminate", "{body}");
            assert!(body.get("pid").is_none());
        }
    }

    #[test]
    fn windows_launch_cancel_after_successful_resume_stays_indeterminate() {
        let (terminal, cancel) = prepared();
        assert_eq!(terminal.resume_windows_launch(|| Ok(())), Some(Ok(())));
        cancel.cancel();
        terminal.refuse_windows_launch_image();
        let body = reply(&terminal);
        assert_eq!(body["outcome"], "dispatch_outcome_unknown", "{body}");
        assert_eq!(body["detail"]["dispatched"], true, "{body}");
        assert_eq!(body["detail"]["held_state"], "none_held", "{body}");
    }

    fn stop_during_resume(native_success: bool) -> (bool, Value) {
        use std::sync::{mpsc::sync_channel, TryLockError};

        let (terminal, cancel) = prepared();
        std::thread::scope(|scope| {
            let (entered, in_resume) = sync_channel(0);
            let (release, can_return) = sync_channel(0);
            let running = terminal.clone();
            let worker = scope.spawn(move || {
                running.resume_windows_launch(|| {
                    entered.send(()).unwrap();
                    can_return.recv().unwrap();
                    native_success
                        .then_some(())
                        .ok_or(WindowsResumeFailure::NotResumed)
                })
            });
            in_resume.recv().unwrap();
            let (attempting_stop, stop_started) = sync_channel(0);
            let stopping = terminal.clone();
            let stopper = scope.spawn(move || {
                let locked = matches!(stopping.state.try_lock(), Err(TryLockError::WouldBlock));
                attempting_stop.send(locked).unwrap();
                cancel.cancel();
            });
            let locked_during_resume = stop_started.recv().unwrap();
            release.send(()).unwrap();
            assert_eq!(
                worker.join().unwrap(),
                Some(
                    native_success
                        .then_some(())
                        .ok_or(WindowsResumeFailure::NotResumed)
                )
            );
            stopper.join().unwrap();
            if !native_success {
                terminal.note_unconfirmed_windows_exit();
            }
            (locked_during_resume, reply(&terminal))
        })
    }

    #[test]
    fn windows_launch_stop_during_native_resume_is_serialized() {
        let (locked, body) = stop_during_resume(true);
        assert!(
            locked,
            "stop could choose a reply before native resume returned"
        );
        assert_eq!(body["outcome"], "dispatch_outcome_unknown", "{body}");
        assert_eq!(body["detail"]["dispatched"], true, "{body}");
    }

    #[test]
    fn windows_launch_stop_during_failed_resume_is_definite() {
        let (_, body) = stop_during_resume(false);
        assert_eq!(body["outcome"], "launch_failed", "{body}");
        assert_eq!(body["detail"]["dispatched"], false, "{body}");
        assert_eq!(body["detail"]["exit_confirmed"], false, "{body}");
    }
}
