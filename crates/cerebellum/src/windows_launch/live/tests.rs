use std::{fs, os::windows::fs::OpenOptionsExt, path::Path};

use cerebellum_core::journal::LifecycleState;
use subc_protocol::{scope, BindIdentity, Principal, RouteTarget};

use crate::{
    browser_launch::{
        AttestedLaunchRequest, AuthorizedLaunchIntent, BrowserProcessGeneration,
        ExecutableIdentityChain, ExecutableIdentityCheckpoints, ExecutableIdentityClaim,
        ExecutableIdentityRecord, LaunchAttestationRecord, LaunchGenerationRecord,
        LaunchJournalPort, PreSpawnIdentityVerification, WindowsLaunchJournalInput,
        LAUNCH_JOURNAL_FILE_NAME,
    },
    profile_custody::{FilesystemProfileCustodyJournal, KernelSupervisorLiveness},
    windows_launch::{data_root, discovery::DiscoveryRoots},
    HealthState, Planes,
};

use super::{super::capture, *};

fn accepted(project: &str) -> AcceptedBindFacts {
    let scope = scope::ScopeStamp::new(
        Principal::Reserved {
            module_id: "prefrontal".into(),
        },
        "windows-cleanup-fixture",
        1,
        scope::ScopeKind::Head,
    )
    .with_owner_authorized(true)
    .with_attributes(
        scope::ScopeAttributes::new()
            .with_agent_id(Some(project.into()))
            .with_delegates(true),
    );
    AcceptedBindFacts::from_bind(
        &BindIdentity::new("windows-fixture", "windows-fixture-session"),
        crate::session_caller_principal_for_test(),
        Some(&json!({
            "agentProjectId": project,
            "sessionKind": "primary",
            "effectiveCapabilityScope": ["*"],
            "browserControlOperations": ["browser.launch"],
        })),
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(Some(scope))
}

/// Stage a real profile attachment and journal commitment without starting
/// Chrome. The recorded supervisor and browser creation times do not match
/// the live test process, so recovery observes both generations as gone.
fn stage_finished_process(
    state: &Arc<LaunchState>,
    mut lifecycle: ProfileLifecycle,
    accepted: &AcceptedBindFacts,
    attempt: &str,
) -> (LiveCleanup, u64) {
    let context = stamped_context(accepted).unwrap();
    assert_eq!(context.profile_disposition(), ProfileDisposition::Durable);
    let capture_id = capture::capture_id(attempt);
    let key = if capture_id.is_some() {
        capture::custody_key(
            context.agent_project_id(),
            context.conversation_key(),
            attempt,
        )
    } else {
        ProfileCustodyKey::durable(context.agent_project_id())
    };
    let live = current_supervisor_generation().unwrap();
    let supervisor = crate::profile_custody::SupervisorGeneration::from_windows_filetime(
        live.pid,
        live.start_time + 1,
    );
    let root = lifecycle.registry().root().canonical_path();
    let mut locks = CustodyLocks::open(
        root,
        supervisor,
        FilesystemProfileCustodyJournal::open(root.join(".ck-browser-profile-custody")).unwrap(),
        KernelSupervisorLiveness,
    )
    .unwrap();
    let invocation = InvocationToken::from_trusted_invocation("fixture");
    let reservation = JournalReservationHandle::from_recorded_reservation(&invocation, "fixture");
    let dispatch =
        DispatchCommitmentToken::from_durable_commitment(&invocation, &reservation, "fixture");
    let mut binding = ProfileBoundLaunch::new(&mut lifecycle, &mut locks);
    let held = binding
        .acquire_and_prepare_by(
            key,
            |_, locks, key, holder| locks.acquire(key, holder),
            |lifecycle| match capture_id {
                Some(id) => {
                    lifecycle.prepare_windows_capture(&invocation, &reservation, &context, id)
                }
                None => lifecycle.prepare_context_open(&invocation, &reservation, &context),
            },
        )
        .unwrap();
    let opened = binding
        .launch_windows_prepared(held, &dispatch, attempt)
        .unwrap();
    let profile = ProfileCleanup {
        directory: opened.profile_directory().to_owned(),
        holder: opened.holder_id().as_str().into(),
        supervisor,
        uuid: lifecycle
            .current_open(context.conversation_key())
            .profile_uuid
            .unwrap(),
        lifecycle,
        locks,
        held: Some(opened),
        rollback_failure: None,
        capture: capture_id.is_some(),
    };
    let (commitment, sequence) = state
        .with_journal(|journal| record_launch(journal, &profile, accepted, attempt))
        .unwrap();
    (
        LiveCleanup {
            profile,
            state: Arc::clone(state),
            commitment,
            outcome: Some(BrowserSessionTerminalOutcome::Closed),
            result: None,
            trace: None,
        },
        sequence,
    )
}

fn record_launch(
    journal: &mut Journal,
    profile: &ProfileCleanup,
    accepted: &AcceptedBindFacts,
    attempt: &str,
) -> (SessionCommitment, u64) {
    let template: AuthorizedLaunchIntent = serde_json::from_str(include_str!(
        "../../../tests/fixtures/launch-intent-v4.json"
    ))
    .unwrap();
    let input = profile.launch_input(accepted, attempt).unwrap();
    let intent = AttestedLaunchRequest {
        launch_attempt_id: input.attempt_id,
        holder_id: input.holder_id,
        route: input.route,
        profile: input.profile,
        executable: PathBuf::from(r"C:\fixture\chrome.exe"),
        arguments: Vec::new(),
        environment: Vec::new(),
        verified_executable_identity: template.verified_executable_identity,
        pre_spawn_identity_verification: PreSpawnIdentityVerification::Established,
        windows_journal: Some(WindowsLaunchJournalInput {
            supervisor: input.supervisor,
            canonical_profile_path: input.canonical_directory,
            command_line: r"C:\fixture\chrome.exe".encode_utf16().collect(),
        }),
    }
    .durable_intent();
    let generation = LaunchGenerationRecord {
        intent: intent.clone(),
        process_generation: BrowserProcessGeneration::from_windows_filetime(
            profile.supervisor.pid,
            profile.supervisor.start_time,
        ),
    };
    let claim = ExecutableIdentityClaim::CodeSigned {
        signing_identifier: "com.example.browser".into(),
        unique_code_hash: "a1b2c3".into(),
    };
    let mut handle = journal.record_intent(&intent).unwrap();
    journal.record_generation(&mut handle, &generation).unwrap();
    journal
        .commit_attestation(
            &mut handle,
            &LaunchAttestationRecord {
                generation,
                observed_executable_identity: claim.clone(),
                executable_identity_chain: ExecutableIdentityChain::NoWalkPerformed {
                    attestation: ExecutableIdentityRecord { claim, path: None },
                },
                executable_identity_checkpoints:
                    ExecutableIdentityCheckpoints::BeforeSpawnAndAfterExec,
            },
        )
        .unwrap();
    (
        journal.windows_session_commitment(&intent).unwrap(),
        handle.sequence(),
    )
}

fn block_deletion(path: &Path) -> fs::File {
    fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2) // FILE_SHARE_READ | FILE_SHARE_WRITE, not FILE_SHARE_DELETE
        .open(path)
        .unwrap()
}

