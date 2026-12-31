use super::*;
use crate::browser_launch::{
    AuthorizedLaunchIntent, LaunchProfileIdentity, LaunchRouteIdentity, VerifiedLaunchVector,
};
use crate::launch_recovery::LaunchRecoveryRegistry;
use crate::profile_custody::{SupervisorGeneration, SupervisorLiveness, SupervisorLivenessProbe};
use cerebellum_core::journal::FilesystemJournalStorage;
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) struct TestRoot(pub(super) PathBuf);

impl TestRoot {
    pub(super) fn new(label: &str) -> Self {
        // The counter keeps two roots made in the same clock tick apart:
        // tests run in parallel, and one removing the other's shared
        // directory on drop fails it with a missing path.
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "cerebellum-orphan-recovery-{label}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("create test root");
        Self(path)
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Copy)]
pub(super) struct NoLiveSupervisor;

impl SupervisorLivenessProbe for NoLiveSupervisor {
    fn observe(&self, _generation: SupervisorGeneration) -> SupervisorLiveness {
        SupervisorLiveness::NotLive
    }
}

pub(super) fn installed_durable_claim(root: &Path) -> AuthorizedLaunchIntent {
    let old_supervisor = SupervisorGeneration {
        pid: u32::MAX,
        start_time: 17,
        boot_id: None,
    };
    let journal = FilesystemProfileCustodyJournal::open(root.join(PROFILE_CUSTODY_DIRECTORY))
        .expect("open custody journal");
    let mut locks = ProfileCustodyLocks::open(root, old_supervisor, journal, NoLiveSupervisor)
        .expect("open old custody locks");
    let holder = locks.mint_holder().expect("mint holder");
    let claim = match locks
        .acquire(ProfileCustodyKey::durable("project-1"), holder)
        .expect("acquire old claim")
    {
        ProfileCustodyAcquisition::Acquired(claim) => claim,
        ProfileCustodyAcquisition::ProfileBusy { .. } => panic!("empty root was busy"),
    };
    AuthorizedLaunchIntent {
        format_version: "ck-browser-launch-attestation/v2".to_string(),
        launch_attempt_id: "attempt-1".to_string(),
        holder_id: claim.holder_id().as_str().to_string(),
        route: LaunchRouteIdentity {
            principal: "direct:agent".to_string(),
            conversation_key: "conversation-1".to_string(),
            agent_project_id: "project-1".to_string(),
            session_kind: cerebellum_core::identity::SessionKind::Primary,
        },
        profile: LaunchProfileIdentity {
            profile_uuid: "profile-1".to_string(),
            canonical_profile_path: path_bytes(&root.join("profiles/profile-1")),
            disposition: crate::browser_launch::LaunchProfile::Registry(
                ProfileDisposition::Durable,
            ),
        },
        verified_executable_identity:
            crate::browser_launch::VerifiedExecutableIdentity::CodeSignedFile {
                signing_identifier: "com.example.browser".to_string(),
                slice_code_hashes: std::collections::BTreeSet::from(["abc123".to_string()]),
            },
        launch_vector: VerifiedLaunchVector {
            executable: b"/Applications/Browser".to_vec(),
            arguments: Vec::new(),
            environment: Vec::new(),
        },
    }
}

pub(super) fn lock_count(root: &Path) -> usize {
    std::fs::read_dir(root.join(PROFILE_CUSTODY_DIRECTORY))
        .expect("read custody directory")
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.len() == 69 && name.ends_with(".lock"))
        })
        .count()
}

pub(super) fn dispatched_launch_journal(
    intent: &AuthorizedLaunchIntent,
) -> cerebellum_core::journal::InMemoryJournalStorage {
    use crate::browser_launch::{
        ExecutableIdentityChain, ExecutableIdentityCheckpoints, ExecutableIdentityClaim,
        ExecutableIdentityRecord, LaunchGenerationRecord, LaunchJournalPort,
    };
    let storage = cerebellum_core::journal::InMemoryJournalStorage::new();
    let mut journal = DurableLaunchJournal::open(launch_journal_config(), storage.clone())
        .expect("open launch journal");
    let mut handle = journal.record_intent(intent).expect("record intent");
    let generation = LaunchGenerationRecord {
        intent: intent.clone(),
        process_generation: BrowserProcessGeneration {
            pid: 4242,
            start_time_micros: ORPHAN_START_TIME,
            boot_id: None,
        },
    };
    journal
        .record_generation(&mut handle, &generation)
        .expect("record generation");
    let claim = ExecutableIdentityClaim::CodeSigned {
        signing_identifier: "com.example.browser".to_string(),
        unique_code_hash: "abc123".to_string(),
    };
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
        .expect("commit attestation");
    storage
}

pub(super) const ORPHAN_START_TIME: u64 = 7;

pub fn open_bad_launch_journal(
    config: BrowserConfig,
    registry: &LaunchRecoveryRegistry,
) -> Result<(), Value> {
    let invalid_journal = TestRoot::new("journal-is-a-directory");
    {
        let service = ProductionLaunchService::open_publishing_with_journal(
            config,
            JournalPersistence::Isolated,
            registry,
            || {
                DurableLaunchJournal::open(
                    launch_journal_config(),
                    PlaneJournalStorage::Filesystem(FilesystemJournalStorage::new(
                        &invalid_journal.0,
                    )),
                )
            },
        );
        assert_eq!(
            service.startup_failure,
            Some(BrowserLaunchRecoveryFailure::JournalOpen)
        );
        service.require_recovered_startup()
    }
}

pub fn recover_recorded_orphan(
    config: BrowserConfig,
    registry: &LaunchRecoveryRegistry,
    reaped: &mut bool,
) {
    struct TrackReap<'a>(&'a mut bool);
    impl OrphanBrowserProcessControl for TrackReap<'_> {
        fn observed_start_time_micros(
            &mut self,
            pid: u32,
        ) -> Result<Option<u64>, OrphanProcessControlFailure> {
            assert_eq!(pid, 4242);
            Ok(Some(ORPHAN_START_TIME))
        }
        fn terminate_and_reap(
            &mut self,
            generation: BrowserProcessGeneration,
        ) -> Result<(), OrphanProcessControlFailure> {
            assert_eq!(
                (generation.pid, generation.start_time_micros),
                (4242, ORPHAN_START_TIME)
            );
            *self.0 = true;
            Ok(())
        }
    }
    let service = ProductionLaunchService::open_with_recovery(
        config,
        ProfileStateRoot::for_persistence(JournalPersistence::Isolated),
        |_, root| {
            let path = root.resolve().unwrap();
            let intent = installed_durable_claim(&path);
            let storage = dispatched_launch_journal(&intent);
            let mut journal = DurableLaunchJournal::open(
                launch_journal_config(),
                PlaneJournalStorage::InMemory(storage),
            )
            .unwrap();
            let (failure, retained) =
                recover_and_retain(&mut journal, &mut TrackReap(reaped), root);
            assert_eq!(failure, None);
            assert!(retained.is_empty());
            assert!(journal.active_launch_record(1).unwrap().is_none());
            assert_eq!(lock_count(&path), 0);
            (Some(journal), failure, retained)
        },
    );
    assert!(registry.publish(service.recovery.clone()));
}
