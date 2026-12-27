//! Windows application launch, resume admission, and cleanup evidence.

use crate::cingulate_client::wire::Execution;
use crate::terminal_arbiter::{rebuild_body, TerminalArbiter, TerminalCause, TerminalState};
use cerebellum_computer::app_state::{source::WindowsResumeFailure, LaunchLatch};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::time::Instant;

pub(crate) mod creation;
pub(crate) mod in_job;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowsLaunch {
    OtherCall,
    Preparing,
    ImageRefused,
    ResumeFailed,
    Resumed,
    ResumeIndeterminate,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CreationCleanup {
    NotStarted,
    Pending,
    Released(Instant),
    Queued(Instant),
}

impl WindowsLaunch {
    pub(crate) fn may_have_resumed(self) -> Option<bool> {
        match self {
            Self::OtherCall => None,
            Self::Preparing | Self::ImageRefused | Self::ResumeFailed => Some(false),
            Self::Resumed | Self::ResumeIndeterminate => Some(true),
        }
    }

    pub(crate) fn execution(self) -> Option<Execution> {
        match self {
            Self::OtherCall => None,
            Self::Preparing | Self::ImageRefused | Self::ResumeFailed => {
                Some(Execution::ApprovedNotExecuted)
            }
            Self::Resumed => Some(Execution::Executed),
            Self::ResumeIndeterminate => Some(Execution::OutcomeUnknown),
        }
    }

    pub(crate) fn refusal_reply(self) -> Option<Value> {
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
        "remedy": "It couldn't be confirmed that this is the approved app, so it wasn't started. Ask the person to open it."
    })
}

pub(crate) fn resume_failure_reply() -> Value {
    json!({
        "outcome": "launch_failed",
        "detail": {"dispatched": false, "step": "dispatch"},
        "remedy": "Windows didn't let the app start, so it isn't running. Ask the person to open it."
    })
}

pub(crate) fn mark_exit_unconfirmed(body: &mut Value) {
    body["detail"]["exit_confirmed"] = json!(false);
}

pub(crate) fn apply_open_app_resume_evidence(
    body: &mut Value,
    dispatched: bool,
    exit_unconfirmed: bool,
) {
    body["detail"]["dispatched"] = json!(dispatched);
    if exit_unconfirmed {
        mark_exit_unconfirmed(body);
    }
}

pub(crate) fn finalize_stop(state: &mut TerminalState, deadline: Option<Instant>, inner: bool) {
    let daemon_no_request = state.daemon_creation
        && state
            .open_app_launch
            .as_ref()
            .is_some_and(|launch| !launch.creation_committed());
    let (Some(cause), Some(reply)) = (state.cause, &mut state.chosen) else {
        return;
    };
    let acknowledged = match state.creation_cleanup {
        CreationCleanup::NotStarted => return,
        CreationCleanup::Pending => false,
        CreationCleanup::Released(_) if daemon_no_request => true,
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
                "remedy": "The application was not resumed, but cleanup could not be confirmed. Call list_apps before you try again."
            });
        });
    }
}

/// A blocking launch worker can return after its host block ends. Its cleanup
/// acknowledgment must not update a later block's handshake.
#[derive(Clone, Copy)]
pub(crate) struct LaunchPermit(u64);

/// Resume once `admit` passes, at the call's own terminal boundary or, for a
/// call without a terminal, on its `latch` alone. The grant locks are held
/// only until the latch starts; the permission to resume goes to the effect.
fn resume_admitted<G, Leave>(
    terminal: Option<&(Arc<TerminalArbiter>, LaunchPermit)>,
    latch: &LaunchLatch,
    admit: impl FnOnce() -> Option<(G, Leave)>,
    native: impl FnOnce(Leave) -> Result<(), WindowsResumeFailure>,
) -> Option<Result<(), WindowsResumeFailure>> {
    if let Some((terminal, permit)) = terminal {
        return terminal.resume_at_boundary(*permit, admit, native);
    }
    let (held, leave) = admit()?;
    if !latch.start() {
        return None;
    }
    drop(held);
    let result = native(leave);
    latch.complete();
    Some(result)
}

impl TerminalArbiter {
    pub(crate) fn prepare_windows_launch(&self) -> LaunchPermit {
        let mut state = self.state.lock().unwrap();
        if state.chosen.is_none() && state.windows_launch == WindowsLaunch::OtherCall {
            state.windows_launch = WindowsLaunch::Preparing;
            state
                .open_app_launch
                .get_or_insert_with(std::sync::Arc::default);
        }
        LaunchPermit(state.launch_generation)
    }

    pub(crate) fn prepare_daemon_launch(&self) -> Option<(LaunchPermit, Arc<LaunchLatch>)> {
        let mut state = self.state.lock().unwrap();
        if state.chosen.is_some()
            || self.gate.stopped()
            || state.windows_launch != WindowsLaunch::OtherCall
        {
            return None;
        }
        state.windows_launch = WindowsLaunch::Preparing;
        state.daemon_creation = true;
        let latch = Arc::clone(state.open_app_launch.get_or_insert_with(Arc::default));
        Some((LaunchPermit(state.launch_generation), latch))
    }

