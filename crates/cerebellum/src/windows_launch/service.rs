//! Windows launch service construction and startup recovery.

use std::ffi::OsString;
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use cerebellum_core::identity::AcceptedBindFacts;
use cerebellum_core::journal::{FilesystemJournalStorage, InMemoryJournalStorage};
use cerebellum_windows::spawn::LaunchEnvironment;
use serde_json::{json, Value};

use crate::browser_config::BrowserConfig;
use crate::browser_launch::{
    windows_recovery::{open_windows_startup, open_windows_startup_with_control, WindowsStartup},
    BrowserLaunchRecoveryFailure as RecoveryFailure, DurableLaunchJournal,
    OrphanProfileCustodyFailure, PlatformLaunchError, LAUNCH_JOURNAL_FILE_NAME,
};
use crate::browser_launch_readiness::{
    AttestedReadinessError, FailedLaunchRollback, HandshakeClock, ReadyAttestedBrowser,
};
use crate::browser_session::{BrowserSessionLauncher, LaunchedBrowser, SessionCleanup};
use crate::cdp::WindowsCdpPipe;
use crate::launch_recovery::LaunchRecoveryRegistry;
use crate::profile::HeldManagedRoot;
use crate::windows_launch::{
    data_root,
    discovery::{DiscoveryRoots, PreparedExecutable},
    launcher::{PreparedWindowsLaunch, ProfileLaunchInput},
    recovery::{
        prove_orphan_gone, release_exact, CustodyLocks, WindowsOrphanProcessControl,
        WindowsRecoveryClear,
    },
    teardown::{LiveProcess, Released},
};
use crate::{JournalPersistence, PlaneJournalStorage};

pub use crate::browser_launch_shared::{browser_launch_arguments, launch_journal_config};

type Startup = WindowsStartup<PlaneJournalStorage>;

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
                .and_then(|home| recover_at_data_home(&home, &config)),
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
        registry.publish(Arc::new(WindowsRecoveryClear {
            pending: self
                .startup
                .as_ref()
                .map_or_else(|_| Vec::new(), |startup| startup.pending.clone()),
            configured_executable: self.config.executable_path.clone(),
        }));
    }

    #[cfg(test)]
    pub(crate) fn open_test_root(
        config: BrowserConfig,
        home: &Path,
        roots: DiscoveryRoots,
        environment: Vec<(OsString, OsString)>,
    ) -> Result<Self, RecoveryFailure> {
        let startup = recover_at_data_home(home, &config)?;
        Ok(Self {
            startup: Ok(startup),
            config,
            roots,
            environment,
        })
    }

    #[cfg(test)]
    pub(crate) fn pending_recovery(&self) -> &[crate::browser_launch::AuthorizedLaunchIntent] {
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

    #[allow(
        dead_code,
        reason = "public Windows launch does not yet acquire a profile or hand off a session"
    )]
    pub(crate) fn launch_prepared(
        &self,
        prepared: PreparedWindowsLaunch,
        journal: &mut impl crate::browser_launch::LaunchJournalPort,
        clock: &mut impl HandshakeClock,
        rollback: &mut impl FailedLaunchRollback,
    ) -> Result<ReadyAttestedBrowser<Released, WindowsCdpPipe>, AttestedReadinessError> {
        let deadline_ms = NonZeroU64::new(self.config.launch_handshake_deadline_ms.max(1)).unwrap();
        prepared.launch_to_readiness(journal, deadline_ms, clock, rollback)
    }

    #[allow(
        dead_code,
        reason = "public Windows launch does not yet hand off a session"
    )]
    pub(crate) fn live_session(
        ready: ReadyAttestedBrowser<Released, WindowsCdpPipe>,
        cleanup: Box<dyn SessionCleanup>,
    ) -> LaunchedBrowser {
        LaunchedBrowser {
            executable_identity_checkpoints: ready.attestation.executable_identity_checkpoints,
            process: Box::new(LiveProcess::new(ready)),
            cleanup,
        }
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

fn recover_at_data_home(home: &Path, config: &BrowserConfig) -> Result<Startup, RecoveryFailure> {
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
    let mut control = WindowsOrphanProcessControl {
        reap_deadline: Duration::from_millis(config.browser_exit_observation_deadline_ms),
    };
    open_windows_startup_with_control(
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
        |locks, intent, generation| prove_orphan_gone(locks, intent, generation, &mut control),
    )
    .and_then(|startup| startup.ok_or(RecoveryFailure::JournalOpen))
}
