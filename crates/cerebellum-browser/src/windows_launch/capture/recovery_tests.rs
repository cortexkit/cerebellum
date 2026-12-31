use super::*;
use crate::browser_launch::{
    AttestedLaunchRequest, ExecutableIdentityChain, ExecutableIdentityCheckpoints,
    ExecutableIdentityClaim, ExecutableIdentityRecord, LaunchAttestationRecord,
    LaunchGenerationRecord, LaunchJournalPort, PreSpawnIdentityVerification,
    WindowsLaunchJournalInput,
};
use crate::profile_custody::current_supervisor_generation;
use cerebellum_core::journal::LifecycleState;
use cerebellum_windows::process::{observe_process_generation, ProcessGenerationLiveness};

#[test]
fn windows_capture_startup_retains_records_from_a_different_root() {
    let scratch = cortexkit_test_support::ScratchDir::new("windows-capture-relocated");
    let previous_root = scratch.join("previous-capture");
    let current_root = scratch.join("current-capture");
    let config = crate::browser_config::short_test_browser_config();
    let live = current_supervisor_generation().unwrap();
    let gone = SupervisorGeneration::from_windows_filetime(live.pid, live.start_time + 1);
    let old = super::super::writer::LaunchState::durable(&scratch, &config, None).unwrap();
    for root in [&previous_root, &current_root] {
        WindowsCaptureFs.prepare_root(root).unwrap();
    }
    let previous_root = checked_root(&previous_root)
        .unwrap()
        .canonical_path()
        .to_owned();
    let current_root = checked_root(&current_root)
        .unwrap()
        .canonical_path()
        .to_owned();
    let ids = [("a1", live), ("b2", gone)];
    let records = old
        .with_journal(|journal| {
            ids.map(|(id, generation)| {
                let path = profile_directory(&previous_root, id);
                for root in [&previous_root, &current_root] {
                    let directory = profile_directory(root, id);
                    fs::create_dir(&directory).unwrap();
                    fs::write(directory.join("untouched"), id).unwrap();
                }
                let intent = capture_intent(id, path, gone);
                let attested = capture_attestation(&intent, generation);
                let mut handle = journal.record_intent(&intent).unwrap();
                journal
                    .record_generation(&mut handle, &attested.generation)
                    .unwrap();
                journal.commit_attestation(&mut handle, &attested).unwrap();
                (intent, handle.sequence())
            })
        })
        .unwrap();
    drop(old);

    for (root, expected_stranded) in [
        (Some(previous_root.as_path()), 0),
        (Some(current_root.as_path()), 2),
        (Some(scratch.join("uncreated-capture").as_path()), 2),
    ] {
        let startup = super::super::writer::LaunchState::durable(&scratch, &config, root).unwrap();
        assert_eq!(startup.stranded_capture_records, expected_stranded);
        assert_eq!(
            startup.pending,
            records.each_ref().map(|(intent, _)| intent.clone())
        );
        startup
            .with_journal(|journal| {
                for (intent, sequence) in &records {
                    assert_eq!(
                        journal.read_attempt(*sequence).unwrap().lifecycle,
                        LifecycleState::Dispatched
                    );
                    // Both process termination and profile release require this exact placement.
                    assert_eq!(
                        recovery_target(root, intent).is_err(),
                        expected_stranded != 0
                    );
                }
            })
            .unwrap();
        assert_eq!(
            observe_process_generation(live.pid, live.start_time),
            ProcessGenerationLiveness::Live
        );
        for root in [&previous_root, &current_root] {
            for (id, _) in ids {
                assert_eq!(
                    fs::read(profile_directory(root, id).join("untouched")).unwrap(),
                    id.as_bytes()
                );
            }
        }
    }
}

fn capture_intent(
    id: &str,
    path: PathBuf,
    supervisor: SupervisorGeneration,
) -> AuthorizedLaunchIntent {
    let fixture: AuthorizedLaunchIntent = serde_json::from_str(include_str!(
        "../../../../cerebellum/tests/fixtures/launch-intent-v4.json"
    ))
    .unwrap();
    let mut profile = fixture.profile;
    profile.profile_uuid = format!("fixture-profile-{id}");
    profile.disposition = LaunchProfile::Capture;
    AttestedLaunchRequest {
        launch_attempt_id: format!("capture-{id}"),
        holder_id: format!("fixture-holder-{id}"),
        route: fixture.route,
        profile,
        executable: PathBuf::from(r"C:\fixture\chrome.exe"),
        arguments: Vec::new(),
        environment: Vec::new(),
        // A synthetic signed identity can be attested in the journal but cannot
        // authorize Windows recovery to terminate the live test process.
        verified_executable_identity: fixture.verified_executable_identity,
        pre_spawn_identity_verification: PreSpawnIdentityVerification::Established,
        windows_journal: Some(WindowsLaunchJournalInput {
            supervisor,
            canonical_profile_path: path,
            command_line: r"C:\fixture\chrome.exe".encode_utf16().collect(),
        }),
    }
    .durable_intent()
}

fn capture_attestation(
    intent: &AuthorizedLaunchIntent,
    generation: SupervisorGeneration,
) -> LaunchAttestationRecord {
    let claim = ExecutableIdentityClaim::CodeSigned {
        signing_identifier: "com.example.browser".into(),
        unique_code_hash: "a1b2c3".into(),
    };
    LaunchAttestationRecord {
        generation: LaunchGenerationRecord {
            intent: intent.clone(),
            process_generation: BrowserProcessGeneration::from_windows_filetime(
                generation.pid,
                generation.start_time,
            ),
        },
        observed_executable_identity: claim.clone(),
        executable_identity_chain: ExecutableIdentityChain::NoWalkPerformed {
            attestation: ExecutableIdentityRecord { claim, path: None },
        },
        executable_identity_checkpoints: ExecutableIdentityCheckpoints::BeforeSpawnAndAfterExec,
    }
}
