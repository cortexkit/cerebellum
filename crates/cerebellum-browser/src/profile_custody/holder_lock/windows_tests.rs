use super::*;
#[cfg(windows_agent_browser_reviewed)]
use crate::browser_launch::{DurableLaunchJournal, WindowsRecoveryBasis};
#[cfg(windows_agent_browser_reviewed)]
use cerebellum_core::journal::{BindingError, InMemoryJournalStorage, JournalConfig};
use std::sync::atomic::{AtomicU64, Ordering};

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "ck-profile-lock-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn windows_holder_publication_reconciles_both_ambiguous_renames() {
    let fixture = Scratch::new();
    let mut locks = ProfileCustodyLocks::open_filesystem(&fixture.0).unwrap();
    let holder = locks.mint_holder().unwrap();
    let key = ProfileCustodyKey::durable("profile");
    let destination = locks.root.join(key.filename());
    FAIL_AFTER_PUBLICATION.set(true);
    let ProfileCustodyAcquisition::Acquired(mut claim) =
        locks.acquire(key.clone(), holder.clone()).unwrap()
    else {
        panic!("publication despite error must grant the exact holder once");
    };
    assert_eq!(read_record(&destination).unwrap().holder_id, holder);
    let candidate = ProfileCustodyLockRecord::new(locks.mint_holder().unwrap(), locks.supervisor);
    assert!(install_record(&locks.root, &destination, &candidate).is_err());
    assert_eq!(read_record(&destination).unwrap().holder_id, holder);

    FAIL_AFTER_PUBLICATION.set(true);
    locks
        .bind_profile_directory(&mut claim, &fixture.0)
        .unwrap();
    locks.verify_exact_holder(&claim).unwrap();
    assert_eq!(
        read_record(&destination).unwrap().profile_directory,
        claim.profile_directory
    );

    let mut second = ProfileCustodyLocks::open_filesystem(&fixture.0).unwrap();
    assert!(
        matches!(second.acquire(key, candidate.holder_id), Ok(ProfileCustodyAcquisition::ProfileBusy { holder_id }) if holder_id == holder)
    );
    assert_eq!(
        locks.release_exact(&claim).unwrap(),
        ProfileCustodyRelease::Released
    );
}

#[cfg(windows_agent_browser_reviewed)]
#[test]
fn windows_custody_pre_intent_stale_break_requires_readable_journal_and_records_basis() {
    let fixture = Scratch::new();
    let mut current = ProfileCustodyLocks::open_filesystem(&fixture.0).unwrap();
    let real = current.supervisor;
    let fake = SupervisorGeneration::from_windows_filetime(real.pid, real.start_time + 1);
    let key = ProfileCustodyKey::durable("profile");
    let previous_holder = current.mint_holder().unwrap();
    let replacement = current.mint_holder().unwrap();
    let destination = current.root.join(key.filename());
    let prior_record = ProfileCustodyLockRecord::new(previous_holder, fake);
    install_record(&current.root, &destination, &prior_record).unwrap();
    assert!(matches!(
        current.acquire(key.clone(), replacement.clone()),
        Err(ProfileCustodyLockError::SupervisorLivenessUnavailable)
    ));
    let unreadable = || -> Result<DurableLaunchJournal<InMemoryJournalStorage>, BindingError> {
        Err(BindingError::Storage(
            cerebellum_core::journal::StorageError::LockPoisoned {
                binding: "fixture read".into(),
            },
        ))
    };
    assert!(matches!(
        current.acquire_windows(key.clone(), replacement.clone(), unreadable),
        Err(ProfileCustodyLockError::SupervisorLivenessUnavailable)
    ));
    assert_eq!(read_record(&destination).unwrap(), prior_record);
    let open_empty = || {
        DurableLaunchJournal::open(
            JournalConfig {
                journal_retention_bytes: 1024 * 1024,
                journal_finished_history_bytes: 1024 * 1024,
                journal_max_entry_bytes: 64 * 1024,
            },
            InMemoryJournalStorage::new(),
        )
    };
    let ProfileCustodyAcquisition::Acquired(claim) = current
        .acquire_windows(key, replacement.clone(), open_empty)
        .unwrap()
    else {
        panic!("absent intent and a distinct creation tick must establish the stale break");
    };
    let installed = read_record(&destination).unwrap();
    assert_eq!(installed.holder_id, replacement);
    assert_eq!(
        installed.stale_break_basis,
        Some(WindowsRecoveryBasis::NoIntentHolderGone)
    );
    assert_eq!(
        current.release_exact(&claim).unwrap(),
        ProfileCustodyRelease::Released
    );
}

