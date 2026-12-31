//! Windows launch service construction and startup recovery.

use std::ffi::OsString;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use cerebellum_core::identity::AcceptedBindFacts;
use cerebellum_windows::spawn::LaunchEnvironment;
#[cfg(any(test, browser_fixtures))]
use cerebellum_windows::{spawn::DevToolsProcess, FileIdentity};
use serde_json::{json, Value};

use crate::browser_choice::{
    self,
    attempt::{LaunchAttempt, Refusal},
    BrowserChoice, BrowserProduct,
};
use crate::browser_config::BrowserConfig;
use crate::browser_launch::{BrowserLaunchRecoveryFailure as RecoveryFailure, PlatformLaunchError};
use crate::browser_launch_readiness::{
    AttestedReadinessError, FailedLaunchRollback, HandshakeClock, ReadyAttestedBrowser,
};
use crate::browser_session::{BrowserSessionLauncher, LaunchedBrowser, SessionCleanup};
use crate::cdp::WindowsCdpPipe;
use crate::launch_recovery::LaunchRecoveryRegistry;
use crate::windows_launch::{
    discovery::{DiscoveryRoots, PreparedExecutable},
    launcher::{PreparedWindowsLaunch, ProfileLaunchInput},
    recovery::WindowsRecoveryClear,
    teardown::{LiveProcess, Released},
};
use cerebellum_core::journal::JournalPersistence;

#[path = "capture.rs"]
pub(crate) mod capture;
#[path = "live.rs"]
pub(crate) mod live;
#[path = "profile_guard.rs"]
mod profile_guard;
#[path = "writer.rs"]
mod writer;

pub use crate::browser_launch_shared::{browser_launch_arguments, launch_journal_config};

pub(crate) use live::{reap_unpublished, take_from_holder_without_intent};

static STRANDED_CAPTURE_RECORDS: AtomicUsize = AtomicUsize::new(0);

#[doc(hidden)]
pub fn stranded_capture_records() -> usize {
    STRANDED_CAPTURE_RECORDS.load(Ordering::Relaxed)
}

#[cfg(any(test, browser_fixtures))]
type TestTrace = Mutex<Option<Arc<crate::windows_launch::launch_trace::LaunchTrace>>>;
#[cfg(not(any(test, browser_fixtures)))]
type TestTrace = ();
#[cfg(any(test, browser_fixtures))]
type TestSession = Mutex<Option<bool>>;
#[cfg(not(any(test, browser_fixtures)))]
type TestSession = ();

#[cfg(any(test, browser_fixtures))]
thread_local! {
    pub(crate) static DISCOVERY_ATTEMPTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static STARTUP_RECOVERIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub struct ProductionLaunchService {
    startup: Result<Arc<writer::LaunchState>, RecoveryFailure>,
    pending_profiles: Mutex<Vec<live::ProfileCleanup>>,
    pub(crate) _test_trace: TestTrace,
    pub(super) _test_session_active: TestSession,
    // Launch inputs are read once; construction does not inspect discovery roots or images.
    config: BrowserConfig,
    roots: DiscoveryRoots,
    environment: Vec<(OsString, OsString)>,
    capture_root: Option<PathBuf>,
    #[cfg(any(test, browser_fixtures))]
    block_native_launch: std::sync::atomic::AtomicBool,
}

pub(crate) struct ChosenLaunchService {
    pub(crate) service: Arc<ProductionLaunchService>,
    pub(crate) choice: BrowserChoice,
    #[cfg(any(test, browser_fixtures))]
    pub(crate) hooks: Option<AutomaticHooks>,
}

#[cfg(any(test, browser_fixtures))]
type MapFinalImageId = dyn Fn(&DevToolsProcess, FileIdentity) -> FileIdentity + Send + Sync;

#[cfg(any(test, browser_fixtures))]
#[derive(Clone, Default)]
pub struct AutomaticHooks {
    pub(crate) now: Option<Arc<dyn Fn() -> std::time::Instant + Send + Sync>>,
    pub(crate) before_discovery: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) before_creation: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) before_resume: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) map_final_image_id: Option<Arc<MapFinalImageId>>,
}

pub(crate) struct AutomaticAttempt<'a> {
    product: BrowserProduct,
    pub(crate) policy: LaunchAttempt<'a>,
    #[cfg(any(test, browser_fixtures))]
    pub(crate) hooks: Option<&'a AutomaticHooks>,
}

struct LaunchImage<'a> {
    executable: PreparedExecutable,
    automatic: Option<&'a AutomaticAttempt<'a>>,
}

