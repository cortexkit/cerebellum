//! Select the agent browser separately from its timing and the runtime surface.

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    all(windows, windows_agent_browser_reviewed)
))]
pub(crate) mod attempt;
#[doc(hidden)]
pub mod detection;
#[doc(hidden)]
pub mod launch;
#[cfg(target_os = "linux")]
pub(crate) mod linux;
#[cfg(target_os = "macos")]
pub(crate) mod macos;
pub(crate) mod resolution;
#[cfg(all(windows, windows_agent_browser_reviewed))]
pub(crate) mod windows;

use std::sync::Arc;

use cerebellum_core::journal::JournalPersistence;
use cerebellum_permissions::browser_signed_in::SignedInDomains;

use crate::{
    browser_config::{BrowserConfig, BrowserSurface},
    browser_session::BrowserSessionLauncher,
    launch_recovery::LaunchRecoveryRegistry,
    login_capture,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub enum BrowserProduct {
    #[default]
    ChromeStable,
    #[cfg(target_os = "linux")]
    DebianChromium,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub enum BrowserChoice {
    #[default]
    Disabled,
    Automatic {
        product: BrowserProduct,
    },
    Explicit(BrowserSurface),
}

#[derive(Clone, Debug, Default)]
#[doc(hidden)]
pub struct BrowserSettings {
    #[doc(hidden)]
    pub choice: BrowserChoice,
    #[doc(hidden)]
    pub timing: BrowserTiming,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct BrowserTiming {
    launch_handshake_deadline_ms: u64,
    termination_grace_period_ms: u64,
    browser_idle_timeout_ms: u64,
    browser_exit_observation_deadline_ms: u64,
    navigation_settle_deadline_ms: u64,
}

impl Default for BrowserTiming {
    fn default() -> Self {
        // Use the same limits as the browser settings parser.
        Self {
            launch_handshake_deadline_ms: crate::browser_config::LAUNCH_HANDSHAKE_DEADLINE_MS,
            termination_grace_period_ms: crate::browser_config::TERMINATION_GRACE_PERIOD_MS,
            browser_idle_timeout_ms: crate::browser_config::DEFAULT_IDLE_TIMEOUT_MINUTES * 60_000,
            browser_exit_observation_deadline_ms:
                crate::browser_config::BROWSER_EXIT_OBSERVATION_DEADLINE_MS,
            navigation_settle_deadline_ms: crate::browser_config::NAVIGATION_SETTLE_DEADLINE_MS,
        }
    }
}

impl BrowserTiming {
    #[doc(hidden)]
    pub fn from_config(config: &BrowserConfig) -> Self {
        Self {
            launch_handshake_deadline_ms: config.launch_handshake_deadline_ms,
            termination_grace_period_ms: config.termination_grace_period_ms,
            browser_idle_timeout_ms: config.browser_idle_timeout_ms,
            browser_exit_observation_deadline_ms: config.browser_exit_observation_deadline_ms,
            navigation_settle_deadline_ms: config.navigation_settle_deadline_ms,
        }
    }

    #[doc(hidden)]
    pub fn into_pathless_config(self) -> BrowserConfig {
        BrowserConfig {
            executable_path: None,
            expected_identity: None,
            launch_handshake_deadline_ms: self.launch_handshake_deadline_ms,
            termination_grace_period_ms: self.termination_grace_period_ms,
            browser_idle_timeout_ms: self.browser_idle_timeout_ms,
            browser_exit_observation_deadline_ms: self.browser_exit_observation_deadline_ms,
            navigation_settle_deadline_ms: self.navigation_settle_deadline_ms,
        }
    }
}

#[doc(hidden)]
pub struct PlaneInputs {
    #[doc(hidden)]
    pub choice: BrowserChoice,
    #[doc(hidden)]
    pub timing: BrowserTiming,
    #[doc(hidden)]
    pub real_module: bool,
    #[cfg(any(test, browser_fixtures))]
    pub(crate) hooks: Option<ConstructionHooks>,
    #[cfg(any(test, browser_fixtures))]
    block_native_launch: bool,
}

#[doc(hidden)]
pub struct SessionInputs<'a> {
    #[doc(hidden)]
    pub journal: JournalPersistence,
    #[doc(hidden)]
    pub signed_in: Option<&'a Arc<SignedInDomains>>,
    #[doc(hidden)]
    pub recovery: &'a LaunchRecoveryRegistry,
}

#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    all(windows, windows_agent_browser_reviewed)
))]
use crate::browser_launch_service::ProductionLaunchService;

