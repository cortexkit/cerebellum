use super::discovery::DiscoveryRoots;
use crate::browser_launch::{DurableLaunchJournal, LAUNCH_JOURNAL_FILE_NAME};
use crate::browser_launch_service::launch_journal_config;
use cerebellum_core::{identity::AcceptedBindFacts, journal::FilesystemJournalStorage};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};
use subc_protocol::{BindIdentity, RouteTarget};

pub(super) struct TestHome(pub(super) PathBuf);

impl TestHome {
    pub(super) fn new() -> Self {
        let mut nonce = [0; 8];
        getrandom::getrandom(&mut nonce).unwrap();
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ck-live-{:016x}", u64::from_le_bytes(nonce)));
        cerebellum_core::private_fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestHome {
    fn drop(&mut self) {
        let Err(error) = fs::remove_dir_all(&self.0) else {
            return;
        };
        if !std::thread::panicking() {
            panic!(
                "could not remove Windows browser fixture {}: {error}\n{}",
                self.0.display(),
                super::cleanup_diagnostics::report(&self.0),
            );
        }
    }
}

fn open_journal(home: &Path) -> DurableLaunchJournal<FilesystemJournalStorage> {
    let path = home
        .join("cortexkit/cerebellum/journal")
        .join(LAUNCH_JOURNAL_FILE_NAME);
    DurableLaunchJournal::open(launch_journal_config(), FilesystemJournalStorage::new(path))
        .unwrap()
}

#[derive(Clone, Copy, Debug)]
enum RecoveryCut {
    BeforeIntent,
    IntentOnly,
    PartialAttachment,
    UnreadableJournal,
    CurrentHolder,
}

fn plant_registry_attachment(home: &Path, facts: &AcceptedBindFacts, cut: RecoveryCut) -> PathBuf {
    use crate::browser_launch::{
        AttestedLaunchRequest, BrowserProcessGeneration, LaunchGenerationRecord, LaunchJournalPort,
        LaunchProfile, LaunchProfileIdentity, LaunchRouteIdentity, PreSpawnIdentityVerification,
        ProfileBoundLaunch, VerifiedExecutableIdentity, WindowsLaunchJournalInput,
    };
    use crate::profile::{DispatchCommitmentToken, InvocationToken, JournalReservationHandle};
    use crate::profile_custody::{
        current_supervisor_generation, FilesystemProfileCustodyJournal, KernelSupervisorLiveness,
        ProfileCustodyKey, ProfileCustodyLocks, SupervisorGeneration,
    };

    let current = current_supervisor_generation().unwrap();
    let owner = if matches!(cut, RecoveryCut::CurrentHolder) {
        current
    } else {
        // Same PID but a different FILETIME is positive evidence that the
        // recorded generation is gone. No fixture process needs to be signaled.
        SupervisorGeneration::from_windows_filetime(current.pid, current.start_time + 1)
    };
    let mut lifecycle = super::data_root::open_at_data_home(home).unwrap().unwrap();
    let root = lifecycle.registry().root().canonical_path().to_owned();
    let custody =
        FilesystemProfileCustodyJournal::open(root.join(".ck-browser-profile-custody")).unwrap();
    let mut locks =
        ProfileCustodyLocks::open(&root, owner, custody, KernelSupervisorLiveness).unwrap();
    let invocation = InvocationToken::from_trusted_invocation("fixture-invocation");
    let reservation =
        JournalReservationHandle::from_recorded_reservation(&invocation, "fixture-reservation");
    let commitment = DispatchCommitmentToken::from_durable_commitment(
        &invocation,
        &reservation,
        "fixture-commitment",
    );
    let context = crate::browser_launch_shared::stamped_context(facts).unwrap();
    let mut binding = ProfileBoundLaunch::new(&mut lifecycle, &mut locks);
    let prepared = binding
        .acquire_and_prepare(
            ProfileCustodyKey::durable(context.agent_project_id()),
            &invocation,
            &reservation,
            &context,
        )
        .unwrap();
    let opened = binding
        .launch_windows_prepared(prepared, &commitment, "prior-attempt")
        .unwrap();
    let directory = opened.profile_directory().to_owned();
    if matches!(
        cut,
        RecoveryCut::IntentOnly | RecoveryCut::PartialAttachment | RecoveryCut::UnreadableJournal
    ) {
        let path = home
            .join("cortexkit/cerebellum/journal")
            .join(LAUNCH_JOURNAL_FILE_NAME);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut journal = DurableLaunchJournal::open(
            launch_journal_config(),
            FilesystemJournalStorage::prepare(&path).unwrap(),
        )
        .unwrap();
        let request = AttestedLaunchRequest {
            launch_attempt_id: "prior-attempt".into(),
            holder_id: opened.holder_id().as_str().to_owned(),
            route: LaunchRouteIdentity {
                principal: "fixture".into(),
                conversation_key: context.conversation_key().into(),
                agent_project_id: context.agent_project_id().into(),
                session_kind: facts.identity.session_kind,
            },
            profile: LaunchProfileIdentity {
                canonical_profile_path: Vec::new(),
                disposition: LaunchProfile::Registry(facts.identity.profile_disposition),
                profile_uuid: lifecycle
                    .current_open(context.conversation_key())
                    .profile_uuid
                    .unwrap(),
            },
            executable: home.join("never-started.exe"),
            arguments: Vec::new(),
            environment: Vec::new(),
            verified_executable_identity: VerifiedExecutableIdentity::ImageDigest {
                sha256: "0".repeat(64),
            },
            pre_spawn_identity_verification: PreSpawnIdentityVerification::Established,
            windows_journal: Some(WindowsLaunchJournalInput {
                supervisor: owner,
                canonical_profile_path: directory.clone(),
                command_line: "never-started.exe".encode_utf16().collect(),
            }),
        };
        let intent = request.durable_intent();
        let mut handle = journal.record_intent(&intent).unwrap();
        if matches!(cut, RecoveryCut::PartialAttachment) {
            journal
                .record_generation(
                    &mut handle,
                    &LaunchGenerationRecord {
                        intent,
                        process_generation: BrowserProcessGeneration::from_windows_filetime(
                            current.pid,
                            current.start_time + 2,
                        ),
                    },
                )
                .unwrap();
        }
        if matches!(cut, RecoveryCut::UnreadableJournal) {
            drop(journal);
            fs::write(path, b"unreadable launch journal").unwrap();
        }
    }
    directory
}

fn recovery_facts() -> AcceptedBindFacts {
    let identity = BindIdentity::new("windows-fixture", "old-owner-route");
    AcceptedBindFacts::from_bind(
        &identity,
        Some(subc_protocol::Principal::Reserved {
            module_id: cerebellum_core::principal::SESSION_CALLER_MODULE_ID.into(),
        }),
        Some(
            &json!({ "agentProjectId":"fixture-project", "sessionKind":"primary", "effectiveCapabilityScope":["*"] }),
        ),
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
}

#[test]
fn windows_attachment_recovery_uses_only_a_complete_pre_intent_or_settled_launch() {
    use crate::browser_launch_service::ProductionLaunchService;
    let facts = recovery_facts();
    for cut in [
        RecoveryCut::BeforeIntent,
        RecoveryCut::IntentOnly,
        RecoveryCut::PartialAttachment,
        RecoveryCut::UnreadableJournal,
        RecoveryCut::CurrentHolder,
    ] {
        let home = TestHome::new();
        let directory = plant_registry_attachment(&home.0, &facts, cut);
        let registry = home
            .0
            .join("cortexkit/cerebellum/browser/.ck-browser-profile-registry-v1.json");
        let before = fs::read(&registry).unwrap();
        let service = ProductionLaunchService::open_test_root(
            crate::browser_config::short_test_browser_config(),
            &home.0,
            DiscoveryRoots::new(None, None, None),
            Vec::new(),
        );
        match cut {
            RecoveryCut::BeforeIntent | RecoveryCut::IntentOnly => {
                let service = service.unwrap();
                assert!(service.pending_recovery().is_empty());
                assert_eq!(
                    service
                        .take_and_return_profile_custody(&facts, "second-owner")
                        .unwrap(),
                    directory,
                    "{cut:?}"
                );
                assert_ne!(fs::read(&registry).unwrap(), before, "{cut:?}");
                if matches!(cut, RecoveryCut::IntentOnly) {
                    let audit = open_journal(&home.0).read_attempt(1).unwrap();
                    assert!(audit.terminal_kind.is_some());
                    assert!(audit.attachment_slots.iter().any(|slot| {
                        serde_json::from_slice::<Value>(&slot.opaque_bytes)
                            .is_ok_and(|record| record["basis"] == "never_resumed_holder_gone")
                    }));
                }
            }
            RecoveryCut::PartialAttachment | RecoveryCut::CurrentHolder => {
                let service = service.unwrap();
                assert!(
                    service
                        .take_and_return_profile_custody(&facts, "second-owner")
                        .is_err(),
                    "{cut:?}"
                );
                assert_eq!(fs::read(&registry).unwrap(), before, "{cut:?}");
            }
            RecoveryCut::UnreadableJournal => {
                assert!(service.is_err());
                assert_eq!(fs::read(&registry).unwrap(), before, "{cut:?}");
            }
        }
    }
}
