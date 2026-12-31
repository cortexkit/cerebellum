use std::sync::Arc;

use crate::{
    browser_choice::{
        BrowserSettings, BrowserTiming, ConstructionHooks, PlaneInputs, SessionInputs,
    },
    browser_launch_service::ProductionLaunchService,
    browser_startup::publish_startup_with,
    launch_recovery::{ClearRefusal, LaunchRecoveryRegistry},
    settings::StartupSettings,
    BrowserConfig, HealthState, JournalPersistence, Planes,
};
use serde_json::json;
use subc_client_rs::config::{ConfigStatus, ConfigView, Layer};

const PROJECT: &str = "startup-test-project";

/// Startup settings delivered with `mode` and an idle timeout in minutes. The
/// idle timeout is the delivered value the engine must see; the former
/// time-limit settings are delivered too and must not reach it.
pub(crate) fn startup(mode: Option<&str>, idle_minutes: u64) -> BrowserSettings {
    let mut effective = json!({"browser": {
        "launch_handshake_deadline_ms": 700,
        "termination_grace_period_ms": 1_234,
        "browser_idle_timeout_minutes": idle_minutes,
        "browser_idle_timeout_ms": 4_567,
        "browser_exit_observation_deadline_ms": 2_345,
        "navigation_settle_deadline_ms": 3_456,
    }});
    let mut sources = Default::default();
    if let Some(mode) = mode {
        effective["browser"]["mode"] = json!(mode);
        sources = [("/browser/mode".into(), Layer::User)].into();
    }
    StartupSettings::from_view(&ConfigView::new(
        1,
        effective,
        sources,
        vec![],
        ConfigStatus::Unstamped,
    ))
    .unwrap()
    .browser
}

pub(crate) fn startup_planes(settings: BrowserSettings, real_module: bool) -> Planes {
    Planes::with_browser_state_impl(
        Arc::new(HealthState::new()),
        JournalPersistence::Isolated,
        None,
        None,
        PlaneInputs::new(settings, real_module),
    )
}

fn assert_pathless_at_engine(config: &BrowserConfig, idle_minutes: u64) {
    assert_eq!(
        config,
        &BrowserConfig {
            executable_path: None,
            expected_identity: None,
            browser_idle_timeout_ms: idle_minutes * 60_000,
            ..BrowserTiming::default().into_pathless_config()
        }
    );
}

fn ready_without_a_record() -> ClearRefusal {
    #[cfg(windows)]
    return ClearRefusal::ProcessTableUnreadable;
    #[cfg(not(windows))]
    return ClearRefusal::NotRetained;
}

#[test]
fn automatic_keeps_the_idle_timeout_and_opens_the_launcher_only_in_approved_builds() {
    assert!(JournalPersistence::for_module(true).is_durable());
    assert!(!JournalPersistence::for_module(false).is_durable());
    for idle_timeout in [700, 30] {
        let mut input = PlaneInputs::new(startup(Some("automatic"), idle_timeout), true);
        cerebellum_browser::for_tests::set_hooks(
            &mut input,
            ConstructionHooks {
                open_launch: Some(Box::new(move |config, journal, registry| {
                    assert!(crate::browser_build_admits());
                    assert_eq!(journal, JournalPersistence::Isolated);
                    assert_pathless_at_engine(config, idle_timeout);
                    Arc::new(ProductionLaunchService::open_publishing(
                        config.clone(),
                        JournalPersistence::Isolated,
                        registry,
                    ))
                })),
                ..ConstructionHooks::default()
            },
        );
        let registry = LaunchRecoveryRegistry::new();
        let construction = input.build(SessionInputs {
            journal: JournalPersistence::Isolated,
            signed_in: None,
            recovery: &registry,
        });
        assert_eq!(
            cerebellum_browser::for_tests::has_launch_service(&construction),
            crate::browser_build_admits()
        );
        assert_pathless_at_engine(construction.config.as_ref().unwrap(), idle_timeout);
        assert_eq!(
            registry.preview(PROJECT, None),
            Err(if crate::browser_build_admits() {
                ready_without_a_record()
            } else {
                ClearRefusal::NotReady
            })
        );
    }
}

#[tokio::test]
async fn off_start_publishes_recovery_without_attaching_a_launcher() {
    let browser = startup(None, 700);
    for real_module in [false, true] {
        let planes = startup_planes(browser.clone(), real_module);
        let registry = planes.management.profiles.launch_recovery_registry();
        assert_eq!(registry.preview(PROJECT, None), Err(ClearRefusal::NotReady));
        let mut opened = false;
        publish_startup_with(
            &planes,
            browser.timing,
            real_module,
            |config, journal, registry| {
                assert!(journal.is_durable());
                assert_pathless_at_engine(&config, 700);
                opened = true;
                ProductionLaunchService::open_publishing(
                    config,
                    JournalPersistence::Isolated,
                    registry,
                );
            },
        );
        assert_eq!(opened, real_module);
        assert!(planes.launch_service.is_none());
        assert!(planes.browser_config.is_none());
        let (reply, question) = planes
            .management
            .profiles
            .open_launch_recovery_clear(PROJECT, None, true)
            .await;
        assert!(question.is_none());
        assert_eq!(
            reply["reason"],
            if real_module {
                ready_without_a_record()
            } else {
                ClearRefusal::NotReady
            }
            .reason_code()
        );
    }
}