#[test]
fn windows_dead_holder_gives_way_only_when_the_profile_is_at_rest() {
    let fixture = Scratch::new();
    let mut current = ProfileCustodyLocks::open_filesystem(&fixture.0).unwrap();
    let live = current.supervisor;
    let dead = SupervisorGeneration::from_windows_filetime(live.pid, live.start_time - 1);
    let key = ProfileCustodyKey::durable("profile");
    let destination = current.root.join(key.filename());
    let next = current.mint_holder().unwrap();
    let previous = current.mint_holder().unwrap();
    let left_behind = ProfileCustodyLockRecord::new(previous, dead);
    install_record(&current.root, &destination, &left_behind).unwrap();

    assert!(matches!(
        current.acquire_windows_at_rest(key.clone(), next.clone(), || false),
        Err(ProfileCustodyLockError::SupervisorLivenessUnavailable)
    ));
    assert_eq!(read_record(&destination).unwrap(), left_behind);

    let ProfileCustodyAcquisition::Acquired(claim) = current
        .acquire_windows_at_rest(key.clone(), next.clone(), || true)
        .unwrap()
    else {
        panic!("the dead holder kept the profile");
    };
    // The one who took over lives, and a profile at rest doesn't change that.
    let another = current.mint_holder().unwrap();
    assert!(matches!(
        current.acquire_windows_at_rest(key, another, || true),
        Ok(ProfileCustodyAcquisition::ProfileBusy { holder_id }) if holder_id == next
    ));
    assert_eq!(
        current.release_exact(&claim).unwrap(),
        ProfileCustodyRelease::Released
    );
}

#[cfg(windows_agent_browser_reviewed)]
mod recovery_release {
    use super::*;
    use std::cell::Cell;

    struct Liveness {
        reads: Cell<usize>,
        values: [SupervisorLiveness; 2],
    }

    impl SupervisorLivenessProbe for Liveness {
        fn observe(&self, _generation: SupervisorGeneration) -> SupervisorLiveness {
            let index = self.reads.get();
            self.reads.set(index + 1);
            self.values[index.min(1)]
        }
    }

    fn exercise(
        values: [SupervisorLiveness; 2],
        change_generation: bool,
        change_path: bool,
    ) -> Result<(), ProfileCustodyLockError> {
        let fixture = Scratch::new();
        let path = fixture.0.canonicalize().unwrap();
        let supervisor = SupervisorGeneration::from_windows_filetime(100, 10);
        let journal = FilesystemProfileCustodyJournal::open(path.join(LOCK_DIRECTORY)).unwrap();
        let mut locks = ProfileCustodyLocks::open(
            &path,
            SupervisorGeneration::from_windows_filetime(101, 10),
            journal,
            Liveness {
                reads: Cell::new(0),
                values,
            },
        )
        .unwrap();
        let key = ProfileCustodyKey::durable("profile");
        let holder = locks.mint_holder().unwrap();
        let mut record = ProfileCustodyLockRecord::new(holder.clone(), supervisor);
        record.profile_directory = Some(path.clone());
        let destination = locks.root.join(key.filename());
        install_record(&locks.root, &destination, &record).unwrap();
        let original = fs::read(&destination).unwrap();
        let expected_supervisor = if change_generation {
            SupervisorGeneration::from_windows_filetime(100, 11)
        } else {
            supervisor
        };
        let expected_path = if change_path {
            path.join("other")
        } else {
            path
        };
        let result = locks.release_recovered_windows(
            &key,
            holder.as_str(),
            expected_supervisor,
            &expected_path,
        );
        if result.is_err() {
            assert_eq!(fs::read(&destination).unwrap(), original);
        } else {
            assert!(!destination.exists());
            locks
                .release_recovered_windows(
                    &key,
                    holder.as_str(),
                    expected_supervisor,
                    &expected_path,
                )
                .unwrap();
        }
        result
    }

    use SupervisorLiveness::{Live, NotLive};

    #[test]
    fn windows_recovery_release_refuses_live_holder() {
        assert!(matches!(
            exercise([Live, NotLive], false, false),
            Err(ProfileCustodyLockError::SupervisorLivenessUnavailable)
        ));
    }

    #[test]
    fn windows_recovery_release_refuses_generation_mismatch() {
        assert!(matches!(
            exercise([NotLive, NotLive], true, false),
            Err(ProfileCustodyLockError::HolderMismatch)
        ));
    }

    #[test]
    fn windows_recovery_release_refuses_profile_path_mismatch() {
        assert!(matches!(
            exercise([NotLive, NotLive], false, true),
            Err(ProfileCustodyLockError::DirectoryMismatch)
        ));
    }

    #[test]
    fn windows_recovery_release_rechecks_liveness_before_unlink() {
        assert!(matches!(
            exercise([NotLive, Live], false, false),
            Err(ProfileCustodyLockError::SupervisorLivenessUnavailable)
        ));
    }

    #[test]
    fn windows_recovery_release_is_exact_and_idempotent() {
        exercise([NotLive, NotLive], false, false).unwrap();
    }
}