impl ChosenLaunchService {
    fn attempt<'a>(&'a self, cancelled: &'a dyn Fn() -> bool) -> Option<AutomaticAttempt<'a>> {
        let BrowserChoice::Automatic { product } = &self.choice else {
            return None;
        };
        #[cfg(not(any(test, browser_fixtures)))]
        let policy = LaunchAttempt::new(&self.service.config, cancelled);
        #[cfg(any(test, browser_fixtures))]
        let policy = LaunchAttempt::new(
            &self.service.config,
            cancelled,
            self.hooks.as_ref().and_then(|hooks| hooks.now.as_deref()),
        );
        let attempt = AutomaticAttempt {
            product: product.clone(),
            policy,
            #[cfg(any(test, browser_fixtures))]
            hooks: self.hooks.as_ref(),
        };
        Some(attempt)
    }
}

impl ProductionLaunchService {
    #[cfg(any(test, browser_fixtures))]
    pub(crate) fn set_test_session_active(&self, active: Option<bool>) {
        *self._test_session_active.lock().unwrap() = active;
    }
    pub(super) fn require_launch_session(&self) -> Result<(), Value> {
        #[cfg(not(any(test, browser_fixtures)))]
        {
            crate::windows_session_preflight::require_current_session(&self.environment)
        }
        #[cfg(any(test, browser_fixtures))]
        {
            crate::windows_session_preflight::require_current_session(
                &self.environment,
                *self._test_session_active.lock().unwrap(),
            )
        }
    }

    pub fn open_publishing(
        config: BrowserConfig,
        persistence: JournalPersistence,
        registry: &LaunchRecoveryRegistry,
    ) -> Self {
        let roots = DiscoveryRoots::from_known_folders();
        let environment = std::env::vars_os().collect();
        match persistence {
            JournalPersistence::Durable => Self::open_durable_at(
                config,
                registry,
                roots,
                environment,
                cerebellum_core::platform_dirs::data_home().as_deref(),
            ),
            JournalPersistence::Isolated => Self::new_publishing(
                config,
                registry,
                roots,
                environment,
                None,
                writer::LaunchState::isolated(),
            ),
        }
    }

    fn open_durable_at(
        config: BrowserConfig,
        registry: &LaunchRecoveryRegistry,
        roots: DiscoveryRoots,
        environment: Vec<(OsString, OsString)>,
        data_home: Option<&Path>,
    ) -> Self {
        let capture_root = roots.local_app_data().map(|path| {
            path.join("Temp")
                .join(crate::login_capture::CAPTURE_ROOT_NAME)
        });
        let startup = data_home
            .ok_or(RecoveryFailure::JournalOpen)
            .and_then(|home| writer::LaunchState::durable(home, &config, capture_root.as_deref()));
        Self::new_publishing(config, registry, roots, environment, capture_root, startup)
    }

    fn new_publishing(
        config: BrowserConfig,
        registry: &LaunchRecoveryRegistry,
        roots: DiscoveryRoots,
        environment: Vec<(OsString, OsString)>,
        capture_root: Option<PathBuf>,
        startup: Result<writer::LaunchState, RecoveryFailure>,
    ) -> Self {
        let service = Self {
            startup: startup.map(Arc::new),
            pending_profiles: Mutex::default(),
            _test_trace: TestTrace::default(),
            _test_session_active: TestSession::default(),
            config,
            roots,
            environment,
            capture_root,
            #[cfg(any(test, browser_fixtures))]
            block_native_launch: std::sync::atomic::AtomicBool::new(false),
        };
        service.publish_recovery(registry);
        service
    }

    pub(crate) fn publish_recovery(&self, registry: &LaunchRecoveryRegistry) {
        STRANDED_CAPTURE_RECORDS.store(
            self.startup
                .as_ref()
                .map_or(0, |startup| startup.stranded_capture_records),
            Ordering::Relaxed,
        );
        registry.publish(Arc::new(WindowsRecoveryClear {
            pending: self
                .startup
                .as_ref()
                .map_or_else(|_| Vec::new(), |startup| startup.pending.clone()),
            configured_executable: self.config.executable_path.clone(),
        }));
    }

    #[cfg(any(test, browser_fixtures))]
    pub(crate) fn open_test_root(
        config: BrowserConfig,
        home: &Path,
        roots: DiscoveryRoots,
        environment: Vec<(OsString, OsString)>,
    ) -> Result<Self, RecoveryFailure> {
        // Keep capture fixtures out of the signed-in user's real Temp even
        // when they exercise Chrome's real launch environment.
        let capture_root = Some(home.join(crate::login_capture::CAPTURE_ROOT_NAME));
        let startup = writer::LaunchState::durable(home, &config, capture_root.as_deref())?;
        Ok(Self {
            startup: Ok(Arc::new(startup)),
            pending_profiles: Mutex::default(),
            _test_trace: TestTrace::default(),
            _test_session_active: TestSession::default(),
            config,
            roots,
            environment,
            capture_root,
            block_native_launch: std::sync::atomic::AtomicBool::new(false),
        })
    }

