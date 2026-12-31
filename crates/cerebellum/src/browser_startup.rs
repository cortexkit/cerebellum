//! Publish launch recovery whether the module starts a browser or not.

use crate::{
    browser::{result_schemas::ResultSchemas, BrowserToolDefinition},
    browser_choice::BrowserTiming,
    management, Planes,
};
#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    all(windows, windows_agent_browser_reviewed)
))]
use crate::{
    browser_config::BrowserConfig, browser_launch_service::ProductionLaunchService,
    launch_recovery::LaunchRecoveryRegistry,
};
#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    all(windows, windows_agent_browser_reviewed)
))]
use cerebellum_core::journal::JournalPersistence;

pub(crate) static MODULE_RESULT_SCHEMAS: ResultSchemas =
    ResultSchemas::new(additional_result_schemas);

pub(crate) fn additional_result_schemas() -> Vec<BrowserToolDefinition> {
    vec![BrowserToolDefinition {
        name: management::WOULD_ASK,
        description: "Check standing per-agent grants without elicitation.",
        request_schema: serde_json::json!({"type":"object"}),
        result_schema: management::would_ask_result_schema(),
    }]
}

pub(super) fn publish_startup(planes: &Planes, timing: BrowserTiming, real_module: bool) {
    #[cfg(any(
        target_os = "macos",
        target_os = "linux",
        all(windows, windows_agent_browser_reviewed)
    ))]
    publish_startup_with(planes, timing, real_module, |config, journal, registry| {
        let service = ProductionLaunchService::open_publishing(config, journal, registry);
        // With the agent browser off there is no launcher, but the capture
        // directory's cleanup still reads this recovery's journal and
        // path-free process evidence.
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        planes
            .capture
            .set_scratch_evidence(service.capture_scratch_evidence());
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        drop(service);
    });
    #[cfg(not(any(
        target_os = "macos",
        target_os = "linux",
        all(windows, windows_agent_browser_reviewed)
    )))]
    let _ = (planes, timing, real_module);
}

#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    all(windows, windows_agent_browser_reviewed)
))]
pub(crate) fn publish_startup_with(
    planes: &Planes,
    timing: BrowserTiming,
    real_module: bool,
    open: impl FnOnce(BrowserConfig, JournalPersistence, &LaunchRecoveryRegistry),
) {
    if real_module && planes.launch_service.is_none() {
        // Publish the launch recovery handler even when there is no launcher.
        open(
            timing.into_pathless_config(),
            JournalPersistence::Durable,
            &planes.management.profiles.launch_recovery_registry(),
        );
    }
}
