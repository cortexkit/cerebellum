use super::*;
use crate::browser_session::BrowserSessionTerminalOutcome;
use cerebellum_core::journal::{
    FilesystemJournalStorage, LifecycleState, RecoveryAction, TerminalKind,
};
use sha2::{Digest, Sha256};

#[test]
fn browser_launch_file_round_trips_byte_for_byte_across_restart() {
    // Two completed launches and one still open, captured from the filesystem
    // writer. The request, profiles and process generation are all made up.
    const FROZEN: &[u8] = include_bytes!("../../../tests/fixtures/browser-launch-compat.json");
    let dir = cortexkit_test_support::ScratchDir::new("browser-launch-compat");
    let path = dir.join(LAUNCH_JOURNAL_FILE_NAME);
    let storage = FilesystemJournalStorage::new(&path);
    let config = JournalConfig {
        journal_retention_bytes: 64 * 1024,
        journal_finished_history_bytes: 64 * 1024,
        journal_max_entry_bytes: 32 * 1024,
    };
    let mut journal = DurableLaunchJournal::open(config, storage.clone()).unwrap();
    for (id, closed) in [("closed-1", true), ("closed-2", true), ("open-3", false)] {
        let mut attempt = request();
        attempt.launch_attempt_id = id.to_owned();
        dispatch_attempt_as(&mut journal, &attempt, LAUNCH_CODEC_VERSION, None);
        if closed {
            journal
                .finalize_session(id, BrowserSessionTerminalOutcome::Closed)
                .unwrap();
        }
    }
    drop(journal);
    assert!(
        std::fs::read(&path).unwrap() == FROZEN,
        "initial writer bytes changed"
    );
    std::fs::write(&path, FROZEN).unwrap();

    let mut journal = DurableLaunchJournal::open(config, storage.clone()).unwrap();
    assert!(
        std::fs::read(&path).unwrap() == FROZEN,
        "opening rewrote the frozen journal"
    );
    for (sequence, id, lifecycle, terminal_kind) in [
        (
            1,
            "closed-1",
            LifecycleState::Finalized,
            Some(TerminalKind::FinalizedCommitted),
        ),
        (
            2,
            "closed-2",
            LifecycleState::Finalized,
            Some(TerminalKind::FinalizedCommitted),
        ),
        (3, "open-3", LifecycleState::Dispatched, None),
    ] {
        let audit = journal.read_attempt(sequence).unwrap();
        let intent: AuthorizedLaunchIntent =
            serde_json::from_slice(&audit.descriptor_bytes).unwrap();
        assert_eq!(intent.launch_attempt_id, id);
        assert_eq!(audit.lifecycle, lifecycle);
        assert_eq!(audit.terminal_kind, terminal_kind);
        assert_eq!(audit.attachment_slots.len(), 2);
    }

    let mut next = request();
    next.launch_attempt_id = "closed-4".to_owned();
    let (sequence, _) = dispatch_attempt_as(&mut journal, &next, LAUNCH_CODEC_VERSION, None);
    assert_eq!(sequence, 4);
    journal
        .finalize_session("closed-4", BrowserSessionTerminalOutcome::Closed)
        .unwrap();
    drop(journal);

    let after_write = std::fs::read(&path).unwrap();
    let mut journal = DurableLaunchJournal::open(config, storage.clone()).unwrap();
    let events = Events::new();
    let mut process = RecordingOrphanProcess::new(Ok(None), events.clone());
    let mut custody = RecordingOrphanCustody::new(events);
    assert_eq!(
        recover_browser_launches(&mut journal, &mut process, &mut custody).unwrap(),
        vec![BrowserLaunchRecoveryOutcome {
            sequence: 3,
            process: RecoveredBrowserProcess::NotRunning,
            journal_action: Some(RecoveryAction::DispatchFinalized),
        }]
    );
    assert_eq!(process.observation_calls, 1);
    assert_eq!(process.termination_calls, 0);
    assert_eq!(custody.releases, ["holder-1"]);
    let audit = journal.read_attempt(3).unwrap();
    assert_eq!(
        audit.terminal_kind,
        Some(TerminalKind::RecoveryDispatchFinalized)
    );
    assert!(audit.recovery_supplied_terminal);
    let recovered = std::fs::read(&path).unwrap();

    // The full file is pinned at each stage, not just its JSON values. This
    // catches changes to the envelope, field order, encoding, and byte charges.
    assert_eq!(
        [after_write, recovered].map(|bytes| format!("{:x}", Sha256::digest(bytes))),
        [
            "a38be0075aa73d51f1b0066dccf171fc85d4f957dfc431936668076ba28f8acd",
            "55db309ac8adf9e70bfa0191f8c2f3cf2869b67fdef8726f85443b5027bb7250",
        ]
    );
}