#[cfg(all(
    any(test, browser_fixtures),
    any(
        target_os = "macos",
        target_os = "linux",
        all(windows, windows_agent_browser_reviewed)
    )
))]
type OpenServiceForTest = Box<
    dyn FnOnce(
        &BrowserConfig,
        JournalPersistence,
        &LaunchRecoveryRegistry,
    ) -> Arc<ProductionLaunchService>,
>;

#[cfg(any(test, browser_fixtures))]
#[derive(Default)]
pub struct ConstructionHooks {
    #[cfg(any(
        target_os = "macos",
        target_os = "linux",
        all(windows, windows_agent_browser_reviewed)
    ))]
    pub open_launch: Option<OpenServiceForTest>,
    #[cfg(all(windows, windows_agent_browser_reviewed))]
    pub windows_automatic: Option<crate::browser_launch_service::AutomaticHooks>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub automatic: Option<crate::browser_launch_service::AutomaticHooks>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub capture_env: Option<login_capture::CaptureEnv>,
}

#[doc(hidden)]
pub struct BrowserConstruction {
    #[doc(hidden)]
    pub choice: BrowserChoice,
    #[doc(hidden)]
    pub config: Option<BrowserConfig>,
    #[doc(hidden)]
    pub runtime_browser: Option<BrowserSurface>,
    #[cfg(all(
        any(test, browser_fixtures),
        not(all(windows, windows_agent_browser_reviewed))
    ))]
    block_native_launch: bool,
    #[cfg(any(
        target_os = "macos",
        target_os = "linux",
        all(windows, windows_agent_browser_reviewed)
    ))]
    service: Option<Arc<ProductionLaunchService>>,
    #[cfg(all(
        any(test, browser_fixtures),
        any(target_os = "macos", target_os = "linux")
    ))]
    automatic_hooks: Option<crate::browser_launch_service::AutomaticHooks>,
    #[cfg(all(any(test, browser_fixtures), windows, windows_agent_browser_reviewed))]
    windows_automatic: Option<crate::browser_launch_service::AutomaticHooks>,
    #[cfg(all(
        any(test, browser_fixtures),
        any(target_os = "macos", target_os = "linux")
    ))]
    capture_env: Option<login_capture::CaptureEnv>,
}