    pub(crate) fn begin_windows_creation(&self, permit: LaunchPermit) -> bool {
        self.begin_windows_creation_on(permit, false)
    }

    pub(crate) fn begin_daemon_creation(&self, permit: LaunchPermit) -> bool {
        self.begin_windows_creation_on(permit, true)
    }

    fn begin_windows_creation_on(&self, permit: LaunchPermit, daemon: bool) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.launch_generation != permit.0
            || state.chosen.is_some()
            || self.gate.stopped()
            || state.windows_launch != WindowsLaunch::Preparing
            || state.daemon_creation != daemon
            || state.creation_cleanup != CreationCleanup::NotStarted
        {
            return false;
        }
        state.creation_cleanup = CreationCleanup::Pending;
        true
    }

    pub(crate) fn daemon_creation_pending(&self, permit: LaunchPermit) -> bool {
        let state = self.state.lock().unwrap();
        state.launch_generation == permit.0
            && state.chosen.is_none()
            && !self.gate.stopped()
            && state.windows_launch == WindowsLaunch::Preparing
            && state.daemon_creation
            && state.creation_cleanup == CreationCleanup::Pending
    }

    pub(crate) fn acknowledge_daemon_creation(&self, permit: LaunchPermit, exit_unconfirmed: bool) {
        let mut state = self.state.lock().unwrap();
        if state.launch_generation == permit.0
            && state.daemon_creation
            && matches!(
                state.creation_cleanup,
                CreationCleanup::NotStarted | CreationCleanup::Pending
            )
        {
            let now = Instant::now();
            state.creation_cleanup = if exit_unconfirmed {
                CreationCleanup::Queued(now)
            } else {
                CreationCleanup::Released(now)
            };
        }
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
        if !state.daemon_creation
            && !self.packaged_invocation()
            && matches!(state.cause, Some(TerminalCause::Cancelled))
        {
            if let Some(reply) = &mut state.chosen {
                *reply = rebuild_body(reply.clone(), |body| *body = image_refusal_reply());
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn resume_windows_launch(
        &self,
        permit: LaunchPermit,
        resume: impl FnOnce() -> Result<(), WindowsResumeFailure>,
    ) -> Option<Result<(), WindowsResumeFailure>> {
        self.resume_at_boundary(permit, || Some(((), ())), |()| resume())
    }

    /// `admit` is the final authority check. It locks the grants until the
    /// latch starts, then hands the permission to the native call.
    fn resume_at_boundary<G, Leave>(
        &self,
        permit: LaunchPermit,
        admit: impl FnOnce() -> Option<(G, Leave)>,
        resume: impl FnOnce(Leave) -> Result<(), WindowsResumeFailure>,
    ) -> Option<Result<(), WindowsResumeFailure>> {
        let launch = {
            let state = self.state.lock().unwrap();
            if state.launch_generation != permit.0
                || state.chosen.is_some()
                || self.gate.stopped()
                || state.windows_launch != WindowsLaunch::Preparing
                || state.creation_cleanup != CreationCleanup::Pending
            {
                return None;
            }
            state.open_app_launch.clone()?
        };
        // A suspended child cannot run. ResumeThread is the launch boundary;
        // a stop that loses admission must not wait for that native call.
        let (held, leave) = admit()?;
        if !launch.start() {
            return None;
        }
        drop(held);
        let result = resume(leave);
        launch.complete();
        let mut state = self.state.lock().unwrap();
        if state.launch_generation == permit.0 {
            state.windows_launch = match result {
                Ok(()) => WindowsLaunch::Resumed,
                Err(WindowsResumeFailure::AlreadyRunnable) => WindowsLaunch::ResumeIndeterminate,
                Err(WindowsResumeFailure::NotResumed) => WindowsLaunch::ResumeFailed,
            };
        }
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

    pub(super) fn open_app_terminal() -> Arc<TerminalArbiter> {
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

    pub(super) fn reply(terminal: &TerminalArbiter) -> Value {
        serde_json::from_slice(&terminal.state.lock().unwrap().chosen.as_ref().unwrap().body)
            .unwrap()
    }

    #[test]
    fn open_app_terminal_uses_launch_admission_instead_of_the_earlier_audit_commit() {
        for cause in [
            TerminalCause::Cancelled,
            TerminalCause::Deadline,
            TerminalCause::RouteClosed,
        ] {
            for launch_first in [false, true] {
                let terminal = open_app_terminal();
                let launch = terminal.arm_open_app();
                assert!(terminal.gate.begin_mutation());
                terminal.witness.mark_committed();
                if launch_first {
                    assert!(launch.start());
                }
                assert!(terminal.stop(cause));
                let body = reply(&terminal);
                assert_eq!(body["detail"]["dispatched"], launch_first, "{body}");
                if launch_first {
                    assert_eq!(body["outcome"], "dispatch_outcome_unknown", "{body}");
                } else {
                    assert!(!launch.start());
                }
            }
        }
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
        let at_boundary = std::sync::Barrier::new(2);
        let resume = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                terminal.resume_at_boundary(
                    permit,
                    || {
                        at_boundary.wait();
                        resume.wait();
                        Some(((), ()))
                    },
                    |()| panic!("stop won"),
                )
            });
            at_boundary.wait();
            cancel.cancel();
            resume.wait();
            assert_eq!(worker.join().unwrap(), None);
        });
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
    fn daemon_launch_does_not_replace_a_chosen_cancellation_with_late_worker_refusals() {
        let terminal = open_app_terminal();
        let (permit, latch) = terminal.prepare_daemon_launch().unwrap();
        assert!(terminal.begin_daemon_creation(permit));
        assert!(latch.commit_creation());
        assert!(terminal.stop(TerminalCause::Cancelled));
        let chosen = reply(&terminal);
        assert_eq!(chosen["outcome"], "cancelled");

        terminal.refuse_windows_launch_image(permit);
        let worker = rebuild_body(
            terminal.state.lock().unwrap().chosen.clone().unwrap(),
            |body| {
                body["detail"]["exit_confirmed"] = json!(false);
            },
        );
        terminal.preserve_stop_refusal_for_test(worker);
        assert_eq!(reply(&terminal), chosen);

        terminal.acknowledge_daemon_creation(permit, false);
        finalize_stop(&mut terminal.state.lock().unwrap(), None, false);
        assert_eq!(reply(&terminal), chosen);
    }

    #[test]
    fn daemon_launch_worker_timeout_and_terminal_deadline_preserve_the_first_choice() {
        use std::time::Duration;
        for worker_first in [false, true] {
            for late_cleanup in [false, true] {
                let terminal = open_app_terminal();
                let (permit, latch) = terminal.prepare_daemon_launch().unwrap();
                assert!(terminal.begin_daemon_creation(permit));
                assert!(latch.commit_creation());
                let worker = Frame::build_with_version(
                    PROTOCOL_VERSION,
                    FrameType::Response,
                    control_flags(),
                    1,
                    1,
                    1,
                    serde_json::to_vec(&json!({"outcome":"launch_failed", "detail":{
                        "dispatched":false, "exit_confirmed":false
                    }}))
                    .unwrap(),
                )
                .unwrap();
                if worker_first {
                    terminal.acknowledge_daemon_creation(permit, true);
                    assert!(terminal.complete_for_test(worker));
                    assert!(!terminal.stop(TerminalCause::Deadline));
                } else {
                    assert!(terminal.stop(TerminalCause::Deadline));
                    terminal.acknowledge_daemon_creation(permit, true);
                    assert!(!terminal.complete_for_test(worker));
                }
                {
                    let mut state = terminal.state.lock().unwrap();
                    let CreationCleanup::Queued(acknowledged) = state.creation_cleanup else {
                        panic!("the worker did not report unconfirmed exit");
                    };
                    let cutoff = if late_cleanup {
                        acknowledged - Duration::from_nanos(1)
                    } else {
                        acknowledged
                    };
                    finalize_stop(&mut state, Some(cutoff), false);
                }
                let body = reply(&terminal);
                let expected = match (worker_first, late_cleanup) {
                    (true, _) => "launch_failed",
                    (false, false) => "action_deadline_exceeded",
                    (false, true) => "dispatch_outcome_unknown",
                };
                assert_eq!(body["outcome"], expected, "{body}");
                assert_eq!(body["detail"]["dispatched"], false, "{body}");
                assert_eq!(body["detail"]["exit_confirmed"], false, "{body}");
            }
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

    fn stop_during_resume(native_success: bool) -> Value {
        use std::sync::mpsc::{channel, sync_channel};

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
            let (returned, cancel_returned) = channel();
            let stopper = scope.spawn(move || {
                cancel.cancel();
                returned.send(()).unwrap();
            });
            let returned_during_resume =
                cancel_returned.recv_timeout(crate::test_support::HANG_GUARD);
            let before_native = returned_during_resume.is_ok().then(|| reply(&terminal));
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
            let before_native =
                before_native.expect("stop waited on the native resume after launch admission");
            assert_eq!(before_native["outcome"], "dispatch_outcome_unknown");
            assert_eq!(before_native["detail"]["dispatched"], true);
            if !native_success {
                terminal.note_unconfirmed_windows_exit(permit);
                finalize_stop(&mut terminal.state.lock().unwrap(), None, false);
            }
            reply(&terminal)
        })
    }

    #[test]
    fn windows_launch_stop_after_admission_does_not_wait_for_resume() {
        let body = stop_during_resume(true);
        assert_eq!(body["outcome"], "dispatch_outcome_unknown", "{body}");
        assert_eq!(body["detail"]["dispatched"], true, "{body}");
    }

    #[test]
    fn windows_launch_stop_after_admission_stays_indeterminate_if_resume_fails() {
        let body = stop_during_resume(false);
        assert_eq!(body["outcome"], "dispatch_outcome_unknown", "{body}");
        assert_eq!(body["detail"]["dispatched"], true, "{body}");
        assert_eq!(body["detail"]["exit_confirmed"], false, "{body}");
    }
}
