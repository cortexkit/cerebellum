//! Select the agent browser separately from its timing and the runtime surface.

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    all(windows, windows_agent_browser_reviewed)
))]
pub(crate) mod attempt;
pub(crate) mod detection;
pub(crate) mod launch;
#[cfg(target_os = "linux")]
pub(crate) mod linux;
#[cfg(target_os = "macos")]
pub(crate) mod macos;
#[cfg(all(
    test,
    any(target_os = "linux", all(windows, windows_agent_browser_reviewed))
))]
mod native_tests;
pub(crate) mod resolution;
#[cfg(all(windows, windows_agent_browser_reviewed))]
pub(crate) mod windows;

use std::sync::Arc;

use crate::{
    browser_session::BrowserSessionLauncher, browser_signed_in::SignedInDomains,
    launch_recovery::LaunchRecoveryRegistry, login_capture, BrowserConfig, BrowserSurface,
    JournalPersistence, Planes,
};

pub(super) fn publish_startup(planes: &mut Planes) {
    if planes.launch_service.is_none() {
        // Recovery must finish before the module can serve a fresh launch.
        let browser = construct(
            planes.browser_choice.clone(),
            BrowserTiming::default(),
            ConstructionSite::StartupPublication,
            SessionInputs {
                journal: JournalPersistence::Durable,
                signed_in: None,
                recovery: &planes.management.launch_recovery_registry(),
            },
            #[cfg(test)]
            None,
        );
        planes.launch_service = browser.attach_launcher(&planes.capture);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum BrowserProduct {
    #[default]
    ChromeStable,
    #[cfg(target_os = "linux")]
    #[cfg_attr(not(test), expect(dead_code, reason = "settings cutover"))]
    DebianChromium,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BrowserChoice {
    Disabled,
    #[cfg_attr(not(test), expect(dead_code, reason = "settings cutover"))]
    Automatic {
        product: BrowserProduct,
    },
    Explicit(BrowserSurface),
}

impl From<BrowserSurface> for BrowserChoice {
    fn from(surface: BrowserSurface) -> Self {
        match surface {
            BrowserSurface::NotConfigured => Self::Disabled,
            BrowserSurface::Available(_) | BrowserSurface::Refused(_) => Self::Explicit(surface),
        }
    }
}

pub(crate) struct BrowserTiming {
    launch_handshake_deadline_ms: u64,
    termination_grace_period_ms: u64,
    browser_idle_timeout_ms: u64,
    browser_exit_observation_deadline_ms: u64,
    navigation_settle_deadline_ms: u64,
}

impl Default for BrowserTiming {
    fn default() -> Self {
        // Use the same deadlines as the managed browser settings.
        Self {
            launch_handshake_deadline_ms: 10_000,
            termination_grace_period_ms: 5_000,
            browser_idle_timeout_ms: 600_000,
            browser_exit_observation_deadline_ms: 5_000,
            navigation_settle_deadline_ms: 10_000,
        }
    }
}

impl BrowserTiming {
    fn into_pathless_config(self) -> BrowserConfig {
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

pub(crate) enum ConstructionSite {
    Plane { real_module: bool },
    StartupPublication,
}

pub(crate) struct PlaneInputs {
    pub(crate) choice: BrowserChoice,
    pub(crate) real_module: bool,
    #[cfg(test)]
    pub(crate) hooks: Option<ConstructionHooks>,
}

pub(crate) struct SessionInputs<'a> {
    pub(crate) journal: JournalPersistence,
    pub(crate) signed_in: Option<&'a Arc<SignedInDomains>>,
    pub(crate) recovery: &'a LaunchRecoveryRegistry,
}

#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    all(windows, windows_agent_browser_reviewed)
))]
use crate::browser_launch_service::ProductionLaunchService;

#[cfg(all(test, windows, windows_agent_browser_reviewed))]
type OpenWindowsForTest = Box<dyn FnOnce(&LaunchRecoveryRegistry) -> Arc<ProductionLaunchService>>;

#[cfg(test)]
#[derive(Default)]
pub(crate) struct ConstructionHooks {
    #[cfg(all(windows, windows_agent_browser_reviewed))]
    pub(crate) open_windows_launch: Option<OpenWindowsForTest>,
    #[cfg(all(windows, windows_agent_browser_reviewed))]
    pub(crate) windows_automatic: Option<crate::browser_launch_service::AutomaticHooks>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(crate) automatic: Option<crate::browser_launch_service::AutomaticHooks>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(crate) capture_env: Option<login_capture::CaptureEnv>,
}

pub(crate) struct BrowserConstruction {
    pub(crate) choice: BrowserChoice,
    pub(crate) config: Option<BrowserConfig>,
    pub(crate) runtime_browser: Option<BrowserSurface>,
    #[cfg(any(
        target_os = "macos",
        target_os = "linux",
        all(windows, windows_agent_browser_reviewed)
    ))]
    service: Option<Arc<ProductionLaunchService>>,
    #[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
    automatic_hooks: Option<crate::browser_launch_service::AutomaticHooks>,
    #[cfg(all(test, windows, windows_agent_browser_reviewed))]
    windows_automatic: Option<crate::browser_launch_service::AutomaticHooks>,
    #[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
    capture_env: Option<login_capture::CaptureEnv>,
}