pub(crate) fn construct(
    choice: BrowserChoice,
    timing: BrowserTiming,
    real_module: bool,
    session: SessionInputs<'_>,
    #[cfg(any(test, browser_fixtures))] hooks: Option<ConstructionHooks>,
    #[cfg(any(test, browser_fixtures))] block_native_launch: bool,
) -> BrowserConstruction {
    let surface = match &choice {
        BrowserChoice::Disabled => BrowserSurface::NotConfigured,
        BrowserChoice::Automatic { .. } => BrowserSurface::Available(timing.into_pathless_config()),
        BrowserChoice::Explicit(surface) => surface.clone(),
    };
    let config = match &surface {
        BrowserSurface::Available(config) => Some(config.clone()),
        BrowserSurface::NotConfigured | BrowserSurface::Refused(_) => None,
    };

    let SessionInputs {
        journal,
        signed_in,
        recovery,
    } = session;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let _ = signed_in;
    #[cfg(not(any(
        target_os = "macos",
        target_os = "linux",
        all(windows, windows_agent_browser_reviewed)
    )))]
    let _ = (journal, recovery);
    #[cfg(all(
        any(test, browser_fixtures),
        not(any(
            target_os = "macos",
            target_os = "linux",
            all(windows, windows_agent_browser_reviewed)
        ))
    ))]
    let _ = hooks;
    #[cfg(all(any(test, browser_fixtures), windows, windows_agent_browser_reviewed))]
    let windows_automatic = hooks
        .as_ref()
        .and_then(|hooks| hooks.windows_automatic.clone());

    #[cfg(all(
        any(test, browser_fixtures),
        any(
            target_os = "macos",
            target_os = "linux",
            all(windows, windows_agent_browser_reviewed)
        )
    ))]
    let mut hooks = hooks;

    #[cfg(any(
        target_os = "macos",
        target_os = "linux",
        all(windows, windows_agent_browser_reviewed)
    ))]
    let service = config.as_ref().and_then(|config| {
        let open = match &choice {
            BrowserChoice::Automatic { .. } => crate::browser_config::browser_build_admits(),
            BrowserChoice::Explicit(_) => {
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                {
                    config
                        .executable_path
                        .as_ref()
                        .is_some_and(|path| path.is_file())
                }
                #[cfg(windows)]
                {
                    true
                }
            }
            BrowserChoice::Disabled => false,
        };
        open.then(|| {
            #[cfg(any(test, browser_fixtures))]
            if let Some(open) = hooks.as_mut().and_then(|hooks| hooks.open_launch.take()) {
                return open(config, journal, recovery);
            }
            #[cfg(not(all(
                any(test, browser_fixtures),
                any(target_os = "macos", target_os = "linux")
            )))]
            let service =
                ProductionLaunchService::open_publishing(config.clone(), journal, recovery);
            #[cfg(all(
                any(test, browser_fixtures),
                any(target_os = "macos", target_os = "linux")
            ))]
            let service = match hooks
                .as_ref()
                .and_then(|hooks| hooks.automatic.as_ref())
                .and_then(|hooks| hooks.journal.clone())
            {
                Some(storage) => ProductionLaunchService::open_publishing_with_test_journal(
                    config.clone(),
                    journal,
                    recovery,
                    storage,
                ),
                None => ProductionLaunchService::open_publishing(config.clone(), journal, recovery),
            };
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            let service = match signed_in {
                Some(domains) => service.with_signed_in_domains(Arc::clone(domains)),
                None => service,
            };
            Arc::new(service)
        })
    });

    #[cfg(all(any(test, browser_fixtures), windows, windows_agent_browser_reviewed))]
    if let Some(service) = service.as_ref().filter(|_| block_native_launch) {
        service.block_native_launch();
    }

    #[cfg(all(
        any(test, browser_fixtures),
        any(target_os = "macos", target_os = "linux")
    ))]
    let ConstructionHooks {
        automatic,
        capture_env,
        ..
    } = hooks.unwrap_or_default();
    BrowserConstruction {
        choice,
        config,
        runtime_browser: real_module.then_some(surface),
        #[cfg(all(
            any(test, browser_fixtures),
            not(all(windows, windows_agent_browser_reviewed))
        ))]
        block_native_launch,
        #[cfg(any(
            target_os = "macos",
            target_os = "linux",
            all(windows, windows_agent_browser_reviewed)
        ))]
        service,
        #[cfg(all(
            any(test, browser_fixtures),
            any(target_os = "macos", target_os = "linux")
        ))]
        automatic_hooks: automatic,
        #[cfg(all(any(test, browser_fixtures), windows, windows_agent_browser_reviewed))]
        windows_automatic,
        #[cfg(all(
            any(test, browser_fixtures),
            any(target_os = "macos", target_os = "linux")
        ))]
        capture_env,
    }
}