#[test]
fn windows_capture_restarts_and_retries_a_failed_disposable_delete_at_the_same_root() {
    let home = cortexkit_test_support::ScratchDir::new("capture-retry");
    let root = home.join("capture");
    capture::prepare_root_for_test(&root).unwrap();
    let config = Planes::short_test_browser_config();
    let state = Arc::new(LaunchState::durable(&home, &config, Some(&root)).unwrap());
    let (mut cleanup, sequence) = stage_finished_process(
        &state,
        capture::open_lifecycle(&root).unwrap(),
        &accepted("capture-project"),
        "capture-a1",
    );
    let profile = cleanup.profile.directory.clone();
    let child = profile.join("chrome-held-file");
    fs::write(&child, b"fixture").unwrap();
    let blocked = block_deletion(&child);
    assert!(matches!(
        cleanup.after_reap(),
        Err(CleanupStage::DisposableDelete)
    ));
    assert!(profile.is_dir());
    drop(blocked);
    drop(cleanup);
    drop(state);

    let reopened = LaunchState::durable(&home, &config, Some(&root)).unwrap();
    assert!(
        reopened.pending.is_empty(),
        "startup could not retry capture deletion"
    );
    assert!(!profile.exists());
    reopened
        .with_journal(|journal| {
            assert!(journal.active_launch_record(sequence).unwrap().is_none());
        })
        .unwrap();
}

