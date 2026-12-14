use super::{rebuild_body, TerminalArbiter, TerminalCause};
use serde_json::{json, Value};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum WindowsLaunch {
    OtherCall,
    Preparing,
    ImageRefused,
    MayHaveResumed,
}

impl WindowsLaunch {
    pub(super) fn may_have_resumed(self) -> Option<bool> {
        match self {
            Self::OtherCall => None,
            Self::Preparing | Self::ImageRefused => Some(false),
            Self::MayHaveResumed => Some(true),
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

    pub(crate) fn begin_windows_resume(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.chosen.is_some()
            || self.gate.stopped()
            || state.windows_launch != WindowsLaunch::Preparing
        {
            return false;
        }
        state.windows_launch = WindowsLaunch::MayHaveResumed;
        true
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
        assert!(!terminal.begin_windows_resume());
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
            assert!(!terminal.begin_windows_resume());
            let body = reply(&terminal);
            assert_eq!(body["outcome"], "launch_failed", "{body}");
            assert_eq!(body["detail"]["reason"], "identity_indeterminate", "{body}");
            assert!(body.get("pid").is_none());
        }
    }

    #[test]
    fn windows_launch_cancel_after_resume_admission_stays_indeterminate() {
        let (terminal, cancel) = prepared();
        assert!(terminal.begin_windows_resume());
        cancel.cancel();
        terminal.refuse_windows_launch_image();
        let body = reply(&terminal);
        assert_eq!(body["outcome"], "dispatch_outcome_unknown", "{body}");
        assert_eq!(body["detail"]["dispatched"], true, "{body}");
        assert_eq!(body["detail"]["held_state"], "none_held", "{body}");
    }
}
