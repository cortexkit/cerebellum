//! Windows writers and startup share one coordination lock. A durable writer
//! reads the journal only after locking, so no process can commit a stale copy.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::Duration,
};

use cerebellum_core::{
    journal::{
        BindingError, FilesystemJournalStorage, InMemoryJournalStorage, PlaneJournalStorage,
    },
    private_fs::open_lock,
};

use crate::{
    browser_config::BrowserConfig,
    browser_launch::{
        windows_recovery::{open_windows_startup, open_windows_startup_with_control},
        AuthorizedLaunchIntent, BrowserLaunchRecoveryFailure as Failure, BrowserProcessGeneration,
        DurableLaunchJournal, LAUNCH_JOURNAL_FILE_NAME,
    },
    browser_launch_shared::launch_journal_config,
    profile::{HeldManagedRoot, ProfileLifecycle},
    windows_launch::{
        data_root,
        recovery::{prove_orphan_gone, release_exact, CustodyLocks, WindowsOrphanProcessControl},
    },
};

pub(super) type Journal = DurableLaunchJournal<PlaneJournalStorage>;

pub(super) struct LaunchState {
    profile_root: HeldManagedRoot,
    journal: JournalStore,
    pub(super) pending: Vec<AuthorizedLaunchIntent>,
    pub(super) stranded_capture_records: usize,
    _scratch: Option<ScratchHome>,
}

enum JournalStore {
    Durable(DurableWriter),
    Isolated(Box<Mutex<Journal>>),
}

struct DurableWriter {
    journal_dir: HeldManagedRoot,
}

impl DurableWriter {
    fn lock(&self, profile_root: &HeldManagedRoot) -> Result<fs::File, Failure> {
        let file = open_lock(&profile_root.canonical_path().join("launch-journal.lock"))
            .map_err(|_| Failure::JournalOpen)?;
        file.lock().map_err(|_| Failure::JournalOpen)?;
        Ok(file)
    }

    fn open(&self) -> Result<Journal, BindingError> {
        let path = self
            .journal_dir
            .canonical_path()
            .join(LAUNCH_JOURNAL_FILE_NAME);
        let storage = FilesystemJournalStorage::prepare(path).map_err(BindingError::Storage)?;
        DurableLaunchJournal::open(
            launch_journal_config(),
            PlaneJournalStorage::Filesystem(storage),
        )
    }
}

impl LaunchState {
    pub(super) fn durable(
        home: &Path,
        config: &BrowserConfig,
        capture_root: Option<&Path>,
    ) -> Result<Self, Failure> {
        let control = WindowsOrphanProcessControl {
            reap_deadline: Duration::from_millis(config.browser_exit_observation_deadline_ms),
        };
        Self::durable_recovering(home, capture_root, |locks, intent, generation| match intent
            .profile
            .disposition
        {
            crate::browser_launch::LaunchProfile::Capture => {
                super::capture::recover_process(capture_root, intent, generation, &control)
            }
            _ => prove_orphan_gone(locks, intent, generation, &control),
        })
    }

    pub(super) fn durable_recovering(
        home: &Path,
        capture_root: Option<&Path>,
        recover_process: impl FnMut(
            &mut CustodyLocks,
            &AuthorizedLaunchIntent,
            BrowserProcessGeneration,
        ) -> bool,
    ) -> Result<Self, Failure> {
        #[cfg(any(test, browser_fixtures))]
        super::STARTUP_RECOVERIES.with(|count| count.set(count.get() + 1));
        let lifecycle =
            data_root::open_for_startup_recovery(home).map_err(|_| Failure::JournalOpen)?;
        let profile_root = hold_profile_root(&lifecycle)?;
        let journal_dir = data_root::launch_journal_dir(home);
        let writer = DurableWriter {
            journal_dir: HeldManagedRoot::open_windows(&journal_dir, true)
                .map_err(|_| Failure::JournalOpen)?,
        };
        let guard = writer.lock(&profile_root)?;
        let startup = open_windows_startup_with_control(
            || writer.open(),
            || {
                CustodyLocks::open_filesystem(profile_root.canonical_path())
                    .map_err(|_| Failure::JournalOpen)
            },
            |locks, intent| match intent.profile.disposition {
                crate::browser_launch::LaunchProfile::Capture => {
                    super::capture::recover_profile(capture_root, intent)
                }
                _ => release_exact(locks, intent, &lifecycle),
            },
            recover_process,
        )?
        .ok_or(Failure::JournalOpen)?;
        let stranded_capture_records =
            super::capture::count_stranded_records(capture_root, &startup.pending);
        drop(guard);
        Ok(Self {
            profile_root,
            journal: JournalStore::Durable(writer),
            pending: startup.pending,
            stranded_capture_records,
            _scratch: None,
        })
    }