struct CaptureRecoveryCut {
    home: cortexkit_test_support::ScratchDir,
    root: PathBuf,
    profile: PathBuf,
    registry: PathBuf,
    sequence: u64,
}

impl CaptureRecoveryCut {
    fn stage() -> Self {
        let home = cortexkit_test_support::ScratchDir::new("capture-recovery-cut");
        let root = home.join("capture");
        capture::prepare_root_for_test(&root).unwrap();
        let config = Planes::short_test_browser_config();
        let state = Arc::new(LaunchState::durable(&home, &config, Some(&root)).unwrap());
        let (cleanup, sequence) = stage_finished_process(
            &state,
            capture::open_lifecycle(&root).unwrap(),
            &accepted("capture-project"),
            "capture-a1",
        );
        let profile = cleanup.profile.directory.clone();
        drop(cleanup);
        Self {
            home,
            registry: root.join(".ck-browser-profile-registry-v1.json"),
            root,
            profile,
            sequence,
        }
    }

    fn restart(&self) -> LaunchState {
        LaunchState::durable(
            &self.home,
            &Planes::short_test_browser_config(),
            Some(&self.root),
        )
        .unwrap()
    }

    fn assert_pending(&self, state: &LaunchState, registry_before: &[u8]) {
        assert_eq!(state.pending.len(), 1, "capture must stay pending");
        assert_eq!(state.pending[0].launch_attempt_id, "capture-a1");
        assert_eq!(fs::read(&self.registry).unwrap(), registry_before);
        state
            .with_journal(|journal| {
                assert_eq!(
                    journal.read_attempt(self.sequence).unwrap().lifecycle,
                    LifecycleState::Dispatched
                );
            })
            .unwrap();
    }

