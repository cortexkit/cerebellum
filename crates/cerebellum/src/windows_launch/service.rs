//! Windows launch service construction and startup recovery.

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cerebellum_core::identity::{AcceptedBindFacts, ProfileDisposition};
use cerebellum_core::journal::{FilesystemJournalStorage, InMemoryJournalStorage};
use cerebellum_windows::spawn::LaunchEnvironment;
use serde_json::{json, Value};

use crate::browser_config::BrowserConfig;
use crate::browser_launch::{
    windows_recovery::{open_windows_startup, WindowsStartup},
    AuthorizedLaunchIntent, BrowserLaunchRecoveryFailure as RecoveryFailure, DurableLaunchJournal,
    LaunchProfile, OrphanProfileCustodyFailure, PlatformLaunchError, LAUNCH_JOURNAL_FILE_NAME,
};
use crate::browser_session::{BrowserSessionLauncher, LaunchedBrowser};
use crate::launch_recovery::{
    ClearFailure, ClearPreview, ClearRefusal, LaunchRecoveryClearer, LaunchRecoveryRegistry,
};
use crate::profile::HeldManagedRoot;
use crate::profile_custody::{
    FilesystemProfileCustodyJournal, KernelSupervisorLiveness, ProfileCustodyKey,
    ProfileCustodyLocks,
};
use crate::windows_launch::{
    data_root,
    discovery::{DiscoveryRoots, PreparedExecutable},
    launcher::{PreparedWindowsLaunch, ProfileLaunchInput},
};
use crate::{JournalPersistence, PlaneJournalStorage};

pub use crate::browser_launch_shared::{browser_launch_arguments, launch_journal_config};

type Startup = WindowsStartup<PlaneJournalStorage>;
type CustodyLocks = ProfileCustodyLocks<FilesystemProfileCustodyJournal, KernelSupervisorLiveness>;

#[cfg(test)]
thread_local! {
    pub(crate) static DISCOVERY_ATTEMPTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static STARTUP_RECOVERIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub struct ProductionLaunchService {
    startup: Result<Startup, RecoveryFailure>,
    // Launch inputs are read once; construction does not inspect discovery roots or images.
    config: BrowserConfig,
    roots: DiscoveryRoots,
    environment: Vec<(OsString, OsString)>,
}

impl ProductionLaunchService {
    pub fn open_publishing(
        config: BrowserConfig,
        persistence: JournalPersistence,
        registry: &LaunchRecoveryRegistry,
    ) -> Self {
        let startup = match persistence {
            JournalPersistence::Durable => cerebellum_core::platform_dirs::data_home()
                .ok_or(RecoveryFailure::JournalOpen)
                .and_then(|home| recover_at_data_home(&home)),
            JournalPersistence::Isolated => open_windows_startup(
                || {
                    DurableLaunchJournal::open(
                        launch_journal_config(),
                        PlaneJournalStorage::InMemory(InMemoryJournalStorage::new()),
                    )
                },
                || Ok(()),
                |_, _| Err(OrphanProfileCustodyFailure),
            )
            .and_then(|startup| startup.ok_or(RecoveryFailure::JournalOpen)),
        };
        let service = Self {
            startup,
            config,
            roots: DiscoveryRoots::from_environment(),
            environment: std::env::vars_os().collect(),
        };
        service.publish_recovery(registry);
        service
    }

    pub(crate) fn publish_recovery(&self, registry: &LaunchRecoveryRegistry) {
        registry.publish(Arc::new(UnreadableWindowsProcessTable));
    }

    #[cfg(test)]
    pub(crate) fn open_test_root(
        config: BrowserConfig,
        home: &Path,
        roots: DiscoveryRoots,
        environment: Vec<(OsString, OsString)>,
    ) -> Result<Self, RecoveryFailure> {
        let startup = recover_at_data_home(home)?;
        Ok(Self {
            startup: Ok(startup),
            config,
            roots,
            environment,
        })
    }

    #[cfg(test)]
    pub(crate) fn pending_recovery(&self) -> &[AuthorizedLaunchIntent] {
        &self
            .startup
            .as_ref()
            .expect("fixture recovery succeeded")
            .pending
    }

    #[allow(
        dead_code,
        reason = "the live path needs bounded CDP before it can prepare Chrome"
    )]
    pub(crate) fn prepare_executable(
        &self,
    ) -> Result<PreparedExecutable, crate::windows_launch::discovery::DiscoveryError> {
        #[cfg(test)]
        DISCOVERY_ATTEMPTS.with(|count| count.set(count.get() + 1));
        self.roots.prepare(&self.config)
    }

    #[allow(
        dead_code,
        reason = "the live path needs bounded CDP before it can hold a profile"
    )]
    pub(crate) fn prepare_barred(
        &self,
        executable: PreparedExecutable,
        input: ProfileLaunchInput,
    ) -> Result<PreparedWindowsLaunch, PlatformLaunchError> {
        let environment = LaunchEnvironment::from_source(self.environment.iter().cloned())
            .map_err(|_| PlatformLaunchError::Spawn)?;
        PreparedWindowsLaunch::prepare(executable, input, environment)
    }
}