    #[cfg(any(test, browser_fixtures))]
    pub(crate) fn block_native_launch(&self) {
        self.block_native_launch.store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn pending_recovery(&self) -> &[crate::browser_launch::AuthorizedLaunchIntent] {
        &self
            .startup
            .as_ref()
            .expect("fixture recovery succeeded")
            .pending
    }

    pub(crate) fn prepare_executable(
        &self,
    ) -> Result<PreparedExecutable, crate::windows_launch::discovery::DiscoveryError> {
        #[cfg(any(test, browser_fixtures))]
        DISCOVERY_ATTEMPTS.with(|count| count.set(count.get() + 1));
        self.roots.prepare(&self.config)
    }

    fn resolve_executable<'a>(
        &self,
        automatic: Option<&'a AutomaticAttempt<'a>>,
    ) -> Result<LaunchImage<'a>, Value> {
        let executable = match automatic {
            None => self.prepare_executable().map_err(live::discovery_refusal)?,
            Some(attempt) => {
                let roots = self.roots.clone();
                let product = attempt.product.clone();
                #[cfg(any(test, browser_fixtures))]
                let before_discovery = attempt
                    .hooks
                    .and_then(|hooks| hooks.before_discovery.clone());
                attempt
                    .policy
                    .resolve(move |_| {
                        #[cfg(any(test, browser_fixtures))]
                        if let Some(gate) = before_discovery {
                            gate();
                        }
                        browser_choice::windows::resolve(&roots, product)
                    })
                    .map_err(Refusal::as_json)?
            }
        };
        Ok(LaunchImage {
            executable,
            automatic,
        })
    }

    pub(crate) fn prepare_barred(
        &self,
        executable: PreparedExecutable,
        input: ProfileLaunchInput,
    ) -> Result<PreparedWindowsLaunch, PlatformLaunchError> {
        let environment = LaunchEnvironment::from_source(self.environment.iter().cloned())
            .map_err(|_| PlatformLaunchError::Spawn)?;
        let prepared = PreparedWindowsLaunch::prepare(executable, input, environment)?;
        #[cfg(any(test, browser_fixtures))]
        let prepared =
            prepared.block_native_launch(self.block_native_launch.load(Ordering::Relaxed));
        Ok(prepared)
    }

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

impl ProductionLaunchService {
    fn start_launch(
        &self,
        accepted: &AcceptedBindFacts,
        automatic: Option<&AutomaticAttempt<'_>>,
    ) -> Result<LaunchedBrowser, Value> {
        #[cfg(any(test, browser_fixtures))]
        let _trace = crate::windows_launch::launch_trace::setup_trace(
            self._test_trace.lock().unwrap().clone(),
        );
        self.require_launch_session()?;
        let state = self.startup.as_ref().map_err(|_| {
            json!({
                "outcome": "internal_failure",
                "stage": "startup_recovery",
                "reason_code": "browser_launch_recovery_failed",
            })
        })?;
        let image = self.resolve_executable(automatic)?;
        #[cfg(any(test, browser_fixtures))]
        crate::windows_launch::launch_trace::mark("discovered");
        state
            .with_journal(|journal| self.launch_coordinated(state, journal, image, accepted))
            .map_err(|_| crate::browser_session::internal_failure_reply("launch_journal"))?
    }
}

impl BrowserSessionLauncher for ProductionLaunchService {
    fn launch(
        &self,
        accepted: &AcceptedBindFacts,
        _browser_session_id: &str,
    ) -> Result<LaunchedBrowser, Value> {
        self.start_launch(accepted, None)
    }
}

impl BrowserSessionLauncher for ChosenLaunchService {
    fn launch(
        &self,
        accepted: &AcceptedBindFacts,
        browser_session_id: &str,
    ) -> Result<LaunchedBrowser, Value> {
        self.launch_cancellable(accepted, browser_session_id, &|| false)
    }

    fn launch_cancellable(
        &self,
        accepted: &AcceptedBindFacts,
        _browser_session_id: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<LaunchedBrowser, Value> {
        self.service
            .start_launch(accepted, self.attempt(cancelled).as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_startup_capture_root_ignores_environment_local_app_data() {
        let home = cortexkit_test_support::ScratchDir::new("windows-capture-startup-root");
        let shell = home.join("shell-local-app-data");
        let unrelated = home.join("environment-local-app-data");
        let data = home.join("data");
        std::fs::create_dir(&data).unwrap();
        for (known_folder, expected) in [
            (
                Some(shell.clone()),
                Some(
                    shell
                        .join("Temp")
                        .join(crate::login_capture::CAPTURE_ROOT_NAME),
                ),
            ),
            (Some(PathBuf::from("relative")), None),
            (None, None),
        ] {
            let service = ProductionLaunchService::open_durable_at(
                crate::browser_config::short_test_browser_config(),
                &LaunchRecoveryRegistry::default(),
                DiscoveryRoots::new(None, None, known_folder),
                vec![("LOCALAPPDATA".into(), unrelated.clone().into_os_string())],
                Some(&data),
            );
            assert!(service.startup.is_ok());
            assert_eq!(service.capture_root(), expected);
        }
    }
}
