use super::launch_intent_identity;
use crate::computer_capability::{computer_audit, RunningComputerAudit};
use cerebellum_computer::{
    audit::{journal_identity, ComputerPlaneDescriptor, ObservationState, TypedCaptureDispatch},
    grounding::ContainmentRung,
};
use cerebellum_core::{dispatch_witness::DispatchWitness, identity::SessionKind};

fn commit_launch_intent(witness: DispatchWitness) -> (RunningComputerAudit, u64) {
    let mut audit = computer_audit(crate::JournalPersistence::Isolated).unwrap();
    let mut identity =
        journal_identity("principal", "conversation", "project", SessionKind::Primary);
    identity.witness = witness;
    let capability = super::ComputerCapability::OpenApp;
    let rung = ContainmentRung::GlobalNone;
    let descriptor =
        ComputerPlaneDescriptor::new(capability, rung, ObservationState::HumanUnobserved);
    let reservation = audit
        .reserve(launch_intent_identity(identity), descriptor)
        .unwrap();
    let material = TypedCaptureDispatch::new(capability, rung, ObservationState::HumanUnobserved)
        .dispatch_material(capability.capability_id().as_bytes().to_vec());
    let token = audit
        .commit_dispatched(reservation, &material, b"app_grant".to_vec(), None)
        .unwrap();
    (audit, token.action_obligation_id())
}

#[cfg(not(windows))]
#[test]
fn launch_intent_keeps_the_call_witness_off_windows() {
    let witness = DispatchWitness::armed();
    let (_audit, _) = commit_launch_intent(witness.clone());
    assert!(witness.committed());
}

#[cfg(windows)]
#[test]
fn windows_spawn_lock_stop_is_not_dispatched_with_a_committed_launch_intent() {
    use crate::terminal_arbiter::{TerminalArbiter, TerminalCause};
    use cerebellum_core::journal::{LifecycleState, RecoveryClassification, TerminalKind};
    use std::{io, sync::mpsc, time::Duration};
    use subc_protocol::{Flags, Frame, FrameType, Priority, PROTOCOL_VERSION};

    let terminal = TerminalArbiter::new(
        Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            9,
            3,
            71,
            br#"{"name":"computer_use","arguments":{"action":"open_app"}}"#.to_vec(),
        )
        .unwrap(),
    );
    let (mut audit, obligation) = commit_launch_intent(terminal.witness.clone());
    let system_image = cerebellum_windows::windows_system_directory()
        .unwrap()
        .join("where.exe");
    let timeout = Duration::from_secs(5);
    let (holding, held) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let (prepared, ready) = mpsc::channel();
    std::thread::scope(|scope| {
        let holder = scope.spawn(|| {
            cerebellum_windows::suspended_process(
                &system_image,
                || Ok(()),
                move || {
                    holding.send(()).map_err(io::Error::other)?;
                    released.recv_timeout(timeout).map_err(io::Error::other)?;
                    Err(io::ErrorKind::Interrupted.into())
                },
                |_| {},
            )
        });
        held.recv_timeout(timeout).unwrap();
        let gate = &terminal.gate;
        let system_image = &system_image;
        let worker = scope.spawn(move || {
            cerebellum_windows::suspended_process(
                system_image,
                move || {
                    assert!(gate.prepare_windows_mutation());
                    prepared.send(()).map_err(io::Error::other)
                },
                || {
                    Err(if gate.stopped() {
                        io::ErrorKind::Interrupted
                    } else {
                        io::ErrorKind::Other
                    }
                    .into())
                },
                |_| {},
            )
        });
        ready.recv_timeout(timeout).unwrap();
        assert_eq!(
            audit.read_obligation_audit(obligation).unwrap().lifecycle,
            LifecycleState::Dispatched
        );
        assert!(terminal.stop(TerminalCause::Deadline));
        let reply: serde_json::Value =
            serde_json::from_slice(&terminal.chosen_reply_for_windows_test().body).unwrap();
        release.send(()).unwrap();
        assert_eq!(reply["outcome"], "action_deadline_exceeded");
        assert_eq!(reply["detail"]["dispatched"], false);
        assert!(
            matches!(holder.join().unwrap(), Err(error) if error.kind() == io::ErrorKind::Interrupted)
        );
        assert!(
            matches!(worker.join().unwrap(), Err(error) if error.kind() == io::ErrorKind::Interrupted)
        );
    });
    // If cerebellum crashed before recording an outcome, recovery of the
    // persisted intent would still classify the dispatch as interrupted.
    let recovered = audit.recover_active();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].action_obligation_id, obligation);
    assert_eq!(
        recovered[0].classification,
        RecoveryClassification::ProvisionalDispatched
    );
    assert_eq!(
        recovered[0].terminal_kind,
        TerminalKind::RecoveryDispatchFinalized
    );
}
