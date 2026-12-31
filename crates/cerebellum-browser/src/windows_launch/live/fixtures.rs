use super::super::capture;
use crate::browser_config::BrowserConfig;
use cerebellum_core::journal::LifecycleState;
use std::{fs, path::Path};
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
};

pub(super) fn accepted(project: &str) -> AcceptedBindFacts {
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
        Some(Principal::Reserved {
            module_id: cerebellum_core::principal::SESSION_CALLER_MODULE_ID.into(),
        }),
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
pub(super) fn stage_finished_process(
    state: &Arc<LaunchState>,
    lifecycle: ProfileLifecycle,
    accepted: &AcceptedBindFacts,
    attempt: &str,
) -> (LiveCleanup, u64) {
    stage_finished_process_with_intent(state, lifecycle, accepted, attempt, |profile| {
        legacy_intent(profile, accepted, attempt)
    })
}

pub(super) fn stage_finished_process_with_intent(
    state: &Arc<LaunchState>,
    mut lifecycle: ProfileLifecycle,
    accepted: &AcceptedBindFacts,
    attempt: &str,
    intent: impl FnOnce(&ProfileCleanup) -> AuthorizedLaunchIntent,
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
        .with_journal(|journal| record_launch(journal, intent(&profile), supervisor))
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

fn legacy_intent(
    profile: &ProfileCleanup,
    accepted: &AcceptedBindFacts,
    attempt: &str,
) -> AuthorizedLaunchIntent {
    let template: AuthorizedLaunchIntent = serde_json::from_str(include_str!(
        "../../../../cerebellum/tests/fixtures/launch-intent-v4.json"
    ))
    .unwrap();
    let input = profile.launch_input(accepted, attempt).unwrap();
    AttestedLaunchRequest {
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
    .durable_intent()
}

fn record_launch(
    journal: &mut Journal,
    intent: AuthorizedLaunchIntent,
    supervisor: crate::profile_custody::SupervisorGeneration,
) -> (SessionCommitment, u64) {
    let generation = LaunchGenerationRecord {
        intent: intent.clone(),
        process_generation: BrowserProcessGeneration::from_windows_filetime(
            supervisor.pid,
            supervisor.start_time,
        ),
    };
    let claim = match &intent.verified_executable_identity {
        crate::browser_launch::VerifiedExecutableIdentity::WindowsImage(image) => {
            ExecutableIdentityClaim::WindowsImage {
                publisher: image.publisher.clone(),
                image_sha256: image.image_sha256,
                volume_serial_number: image.volume_serial_number,
                file_id: image.file_id,
            }
        }
        _ => ExecutableIdentityClaim::CodeSigned {
            signing_identifier: "com.example.browser".into(),
            unique_code_hash: "a1b2c3".into(),
        },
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
use super::*;

pub fn stage_startup_record(
    home: &Path,
    config: &BrowserConfig,
) -> (PathBuf, BrowserProcessGeneration, u64) {
    let state = Arc::new(LaunchState::durable(home, config, None).unwrap());
    let project = "windows-startup-test";
    let (cleanup, sequence) = stage_finished_process(
        &state,
        state.lifecycle().unwrap(),
        &accepted(project),
        "before-upgrade",
    );
    let profile = cleanup.profile.directory().to_owned();
    let supervisor = cleanup.profile.supervisor;
    let recorded_generation =
        BrowserProcessGeneration::from_windows_filetime(supervisor.pid, supervisor.start_time);
    state
        .with_journal(|journal| {
            assert!(journal
                .windows_has_unsettled_durable_profile(project)
                .unwrap());
            assert_eq!(
                journal.read_attempt(sequence).unwrap().lifecycle,
                LifecycleState::Dispatched
            );
        })
        .unwrap();
    drop(cleanup);
    drop(state);
    (profile, recorded_generation, sequence)
}

pub fn recover_startup_record(
    home: &Path,
    config: BrowserConfig,
    registry: &crate::launch_recovery::LaunchRecoveryRegistry,
    sequence: u64,
    recorded_generation: BrowserProcessGeneration,
    orphan_alive: &mut bool,
) {
    let project = "windows-startup-test";
    let recovered = LaunchState::durable_recovering(home, None, |_, intent, generation| {
        assert_eq!(intent.launch_attempt_id, "before-upgrade");
        assert_eq!(generation, recorded_generation);
        assert!(std::mem::replace(orphan_alive, false));
        true
    });
    let service = ProductionLaunchService::new_publishing(
        config,
        registry,
        DiscoveryRoots::new(None, None, None),
        vec![],
        None,
        recovered,
    );
    let recovered = service.startup.as_ref().unwrap();
    assert!(recovered.pending.is_empty());
    recovered
        .with_journal(|journal| {
            assert!(!journal
                .windows_has_unsettled_durable_profile(project)
                .unwrap());
            let record = journal.read_attempt(sequence).unwrap();
            assert_eq!(record.lifecycle, LifecycleState::Finalized);
            assert!(record.recovery_supplied_terminal);
        })
        .unwrap();
}

pub fn open_missing_startup_root(
    config: BrowserConfig,
    registry: &crate::launch_recovery::LaunchRecoveryRegistry,
) -> crate::browser_launch::BrowserLaunchRecoveryFailure {
    let service = ProductionLaunchService::open_durable_at(
        config,
        registry,
        DiscoveryRoots::new(None, None, None),
        vec![],
        None,
    );
    service
        .startup
        .err()
        .expect("missing data home must fail recovery")
}