impl BrowserConstruction {
    #[cfg(all(
        any(test, browser_fixtures),
        any(
            target_os = "macos",
            target_os = "linux",
            all(windows, windows_agent_browser_reviewed)
        )
    ))]
    pub(crate) fn has_launch_service_for_test(&self) -> bool {
        self.service.is_some()
    }

    #[doc(hidden)]
    pub fn capture(&self) -> Arc<login_capture::CaptureModule> {
        let capture = |env| {
            Arc::new(
                login_capture::CaptureModule::new(env)
                    .with_browser_off(matches!(self.choice, BrowserChoice::Disabled)),
            )
        };
        #[cfg(all(
            any(test, browser_fixtures),
            any(target_os = "macos", target_os = "linux")
        ))]
        if let Some(env) = &self.capture_env {
            return capture(env.clone());
        }
        let deadline = self
            .config
            .as_ref()
            .map_or(30_000, |config| config.navigation_settle_deadline_ms);
        #[cfg(all(
            any(test, browser_fixtures),
            not(all(windows, windows_agent_browser_reviewed))
        ))]
        if self.block_native_launch {
            // A capture with no substitute environment must not open the
            // operator's capture scratch, even if it never reaches launch.
            return capture(login_capture::CaptureEnv::production_with_root(
                deadline, None,
            ));
        }
        #[cfg(all(windows, windows_agent_browser_reviewed))]
        let env = crate::browser_launch_service::capture::capture_env(
            deadline,
            self.service
                .as_ref()
                .and_then(|service| service.capture_root()),
        );
        #[cfg(not(all(windows, windows_agent_browser_reviewed)))]
        let env = login_capture::CaptureEnv::production(deadline);
        capture(env)
    }

    #[doc(hidden)]
    pub fn attach_launcher(
        &self,
        capture: &login_capture::CaptureModule,
    ) -> Option<Arc<dyn BrowserSessionLauncher>> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        return self.service.as_ref().map(|service| {
            let chosen = Arc::new(crate::browser_launch_service::ChosenLaunchService {
                service: service.clone(),
                choice: self.choice.clone(),
                #[cfg(any(test, browser_fixtures))]
                hooks: self.automatic_hooks.clone(),
                #[cfg(any(test, browser_fixtures))]
                block_native_launch: self.block_native_launch,
            });
            capture.set_scratch_evidence(service.capture_scratch_evidence());
            capture.set_launcher(chosen.clone());
            chosen as Arc<dyn BrowserSessionLauncher>
        });
        #[cfg(all(windows, windows_agent_browser_reviewed))]
        return self.service.as_ref().map(|service| {
            let chosen = Arc::new(crate::browser_launch_service::ChosenLaunchService {
                service: service.clone(),
                choice: self.choice.clone(),
                #[cfg(any(test, browser_fixtures))]
                hooks: self.windows_automatic.clone(),
            });
            capture.set_launcher(chosen.clone());
            chosen as Arc<dyn BrowserSessionLauncher>
        });
        #[cfg(not(any(
            target_os = "macos",
            target_os = "linux",
            all(windows, windows_agent_browser_reviewed)
        )))]
        {
            let _ = capture;
            None
        }
    }
}

impl PlaneInputs {
    #[doc(hidden)]
    pub fn new(settings: BrowserSettings, real_module: bool) -> Self {
        Self {
            choice: settings.choice,
            timing: settings.timing,
            real_module,
            #[cfg(any(test, browser_fixtures))]
            hooks: None,
            #[cfg(any(test, browser_fixtures))]
            block_native_launch: false,
        }
    }

    #[doc(hidden)]
    pub fn build(self, session: SessionInputs<'_>) -> BrowserConstruction {
        construct(
            self.choice,
            self.timing,
            self.real_module,
            session,
            #[cfg(any(test, browser_fixtures))]
            self.hooks,
            #[cfg(any(test, browser_fixtures))]
            self.block_native_launch,
        )
    }
}

#[cfg(any(test, browser_fixtures))]
pub(crate) mod fixtures {
    use super::{ConstructionHooks, PlaneInputs};

    pub fn set_hooks(input: &mut PlaneInputs, hooks: ConstructionHooks) {
        input.hooks = Some(hooks);
    }

    /// Fixture construction may open a service over an isolated journal to
    /// exercise recovery and admission, but must never spawn a native child.
    pub fn block_native_launch(input: &mut PlaneInputs) {
        input.block_native_launch = true;
    }
}