    fn assert_directory_absent(&self) {
        assert_eq!(
            fs::symlink_metadata(&self.profile).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
    }

    fn assert_recovered(&self) {
        let state = self.restart();
        assert!(
            state.pending.is_empty(),
            "capture remained pending after the directory was removed"
        );
        self.assert_directory_absent();
        let registry: serde_json::Value =
            serde_json::from_slice(&fs::read(&self.registry).unwrap()).unwrap();
        assert!(registry["records"].as_object().unwrap().is_empty());
        state
            .with_journal(|journal| {
                let record = journal.read_attempt(self.sequence).unwrap();
                assert_eq!(record.lifecycle, LifecycleState::Finalized);
                assert!(record.recovery_supplied_terminal);
            })
            .unwrap();
    }
}

#[test]
fn windows_capture_recovery_cut_retries_a_failed_registry_write_after_directory_removal() {
    let cut = CaptureRecoveryCut::stage();
    let registry_before = fs::read(&cut.registry).unwrap();
    let blocked = block_deletion(&cut.registry);
    let state = cut.restart();
    cut.assert_directory_absent();
    cut.assert_pending(&state, &registry_before);
    drop(state);
    drop(blocked);

    cut.assert_recovered();
}

#[test]
fn windows_capture_recovery_cut_restarts_after_directory_removal_before_registry_write() {
    let cut = CaptureRecoveryCut::stage();
    let registry_before = fs::read(&cut.registry).unwrap();
    // Simulate stopping after deleting the directory, before the registry write.
    fs::remove_dir_all(&cut.profile).unwrap();
    assert_eq!(fs::read(&cut.registry).unwrap(), registry_before);

    cut.assert_recovered();
}

#[test]
fn windows_capture_recovery_cut_leaves_an_inaccessible_directory_pending() {
    let cut = CaptureRecoveryCut::stage();
    let registry_before = fs::read(&cut.registry).unwrap();
    let witness = cut.profile.join("witness");
    fs::write(&witness, b"original").unwrap();
    let blocked = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .custom_flags(0x02000000) // FILE_FLAG_BACKUP_SEMANTICS opens the directory itself.
        .open(&cut.profile)
        .unwrap();
    let state = cut.restart();
    cut.assert_pending(&state, &registry_before);
    drop(blocked);
    assert_eq!(fs::read(witness).unwrap(), b"original");
}

#[test]
fn windows_capture_recovery_cut_leaves_a_substituted_directory_pending() {
    let cut = CaptureRecoveryCut::stage();
    let registry_before = fs::read(&cut.registry).unwrap();
    let parked = cut.root.join("parked");
    fs::rename(&cut.profile, &parked).unwrap();
    fs::create_dir(&cut.profile).unwrap();
    let witness = cut.profile.join("witness");
    fs::write(&witness, b"replacement").unwrap();

    let state = cut.restart();
    cut.assert_pending(&state, &registry_before);
    assert_eq!(fs::read(witness).unwrap(), b"replacement");
    assert!(parked.is_dir());
}

#[test]
fn windows_durable_profile_refuses_second_holder_after_failed_terminal_write() {
    let home = cortexkit_test_support::ScratchDir::new("terminal-write-retry");
    let config = Planes::short_test_browser_config();
    let (_planes, service) = Planes::with_windows_browser_test_root(
        Arc::new(HealthState::new()),
        config.clone(),
        &home,
        DiscoveryRoots::new(None, None, None),
        Vec::new(),
    )
    .unwrap();
    let state = service.startup.as_ref().unwrap();
    let route = accepted("durable-project");
    let (mut cleanup, sequence) =
        stage_finished_process(state, state.lifecycle().unwrap(), &route, "first-attempt");
    let journal_path = data_root::launch_journal_dir(&home).join(LAUNCH_JOURNAL_FILE_NAME);
    let blocked = block_deletion(&journal_path);
    assert!(matches!(
        cleanup.after_reap(),
        Err(CleanupStage::RecordTerminalization)
    ));
    assert!(cleanup.profile.held.is_none());
    assert!(
        cleanup.profile.rollback_failure.is_none(),
        "custody release failed instead"
    );
    drop(blocked);
    drop(cleanup);
    let replacement = state
        .with_journal(|journal| {
            assert_eq!(
                journal.read_attempt(sequence).unwrap().lifecycle,
                LifecycleState::Dispatched
            );
            service.take_profile(state, journal, &route, "replacement-attempt")
        })
        .unwrap();
    service
        .take_and_return_profile_custody(&accepted("another-project"), "unrelated")
        .expect("an unrelated durable profile remains launchable");

    let reopened = LaunchState::durable(&home, &config, None)
        .expect("a replacement holder must not obstruct startup recovery");
    assert!(reopened.pending.is_empty());
    assert_eq!(
        replacement.err(),
        Some(BrowserLaunchOutcome::RegistryProfileBusy.as_json())
    );
    reopened
        .with_journal(|journal| {
            assert!(journal.active_launch_record(sequence).unwrap().is_none());
        })
        .unwrap();
    service
        .take_and_return_profile_custody(&route, "recovered")
        .expect("the durable profile is usable after recovery settles the launch");
}