pub(crate) fn construct(
    choice: BrowserChoice,
    timing: BrowserTiming,
    site: ConstructionSite,
    session: SessionInputs<'_>,
    #[cfg(test)] hooks: Option<ConstructionHooks>,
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
        test,
        not(any(
            target_os = "macos",
            target_os = "linux",
            all(windows, windows_agent_browser_reviewed)
        ))
    ))]
    let _ = hooks;
    #[cfg(all(test, windows, windows_agent_browser_reviewed))]
    let windows_automatic = hooks
        .as_ref()
        .and_then(|hooks| hooks.windows_automatic.clone());

    #[cfg(any(
        target_os = "macos",
        target_os = "linux",
        all(windows, windows_agent_browser_reviewed)
    ))]
    let service = config.as_ref().and_then(|config| {
        let open = match (&choice, &site) {
            (BrowserChoice::Automatic { .. }, ConstructionSite::Plane { .. }) => {
                crate::browser_build_admits()
            }
            (BrowserChoice::Explicit(_), ConstructionSite::StartupPublication) => true,
            (BrowserChoice::Explicit(_), ConstructionSite::Plane { .. }) => {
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
            _ => false,
        };
        open.then(|| {
            #[cfg(all(test, windows, windows_agent_browser_reviewed))]
            if let Some(open) = hooks.and_then(|hooks| hooks.open_windows_launch) {
                return open(recovery);
            }
            #[cfg(not(all(test, any(target_os = "macos", target_os = "linux"))))]
            let service =
                ProductionLaunchService::open_publishing(config.clone(), journal, recovery);
            #[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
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

    #[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
    let ConstructionHooks {
        automatic,
        capture_env,
    } = hooks.unwrap_or_default();
    BrowserConstruction {
        choice,
        config,
        runtime_browser: matches!(site, ConstructionSite::Plane { real_module: true })
            .then_some(surface),
        #[cfg(any(
            target_os = "macos",
            target_os = "linux",
            all(windows, windows_agent_browser_reviewed)
        ))]
        service,
        #[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
        automatic_hooks: automatic,
        #[cfg(all(test, windows, windows_agent_browser_reviewed))]
        windows_automatic,
        #[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
        capture_env,
    }
}

impl BrowserConstruction {
    pub(crate) fn capture(&self) -> Arc<login_capture::CaptureModule> {
        #[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
        if let Some(env) = &self.capture_env {
            return Arc::new(login_capture::CaptureModule::new(env.clone()));
        }
        let deadline = self
            .config
            .as_ref()
            .map_or(30_000, |config| config.navigation_settle_deadline_ms);
        #[cfg(all(windows, windows_agent_browser_reviewed))]
        let env = crate::browser_launch_service::capture::capture_env(
            deadline,
            self.service
                .as_ref()
                .and_then(|service| service.capture_root()),
        );
        #[cfg(not(all(windows, windows_agent_browser_reviewed)))]
        let env = login_capture::CaptureEnv::production(deadline);
        Arc::new(login_capture::CaptureModule::new(env))
    }

    pub(crate) fn attach_launcher(
        &self,
        capture: &login_capture::CaptureModule,
    ) -> Option<Arc<dyn BrowserSessionLauncher>> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        return self.service.as_ref().map(|service| {
            let chosen = Arc::new(crate::browser_launch_service::ChosenLaunchService {
                service: service.clone(),
                choice: self.choice.clone(),
                #[cfg(test)]
                hooks: self.automatic_hooks.clone(),
            });
            capture.set_launcher(chosen.clone());
            chosen as Arc<dyn BrowserSessionLauncher>
        });
        #[cfg(all(windows, windows_agent_browser_reviewed))]
        return self.service.as_ref().map(|service| {
            let chosen = Arc::new(crate::browser_launch_service::ChosenLaunchService {
                service: service.clone(),
                choice: self.choice.clone(),
                #[cfg(test)]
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
    pub(crate) fn new(choice: BrowserChoice, real_module: bool) -> Self {
        Self {
            choice,
            real_module,
            #[cfg(test)]
            hooks: None,
        }
    }

    pub(crate) fn build(self, session: SessionInputs<'_>) -> BrowserConstruction {
        construct(
            self.choice,
            BrowserTiming::default(),
            ConstructionSite::Plane {
                real_module: self.real_module,
            },
            session,
            #[cfg(test)]
            self.hooks,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        browser_session::BROWSER_LAUNCH, control_flags, flat_tools,
        handle_tool_request_for_test_with_planes, manifest, send_hello, settings,
        tool_dispatch::handle_browser_control, Frame, FrameType, HealthConfig, HealthState,
        ModuleConfig,
    };
    use serde_json::{json, Value};
    use std::path::Path;
    use subc_client_rs::config::{
        ConfigStatus, ConfigView, Layer, LayerValue, Schema, ValidationContext,
    };
    use tokio::sync::mpsc;

    fn settings_view(values: Value) -> ConfigView {
        let declaration =
            settings::config_declaration(Path::new("/fixtures/cerebellum.jsonc")).unwrap();
        let tuple = Schema::new(declaration.schema)
            .unwrap()
            .review_tuple(
                &[LayerValue::new(Layer::User, values)],
                &ValidationContext::new("cerebellum", None),
            )
            .unwrap();
        ConfigView::new(
            0,
            tuple.effective,
            tuple.sources,
            vec![],
            ConfigStatus::Active,
        )
    }

    fn planes(choice: BrowserChoice, real_module: bool) -> Planes {
        Planes::with_browser_state_impl(
            Arc::new(HealthState::new()),
            JournalPersistence::Isolated,
            None,
            None,
            PlaneInputs {
                choice,
                real_module,
                hooks: Some(ConstructionHooks::default()),
            },
        )
    }

    async fn hello(planes: &Planes, fixture: BrowserSurface) -> Value {
        let (writer, mut frames) = mpsc::channel(1);
        let config = ModuleConfig {
            connection_file_path: Default::default(),
            module_id: "cerebellum".into(),
            health: HealthConfig::default(),
            agent_cursor: false,
            browser: fixture,
        };
        send_hello(&writer, &config, planes.runtime_browser.is_some(), false)
            .await
            .unwrap();
        let frame = frames.try_recv().unwrap();
        assert_eq!(frame.header.ty, FrameType::Hello);
        serde_json::from_slice::<Value>(&frame.body).unwrap()["manifest"].clone()
    }

    async fn request(planes: &Planes, name: &str, arguments: Value) -> (FrameType, Value) {
        let frame = Frame::build(
            FrameType::Request,
            control_flags(),
            4,
            1,
            1,
            serde_json::to_vec(&json!({"name":name,"arguments":arguments})).unwrap(),
        )
        .unwrap();
        let (writer, mut replies) = mpsc::channel(8);
        handle_tool_request_for_test_with_planes(frame, &writer, planes)
            .await
            .unwrap();
        let reply = replies.try_recv().unwrap();
        (
            reply.header.ty,
            serde_json::from_slice(&reply.body).unwrap(),
        )
    }

    fn not_configured_reply() -> Value {
        json!({
            "outcome":"executable_missing",
            "reason":"Configure browser.executable_path and browser.expected_identity in Cerebellum's settings, then restart the module.",
        })
    }

    fn unsupported_launch_reply() -> Value {
        json!({
            "outcome": "browser_launch_unsupported",
            "reason": "this build has no browser launcher for this platform",
            "platform": std::env::consts::OS,
        })
    }

    async fn assert_served(planes: &Planes, hello: &Value, supported: bool, user_supported: bool) {
        let has_browser_use = |tools: &Value| {
            tools
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == flat_tools::BROWSER_USE)
        };
        assert_eq!(has_browser_use(&hello["provides"][0]["tools"]), supported);
        let (kind, catalog) = request(planes, "tool.catalog", json!({})).await;
        assert_eq!(kind, FrameType::Response, "{catalog}");
        assert_eq!(has_browser_use(&catalog["tools"]), supported);

        let (_, own) = request(planes, flat_tools::BROWSER_USE, json!({"action":"status"})).await;
        let (kind, user) = request(
            planes,
            flat_tools::BROWSER_USE,
            json!({"action":"status","browser":"user"}),
        )
        .await;
        if supported {
            assert_eq!(own["outcome"], "no_session", "{own}");
        } else {
            assert_eq!(own["code"], "tool_disabled", "{own}");
        }
        if user_supported {
            assert_eq!(kind, FrameType::Response, "{user}");
            assert_eq!(
                user,
                json!({"browser":"user", "outcome":"ok", "connected":false, "tabs":[]})
            );
        } else if supported {
            assert_eq!(kind, FrameType::Error, "{user}");
            assert_eq!(user["browser"], "user", "{user}");
            assert_eq!(user["code"], "user_browser_not_supported", "{user}");
        } else {
            assert_eq!(kind, FrameType::Error, "{user}");
            assert_eq!(user["code"], "tool_disabled", "{user}");
        }
    }

    #[tokio::test]
    async fn real_module_advertises_the_build_not_the_choice() {
        let supported = cfg!(any(target_os = "macos", target_os = "linux"))
            || (cfg!(all(windows, windows_agent_browser_reviewed))
                && option_env!("CEREBELLUM_WINDOWS_AGENT_BROWSER_REVIEW_REVISION")
                    .is_some_and(|revision| !revision.trim().is_empty()));
        #[cfg(not(windows))]
        let user_supported = supported;
        #[cfg(windows)]
        let (supported, user_supported) =
            match std::env::var("EXPECT_CHROME_TOOL_ADMISSION").as_deref() {
                Ok("disabled") => (false, false),
                Ok("agent-only") => (true, false),
                Ok("both") => (true, true),
                Err(std::env::VarError::NotPresent) => (
                    supported,
                    supported
                        && cerebellum_bridge_protocol::classify_bridge_gate(
                            option_env!("CEREBELLUM_WINDOWS_USER_BROWSER_REVIEW_REVISION"),
                            option_env!("CEREBELLUM_BRIDGE_PEER_PUBLIC_KEY"),
                        )
                        .is_some(),
                ),
                other => panic!(
                    "expected EXPECT_CHROME_TOOL_ADMISSION=both|agent-only|disabled, got {other:?}"
                ),
            };
        let view = settings_view(json!({}));
        let default_surface = settings::StartupSettings::from_view(&view).unwrap().browser;
        let disabled = planes(default_surface.into(), true);
        assert_eq!(disabled.browser_choice, BrowserChoice::Disabled);
        assert_eq!(
            disabled.runtime_browser,
            Some(BrowserSurface::NotConfigured)
        );
        assert!(disabled.browser_config.is_none());
        assert!(disabled.launch_service.is_none());
        let disabled_hello = hello(&disabled, BrowserSurface::NotConfigured).await;
        assert_served(&disabled, &disabled_hello, supported, user_supported).await;
        if supported {
            let (_, reply) = request(
                &disabled,
                flat_tools::BROWSER_USE,
                json!({"action":"launch"}),
            )
            .await;
            assert_eq!(reply, not_configured_reply());
        }

        let automatic_choice = BrowserChoice::Automatic {
            product: BrowserProduct::default(),
        };
        let automatic = planes(automatic_choice.clone(), true);
        assert_eq!(automatic.browser_choice, automatic_choice);
        let config = automatic.browser_config.as_ref().unwrap();
        assert_eq!(config.executable_path, None);
        assert_eq!(config.expected_identity, None);
        assert_eq!(
            automatic.runtime_browser,
            Some(BrowserSurface::Available(config.clone()))
        );
        assert_eq!(automatic.launch_service.is_some(), supported);
        for (key, value) in [
            (
                "launch_handshake_deadline_ms",
                config.launch_handshake_deadline_ms,
            ),
            (
                "termination_grace_period_ms",
                config.termination_grace_period_ms,
            ),
            ("browser_idle_timeout_ms", config.browser_idle_timeout_ms),
            (
                "browser_exit_observation_deadline_ms",
                config.browser_exit_observation_deadline_ms,
            ),
            (
                "navigation_settle_deadline_ms",
                config.navigation_settle_deadline_ms,
            ),
        ] {
            assert_eq!(view.effective["browser"][key], value, "{key}");
        }
        let automatic_hello = hello(&automatic, BrowserSurface::NotConfigured).await;
        assert_served(&automatic, &automatic_hello, supported, user_supported).await;
        assert_eq!(automatic_hello, disabled_hello);
        if !supported {
            let (_, reply) = request(
                &automatic,
                flat_tools::BROWSER_USE,
                json!({"action":"launch"}),
            )
            .await;
            assert_eq!(reply["code"], "tool_disabled", "{reply}");
            // The tool request cannot reach the launch handler on this build.
            // Call the handler directly with the bind installed by the request.
            let facts = automatic.routes.accepted_bind_for_test(4, 1).unwrap();
            assert_eq!(
                handle_browser_control(BROWSER_LAUNCH, &json!({}), &facts, &automatic).await,
                unsupported_launch_reply(),
            );
        }

        let mut explicit_config = config.clone();
        explicit_config.executable_path = Some(std::env::current_exe().unwrap());
        let explicit_surface = BrowserSurface::Available(explicit_config.clone());
        let explicit = planes(explicit_surface.clone().into(), true);
        assert_eq!(
            explicit.browser_choice,
            BrowserChoice::Explicit(explicit_surface.clone())
        );
        assert_eq!(explicit.runtime_browser, Some(explicit_surface.clone()));
        assert_eq!(explicit.browser_config, Some(explicit_config));
        let explicit_hello = hello(&explicit, explicit_surface.clone()).await;
        assert_served(&explicit, &explicit_hello, supported, user_supported).await;
        // HELLO adds computer evidence and flat tools to the manifest builder's baseline.
        let fixture = planes(explicit_surface.clone().into(), false);
        assert_eq!(automatic_hello, hello(&fixture, explicit_surface).await);
        let baseline =
            serde_json::to_value(manifest::build_with_browser_config("cerebellum", supported))
                .unwrap();
        let tools = automatic_hello["provides"][0]["tools"].as_array().unwrap();
        for baseline_tool in baseline["provides"][0]["tools"].as_array().unwrap() {
            assert!(
                tools.contains(baseline_tool),
                "HELLO omitted {baseline_tool}"
            );
        }
    }

    #[test]
    fn automatic_pathless_real_module_passes_launch_prerequisite() {
        let planes = planes(
            BrowserChoice::Automatic {
                product: BrowserProduct::default(),
            },
            true,
        );
        let Some(BrowserSurface::Available(config)) = planes.runtime_browser.as_ref() else {
            panic!("real Automatic planes must retain an available surface");
        };
        assert_eq!(config.executable_path, None);
        assert_eq!(
            launch::browser_launch_prerequisite(
                &planes.browser_choice,
                planes.runtime_browser.as_ref(),
            ),
            None,
        );
    }

    #[test]
    fn no_launch_service_fallback_preserves_the_explicit_path_checks() {
        let planes = planes(
            BrowserChoice::Automatic {
                product: BrowserProduct::default(),
            },
            true,
        );
        let mut config = planes.browser_config.unwrap();
        let executable = std::env::current_exe().unwrap();
        let missing = executable.join("missing");
        for (path, explicit_reply) in [
            (None, json!({"outcome": "executable_missing"})),
            (
                Some(missing.clone()),
                json!({"outcome": "executable_missing", "expected_path": missing}),
            ),
            (Some(executable), unsupported_launch_reply()),
        ] {
            config.executable_path = path;
            let explicit = BrowserChoice::Explicit(BrowserSurface::Available(config.clone()));
            assert_eq!(
                launch::no_launch_service_refusal(&planes.browser_choice, &config),
                unsupported_launch_reply(),
            );
            for choice in [BrowserChoice::Disabled, explicit] {
                assert_eq!(
                    launch::no_launch_service_refusal(&choice, &config),
                    explicit_reply,
                );
            }
        }
    }

    #[tokio::test]
    async fn non_real_fixture_without_runtime_surface_keeps_browser_unconfigured() {
        let fixture = planes(BrowserChoice::Disabled, false);
        assert!(fixture.runtime_browser.is_none());
        assert_eq!(
            launch::browser_launch_prerequisite(
                &fixture.browser_choice,
                fixture.runtime_browser.as_ref(),
            ),
            None,
        );
        let fixture_hello = hello(&fixture, BrowserSurface::NotConfigured).await;
        assert_served(&fixture, &fixture_hello, false, false).await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn linux_startup_refusal_remains_explicit_and_precedes_missing_executable() {
        let view = settings_view(json!({"browser": {
            "executable_path": std::env::current_exe().unwrap(),
            "expected_identity": "invalid-digest",
        }}));
        let mut startup = settings::StartupSettings::from_view(&view).unwrap();
        // The malformed digest fails before the launch-time probe can start a process.
        let _ = startup.validate_browser();
        let BrowserSurface::Refused(error) = &startup.browser else {
            panic!("expected a refusal for the configured image");
        };
        assert_eq!(error.reason.reason_code(), "executable_probe_failed");
        let planes = planes(startup.browser.clone().into(), true);
        assert_eq!(
            planes.browser_choice,
            BrowserChoice::Explicit(startup.browser.clone())
        );
        assert_eq!(planes.runtime_browser, Some(startup.browser));
        assert!(planes.browser_config.is_none());
        assert!(planes.launch_service.is_none());
        let (_, reply) =
            request(&planes, flat_tools::BROWSER_USE, json!({"action":"launch"})).await;
        assert_eq!(reply["outcome"], "identity_unverifiable", "{reply}");
        assert_eq!(reply["reason_code"], "executable_probe_failed", "{reply}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn debian_chromium_builds_a_pathless_service_and_retains_the_product() {
        let choice = BrowserChoice::Automatic {
            product: BrowserProduct::DebianChromium,
        };
        let planes = planes(choice.clone(), true);
        assert_eq!(planes.browser_choice, choice);
        assert_eq!(
            planes.browser_config.as_ref().unwrap().executable_path,
            None
        );
        assert!(planes.launch_service.is_some());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn explicit_missing_path_still_publishes_at_startup() {
        use crate::launch_recovery::ClearRefusal;

        let mut config = BrowserTiming::default().into_pathless_config();
        config.executable_path = Some(std::env::current_exe().unwrap().join("missing"));
        let choice = BrowserSurface::Available(config.clone()).into();
        let planes = planes(choice, true);
        assert!(planes.launch_service.is_none());
        let recovery = planes.management.launch_recovery_registry();
        assert_eq!(
            recovery.preview("project", None),
            Err(ClearRefusal::NotReady)
        );

        let startup = construct(
            planes.browser_choice,
            BrowserTiming::default(),
            ConstructionSite::StartupPublication,
            SessionInputs {
                journal: JournalPersistence::Isolated,
                signed_in: None,
                recovery: &recovery,
            },
            None,
        );
        assert_eq!(startup.config, Some(config));
        assert!(startup.runtime_browser.is_none());
        assert!(startup.attach_launcher(&planes.capture).is_some());
        assert_eq!(
            recovery.preview("project", None),
            Err(ClearRefusal::NotRetained)
        );
    }

    #[cfg(all(windows, windows_agent_browser_reviewed))]
    #[tokio::test]
    async fn windows_pathless_timing_setting_is_explicit_and_refused_at_launch() {
        use crate::browser_launch_service::DISCOVERY_ATTEMPTS;

        let discovery_before = DISCOVERY_ATTEMPTS.get();
        let view = settings_view(json!({"browser":{"launch_handshake_deadline_ms": 12_345}}));
        let surface = settings::StartupSettings::from_view(&view).unwrap().browser;
        let BrowserSurface::Available(config) = &surface else {
            panic!("timing-only settings should yield an available browser");
        };
        assert_eq!(config.executable_path, None);
        assert_eq!(config.launch_handshake_deadline_ms, 12_345);
        let planes = planes(surface.clone().into(), true);
        assert_eq!(planes.browser_config.as_ref(), Some(config));
        assert_eq!(
            planes.browser_choice,
            BrowserChoice::Explicit(surface.clone())
        );
        assert_eq!(planes.runtime_browser, Some(surface));
        assert!(planes.launch_service.is_some());
        assert_eq!(
            launch::browser_launch_prerequisite(
                &planes.browser_choice,
                planes.runtime_browser.as_ref(),
            ),
            Some(not_configured_reply()),
        );
        assert_eq!(DISCOVERY_ATTEMPTS.get(), discovery_before);
        let (_, reply) =
            request(&planes, flat_tools::BROWSER_USE, json!({"action":"launch"})).await;
        if crate::browser_build_admits() {
            assert_eq!(reply, not_configured_reply());
        } else {
            assert_eq!(reply["code"], "tool_disabled", "{reply}");
        }
    }
}