impl BrowserSessionLauncher for ProductionLaunchService {
    fn launch(
        &self,
        _accepted: &AcceptedBindFacts,
        _browser_session_id: &str,
    ) -> Result<LaunchedBrowser, Value> {
        if self.startup.is_err() {
            return Err(json!({
                "outcome": "internal_failure",
                "stage": "startup_recovery",
                "reason_code": "browser_launch_recovery_failed",
            }));
        }
        // Do not prepare a profile or child until the session can own deadline-bounded CDP I/O.
        Err(PlatformLaunchError::ProcessControl.refusal())
    }
}

struct UnreadableWindowsProcessTable;

impl LaunchRecoveryClearer for UnreadableWindowsProcessTable {
    fn preview(
        &self,
        _agent_project_id: &str,
        _sequence: Option<u64>,
    ) -> Result<ClearPreview, ClearRefusal> {
        Err(ClearRefusal::ProcessTableUnreadable)
    }

    fn clear(&self, _preview: &ClearPreview, _ask_id: &str) -> Result<(), ClearFailure> {
        Err(ClearFailure::Refused(ClearRefusal::ProcessTableUnreadable))
    }
}

fn recover_at_data_home(home: &Path) -> Result<Startup, RecoveryFailure> {
    #[cfg(test)]
    STARTUP_RECOVERIES.with(|count| count.set(count.get() + 1));
    let lifecycle = data_root::open_at_data_home(home)
        .ok()
        .flatten()
        .ok_or(RecoveryFailure::JournalOpen)?;
    let profile_root = lifecycle.registry().root().canonical_path();
    // Serialize the fresh journal read and its writeback across module processes.
    // A future launch writer must take this same guard before opening its snapshot.
    let guard = cerebellum_core::private_fs::open_lock(&profile_root.join("launch-journal.lock"))
        .map_err(|_| RecoveryFailure::JournalOpen)?;
    guard.lock().map_err(|_| RecoveryFailure::JournalOpen)?;
    let journal_dir = home.join("cortexkit").join("cerebellum").join("journal");
    let journal_dir = HeldManagedRoot::open_windows(&journal_dir, true)
        .map_err(|_| RecoveryFailure::JournalOpen)?;
    let journal_path = journal_dir.canonical_path().join(LAUNCH_JOURNAL_FILE_NAME);
    open_windows_startup(
        || {
            let storage = FilesystemJournalStorage::prepare(journal_path)
                .map_err(cerebellum_core::journal::BindingError::Storage)?;
            DurableLaunchJournal::open(
                launch_journal_config(),
                PlaneJournalStorage::Filesystem(storage),
            )
        },
        || CustodyLocks::open_filesystem(profile_root).map_err(|_| RecoveryFailure::JournalOpen),
        release_exact,
    )
    .and_then(|startup| startup.ok_or(RecoveryFailure::JournalOpen))
}

fn release_exact(
    locks: &mut CustodyLocks,
    intent: &AuthorizedLaunchIntent,
) -> Result<(), OrphanProfileCustodyFailure> {
    let key = match intent.profile.disposition {
        LaunchProfile::Registry(ProfileDisposition::Durable) => {
            ProfileCustodyKey::durable(&intent.route.agent_project_id)
        }
        LaunchProfile::Registry(ProfileDisposition::Disposable) => {
            ProfileCustodyKey::disposable_route(
                &intent.route.agent_project_id,
                &intent.route.conversation_key,
                &intent.launch_attempt_id,
            )
        }
        _ => return Err(OrphanProfileCustodyFailure),
    };
    let supervisor = intent
        .supervisor_generation
        .ok_or(OrphanProfileCustodyFailure)?;
    let (pairs, remainder) = intent.profile.canonical_profile_path.as_chunks::<2>();
    if pairs.is_empty() || !remainder.is_empty() {
        return Err(OrphanProfileCustodyFailure);
    }
    let units = pairs
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect::<Vec<_>>();
    let path = PathBuf::from(OsString::from_wide(&units));
    let forms = cerebellum_windows::identity::checked_path_forms(path.as_os_str())
        .map_err(|_| OrphanProfileCustodyFailure)?;
    if OsStr::new(forms.stored()) != path.as_os_str() {
        return Err(OrphanProfileCustodyFailure);
    }
    locks
        .release_recovered_windows(&key, &intent.holder_id, supervisor, &path)
        .map_err(|_| OrphanProfileCustodyFailure)
}
