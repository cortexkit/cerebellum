//! Windows application launch, resume admission, and cleanup evidence.

use super::call::DesktopCall;
use cerebellum_computer::app_state::{source::WindowsResumeFailure, LaunchLatch};
use cerebellum_permissions::cingulate_client::wire::Execution;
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

/// A blocking launch worker can return after its host block ends. Its cleanup
/// acknowledgment must not update a later block's handshake.
#[derive(Clone, Copy)]
pub(crate) struct LaunchPermit(pub(crate) u64);

/// Resume once `admit` passes, at the call's own terminal boundary or, for a
/// call without a terminal, on its `latch` alone. The grant locks are held
/// only until the latch starts; the permission to resume goes to the effect.
fn resume_admitted<G, Leave>(
    terminal: Option<&(Arc<dyn DesktopCall>, LaunchPermit)>,
    latch: &LaunchLatch,
    admit: impl FnOnce() -> Option<(G, Leave)>,
    native: impl FnOnce(Leave) -> Result<(), WindowsResumeFailure>,
) -> Option<Result<(), WindowsResumeFailure>> {
    if let Some((terminal, permit)) = terminal {
        return terminal.resume_at_boundary(*permit, Box::new(|latch| latch.resume(admit, native)));
    }
    latch.resume(admit, native)?.for_latch(latch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal_arbiter::{
        desktop_launch::finalize_stop, rebuild_body, TerminalArbiter, TerminalCause,
    };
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
        cancel.bind_call(terminal.clone());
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
    fn windows_launch_cannot_record_a_resume_from_another_latch() {
        static OTHER: std::sync::LazyLock<LaunchLatch> =
            std::sync::LazyLock::new(LaunchLatch::default);
        let (terminal, _cancel, permit) = prepared();
        let answer = terminal.resume_at_boundary(
            permit,
            Box::new(|unused| {
                assert!(!unused.started());
                OTHER.resume(|| Some(((), ())), |()| Ok(()))
            }),
        );
        assert!(OTHER.started());
        assert_eq!(answer, None);
        {
            let state = terminal.state.lock().unwrap();
            assert!(!state.open_app_launch.as_ref().unwrap().started());
            assert!(state.windows_launch == WindowsLaunch::Preparing);
        }
        assert_eq!(
            terminal.resume_windows_launch(permit, || Ok(())),
            Some(Ok(()))
        );
        assert!(terminal.state.lock().unwrap().windows_launch == WindowsLaunch::Resumed);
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
                    Box::new(|latch| {
                        latch.resume(
                            || {
                                at_boundary.wait();
                                resume.wait();
                                Some(((), ()))
                            },
                            |()| panic!("stop won"),
                        )
                    }),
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
