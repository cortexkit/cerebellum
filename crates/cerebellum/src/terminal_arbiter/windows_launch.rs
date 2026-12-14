use super::{rebuild_body, TerminalArbiter, TerminalCause, TerminalState};
use crate::cingulate_client::wire::Execution;
use cerebellum_computer::app_state::source::WindowsResumeFailure;
use serde_json::{json, Value};
use tokio::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum WindowsLaunch {
    OtherCall,
    Preparing,
    ImageRefused,
    ResumeFailed,
    Resumed,
    ResumeIndeterminate,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CreationCleanup {
    NotStarted,
    Pending,
    Released(Instant),
    Queued(Instant),
}

impl WindowsLaunch {
    pub(super) fn may_have_resumed(self) -> Option<bool> {
        match self {
            Self::OtherCall => None,
            Self::Preparing | Self::ImageRefused | Self::ResumeFailed => Some(false),
            Self::Resumed | Self::ResumeIndeterminate => Some(true),
        }
    }

    pub(super) fn execution(self) -> Option<Execution> {
        match self {
            Self::OtherCall => None,
            Self::Preparing | Self::ImageRefused | Self::ResumeFailed => {
                Some(Execution::ApprovedNotExecuted)
            }
            Self::Resumed => Some(Execution::Executed),
            Self::ResumeIndeterminate => Some(Execution::OutcomeUnknown),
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
        "detail": {"reason": "identity_indeterminate", "dispatched": false},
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

pub(super) fn finalize_stop(state: &mut TerminalState, deadline: Option<Instant>, inner: bool) {
    let (Some(cause), Some(reply)) = (state.cause, &mut state.chosen) else {
        return;
    };
    let acknowledged = match state.creation_cleanup {
        CreationCleanup::NotStarted => return,
        CreationCleanup::Pending => false,
        CreationCleanup::Released(at) | CreationCleanup::Queued(at) => {
            deadline.is_none_or(|end| at <= end)
        }
    };
    if acknowledged {
        if !inner && matches!(state.creation_cleanup, CreationCleanup::Queued(_)) {
            *reply = rebuild_body(reply.clone(), mark_exit_unconfirmed);
        }
    } else if !state.possibly_dispatched {
        // The stop prevented resume, but cleanup was not acknowledged within
        // the reply window. A definite refusal would invite an unsafe retry.
        *reply = rebuild_body(reply.clone(), |body| {
            *body = json!({
                "outcome": "dispatch_outcome_unknown",
                "detail": {"dispatched": false, "exit_confirmed": false, "reason": cause.name(), "step": "dispatch"},
                "remedy": "The application was not resumed, but cleanup could not be confirmed; read the state before retrying."
            });
        });
    }
}

/// A blocking launch worker can return after its host block ends. Its cleanup
/// acknowledgment must not update a later block's handshake.
#[derive(Clone, Copy)]
pub(crate) struct LaunchPermit(u64);

impl TerminalArbiter {
    pub(crate) fn prepare_windows_launch(&self) -> LaunchPermit {
        let mut state = self.state.lock().unwrap();
        if state.chosen.is_none() && state.windows_launch == WindowsLaunch::OtherCall {
            state.windows_launch = WindowsLaunch::Preparing;
        }
        LaunchPermit(state.launch_generation)
    }

    pub(crate) fn begin_windows_creation(&self, permit: LaunchPermit) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.launch_generation != permit.0
            || state.chosen.is_some()
            || self.gate.stopped()
            || state.windows_launch != WindowsLaunch::Preparing
            || state.creation_cleanup != CreationCleanup::NotStarted
        {
            return false;
        }
        state.creation_cleanup = CreationCleanup::Pending;
        true
    }

    pub(crate) fn refuse_windows_launch_image(&self, permit: LaunchPermit) {
        let mut state = self.state.lock().unwrap();
        if state.launch_generation != permit.0
            || state.windows_launch != WindowsLaunch::Preparing
            || state.reply_finalized
        {
            return;
        }
        state.windows_launch = WindowsLaunch::ImageRefused;
        // A pre-resume stop can race the image check. While the route waits
        // for cleanup, retain the more specific proof that the app did not run.
        if !self.packaged_invocation() && matches!(state.cause, Some(TerminalCause::Cancelled)) {
            if let Some(reply) = &mut state.chosen {
                *reply = rebuild_body(reply.clone(), |body| *body = image_refusal_reply());
            }
        }
    }

    pub(crate) fn resume_windows_launch(
        &self,
        permit: LaunchPermit,
        resume: impl FnOnce() -> Result<(), WindowsResumeFailure>,
    ) -> Option<Result<(), WindowsResumeFailure>> {
        let mut state = self.state.lock().unwrap();
        if state.launch_generation != permit.0
            || state.chosen.is_some()
            || self.gate.stopped()
            || state.windows_launch != WindowsLaunch::Preparing
            || state.creation_cleanup != CreationCleanup::Pending
        {
            return None;
        }
        // ResumeThread does not wait for the child to run. Hold the lock only
        // across that call and publication so stop cannot precede an issued
        // resume or mistake a known failure for a possibly dispatched launch.
        let result = resume();
        state.windows_launch = match result {
            Ok(()) => WindowsLaunch::Resumed,
            Err(WindowsResumeFailure::AlreadyRunnable) => WindowsLaunch::ResumeIndeterminate,
            Err(WindowsResumeFailure::NotResumed) => WindowsLaunch::ResumeFailed,
        };
        Some(result)
    }

    pub(crate) fn note_unconfirmed_windows_exit(&self, permit: LaunchPermit) {
        self.acknowledge_windows_creation(permit, CreationCleanup::Queued(Instant::now()));
    }

    pub(crate) fn release_windows_creation(&self, permit: LaunchPermit) {
        self.acknowledge_windows_creation(permit, CreationCleanup::Released(Instant::now()));
    }

    fn acknowledge_windows_creation(&self, permit: LaunchPermit, cleanup: CreationCleanup) {
        let mut state = self.state.lock().unwrap();
        if state.launch_generation == permit.0 {
            state.creation_cleanup = cleanup;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{control_flags, CancelHandle, Frame, FrameType, PROTOCOL_VERSION};
    use std::sync::Arc;

    fn open_app_terminal() -> Arc<TerminalArbiter> {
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
        Arc::new(TerminalArbiter::new(frame))
    }

    fn prepared() -> (Arc<TerminalArbiter>, CancelHandle, LaunchPermit) {
        let terminal = open_app_terminal();
        let cancel = CancelHandle::pending();
        *cancel.0.terminal.lock().unwrap() = Some(Arc::downgrade(&terminal));
        let permit = terminal.prepare_windows_launch();
        assert!(terminal.gate.begin_mutation());
        terminal.witness.mark_committed();
        assert!(terminal.begin_windows_creation(permit));
        (terminal, cancel, permit)
    }

    fn reply(terminal: &TerminalArbiter) -> Value {
        serde_json::from_slice(&terminal.state.lock().unwrap().chosen.as_ref().unwrap().body)
            .unwrap()
    }

    #[cfg(ability_package_host_reviewed)]
    #[test]
    fn windows_launch_rejects_a_retired_permit_in_the_next_ability_block() {
        let terminal = open_app_terminal();
        terminal.register_packaged_invocation();
        assert!(terminal.begin_ability_block(terminal.witness.linked()));
        let retired = terminal.prepare_windows_launch();
        assert!(terminal.begin_windows_creation(retired));
        terminal.release_windows_creation(retired);
        assert_eq!(
            terminal.finish_ability_block(None, false, false),
            (false, true)
        );

        assert!(terminal.begin_ability_block(terminal.witness.linked()));
        let current = terminal.prepare_windows_launch();
        assert!(!terminal.begin_windows_creation(retired));
        assert!(terminal.begin_windows_creation(current));
        terminal.refuse_windows_launch_image(retired);
        terminal.release_windows_creation(retired);
        assert!(terminal.state.lock().unwrap().creation_cleanup == CreationCleanup::Pending);
        terminal.note_unconfirmed_windows_exit(retired);
        assert!(terminal.state.lock().unwrap().creation_cleanup == CreationCleanup::Pending);
        assert_eq!(
            terminal.resume_windows_launch(retired, || panic!("a retired permit reached resume")),
            None
        );
        assert_eq!(
            terminal.resume_windows_launch(current, || Ok(())),
            Some(Ok(()))
        );
        terminal.release_windows_creation(current);
        assert_eq!(
            terminal.finish_ability_block(None, false, false),
            (true, true)
        );
    }

    #[test]
    fn windows_launch_cancel_before_resume_is_definite_even_after_audit_commit() {
        let (terminal, cancel, permit) = prepared();
        cancel.cancel();
        assert_eq!(
            terminal.resume_windows_launch(permit, || panic!("stop won")),
            None
        );
        assert_eq!(
            reply(&terminal),
            json!({"outcome":"cancelled", "detail":{"dispatched":false}})
        );
        assert!(terminal
            .witness_committed
            .load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn windows_launch_cancel_preserves_negative_image_on_either_side_of_cleanup() {
        for cancel_first in [false, true] {
            let (terminal, cancel, permit) = prepared();
            if cancel_first {
                cancel.cancel();
                terminal.refuse_windows_launch_image(permit);
            } else {
                terminal.refuse_windows_launch_image(permit);
                cancel.cancel();
            }
            assert_eq!(
                terminal.resume_windows_launch(permit, || panic!("stop won")),
                None
            );
            let body = reply(&terminal);
            assert_eq!(body["outcome"], "launch_failed", "{body}");
            assert_eq!(body["detail"]["reason"], "identity_indeterminate", "{body}");
            assert!(body.get("pid").is_none());
        }
    }

    #[test]
    fn windows_launch_cancel_after_successful_resume_stays_indeterminate() {
        let (terminal, cancel, permit) = prepared();
        assert_eq!(
            terminal.resume_windows_launch(permit, || Ok(())),
            Some(Ok(()))
        );
        cancel.cancel();
        terminal.refuse_windows_launch_image(permit);
        let body = reply(&terminal);
        assert_eq!(body["outcome"], "dispatch_outcome_unknown", "{body}");
        assert_eq!(body["detail"]["dispatched"], true, "{body}");
        assert_eq!(body["detail"]["held_state"], "none_held", "{body}");
    }

    fn stop_during_resume(native_success: bool) -> (bool, Value) {
        use std::sync::mpsc::{channel, sync_channel, TryRecvError};

        let (terminal, cancel, permit) = prepared();
        std::thread::scope(|scope| {
            let (entered, in_resume) = sync_channel(0);
            let (release, can_return) = sync_channel(0);
            let running = terminal.clone();
            let worker = scope.spawn(move || {
                running.resume_windows_launch(permit, || {
                    entered.send(()).unwrap();
                    can_return.recv().unwrap();
                    native_success
                        .then_some(())
                        .ok_or(WindowsResumeFailure::NotResumed)
                })
            });
            in_resume.recv().unwrap();
            let (probe, stop_started) = channel();
            *terminal.stop_lock_probe.lock().unwrap() = Some(probe);
            let (returned, cancel_returned) = channel();
            let stopper = scope.spawn(move || {
                cancel.cancel();
                returned.send(()).unwrap();
            });
            let locked_during_resume = stop_started.recv().unwrap();
            let returned_during_resume = cancel_returned.try_recv();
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
            assert_eq!(returned_during_resume, Err(TryRecvError::Empty));
            cancel_returned.try_recv().unwrap();
            if !native_success {
                terminal.note_unconfirmed_windows_exit(permit);
                finalize_stop(&mut terminal.state.lock().unwrap(), None, false);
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
        let (locked, body) = stop_during_resume(false);
        assert!(locked, "stop did not contend on the held resume lock");
        assert_eq!(body["outcome"], "launch_failed", "{body}");
        assert_eq!(body["detail"]["dispatched"], false, "{body}");
        assert_eq!(body["detail"]["exit_confirmed"], false, "{body}");
    }
}