    pub(super) fn isolated() -> Result<Self, Failure> {
        let scratch = ScratchHome::create()?;
        let (profile_root, _) = open_profile_root(&scratch.path)?;
        let startup = open_windows_startup(
            || {
                DurableLaunchJournal::open(
                    launch_journal_config(),
                    PlaneJournalStorage::InMemory(InMemoryJournalStorage::new()),
                )
            },
            || Ok(()),
            |_, _| Err(crate::browser_launch::OrphanProfileCustodyFailure),
        )?
        .ok_or(Failure::JournalOpen)?;
        Ok(Self {
            profile_root,
            journal: JournalStore::Isolated(Box::new(Mutex::new(startup.journal))),
            pending: startup.pending,
            stranded_capture_records: 0,
            _scratch: Some(scratch),
        })
    }

    pub(super) fn lifecycle(&self) -> Result<ProfileLifecycle, Failure> {
        let root = HeldManagedRoot::open_windows(self.profile_root.canonical_path(), false)
            .map_err(|_| Failure::JournalOpen)?;
        data_root::open_profile_root(root).map_err(|_| Failure::JournalOpen)
    }

    pub(super) fn retain_scratch(&self) {
        if let Some(scratch) = &self._scratch {
            scratch.retain.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn with_journal<T>(
        &self,
        use_journal: impl FnOnce(&mut Journal) -> T,
    ) -> Result<T, Failure> {
        match &self.journal {
            JournalStore::Durable(writer) => {
                let _guard = writer.lock(&self.profile_root)?;
                let mut journal = writer.open().map_err(|_| Failure::JournalOpen)?;
                Ok(use_journal(&mut journal))
            }
            JournalStore::Isolated(journal) => {
                let mut journal = journal.lock().map_err(|_| Failure::JournalOpen)?;
                Ok(use_journal(&mut journal))
            }
        }
    }
}

/// Run `read` on the launch journal that belongs to the profiles in `profiles`.
/// No writer changes it meanwhile, in this process or another one.
pub(super) fn with_journal_beside<T>(
    profiles: &Path,
    read: impl FnOnce(&Journal) -> T,
) -> Result<T, Failure> {
    let journal_dir = profiles
        .parent()
        .ok_or(Failure::JournalOpen)?
        .join("journal");
    let open =
        |path: &Path| HeldManagedRoot::open_windows(path, false).map_err(|_| Failure::JournalOpen);
    let profile_root = open(profiles)?;
    let writer = DurableWriter {
        journal_dir: open(&journal_dir)?,
    };
    let _guard = writer.lock(&profile_root)?;
    let journal = writer.open().map_err(|_| Failure::JournalOpen)?;
    Ok(read(&journal))
}

fn open_profile_root(home: &Path) -> Result<(HeldManagedRoot, ProfileLifecycle), Failure> {
    let lifecycle = data_root::open_at_data_home(home)
        .map_err(|_| Failure::JournalOpen)?
        .ok_or(Failure::JournalOpen)?;
    let held = hold_profile_root(&lifecycle)?;
    Ok((held, lifecycle))
}

fn hold_profile_root(lifecycle: &ProfileLifecycle) -> Result<HeldManagedRoot, Failure> {
    HeldManagedRoot::open_windows(lifecycle.registry().root().canonical_path(), false)
        .map_err(|_| Failure::JournalOpen)
}

struct ScratchHome {
    path: PathBuf,
    retain: AtomicBool,
}

impl ScratchHome {
    fn create() -> Result<Self, Failure> {
        let temp = fs::canonicalize(std::env::temp_dir()).map_err(|_| Failure::JournalOpen)?;
        let path = temp.join(super::live::new_attempt_id().map_err(|_| Failure::JournalOpen)?);
        cerebellum_core::private_fs::create_dir(&path).map_err(|_| Failure::JournalOpen)?;
        Ok(Self {
            path,
            retain: AtomicBool::new(false),
        })
    }
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        if !self.retain.load(Ordering::Relaxed) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}
