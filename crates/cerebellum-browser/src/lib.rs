//! The browser owned by cerebellum, independent of the module that serves it.

#![forbid(unsafe_code)]
#![recursion_limit = "256"]

pub mod browser;
#[doc(hidden)]
pub mod browser_choice;
pub mod browser_config;
pub mod browser_crash_reports;
pub mod browser_executable_identity;
pub mod browser_launch;
pub mod browser_launch_readiness;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod browser_launch_service;
#[cfg(all(windows, windows_agent_browser_reviewed))]
#[path = "windows_launch/service.rs"]
pub mod browser_launch_service;
#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    all(windows, windows_agent_browser_reviewed)
))]
#[doc(hidden)]
#[path = "browser_launch_service/shared.rs"]
pub mod browser_launch_shared;
pub mod browser_session;
pub mod browser_tool_schema;
pub mod browser_type;
pub mod cdp;
pub mod coordinate;
pub mod custody;
pub mod launch_recovery;
pub mod login_capture;
pub mod login_import;
pub mod network;
pub mod outlook_guard;
pub mod profile;
pub mod profile_custody;
pub mod queue_refusal;
pub mod snapshot_store;
#[doc(hidden)]
pub mod webp;
#[doc(hidden)]
pub use profile::deleted::{delete_durable_profile, DurableDeletion};
#[doc(hidden)]
pub use profile::legacy_activity::profiles as legacy_activity_profiles;

// Keep this reading here because profile/mod.rs hashes its own bytes.
#[cfg(unix)]
#[doc(hidden)]
pub fn registry_unlock_failures() -> u64 {
    profile::registry_unlock_failures()
}

#[doc(hidden)]
#[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
pub fn validate_registry_snapshot(bytes: &[u8]) -> Result<(), profile::RebindRefusal> {
    profile::validate_registry_snapshot(bytes)
}
#[cfg(any(test, all(windows, windows_agent_browser_reviewed)))]
#[path = "windows_launch/image_attestation.rs"]
mod windows_image_attestation;
#[cfg(any(test, all(windows, windows_agent_browser_reviewed)))]
#[path = "windows_launch/session_preflight.rs"]
mod windows_session_preflight;
#[cfg(windows)]
pub mod windows_launch {
    #[cfg(all(test, windows_agent_browser_reviewed))]
    mod attachment_tests;
    #[cfg(all(any(test, browser_fixtures), windows_agent_browser_reviewed))]
    pub(crate) mod automatic_fixture;
    #[cfg(all(any(test, browser_fixtures), windows_agent_browser_reviewed))]
    pub(crate) mod cleanup_diagnostics;
    pub mod data_root;
    #[cfg(windows_agent_browser_reviewed)]
    pub mod discovery;
    #[cfg(all(any(test, browser_fixtures), windows_agent_browser_reviewed))]
    pub(crate) mod discovery_fixture;
    pub mod generation;
    #[cfg(all(any(test, browser_fixtures), windows_agent_browser_reviewed))]
    pub(crate) mod launch_trace;
    #[cfg(windows_agent_browser_reviewed)]
    pub(crate) mod launcher;
    #[cfg(windows_agent_browser_reviewed)]
    pub(crate) mod recovery;
    #[cfg(windows_agent_browser_reviewed)]
    pub(crate) mod teardown;
    #[cfg(windows_agent_browser_reviewed)]
    #[doc(hidden)]
    pub use teardown::unseen_job_processes;
    #[cfg(windows_agent_browser_reviewed)]
    pub mod writability;
}

#[cfg(any(test, browser_fixtures))]
#[doc(hidden)]
pub mod for_tests;
#[cfg(browser_fixtures)]
const FIXTURES_MARKER: &str = "CEREBELLUM_BROWSER_TEST_SUPPORT_V1";
#[cfg(any(test, browser_fixtures))]
pub(crate) mod test_browser;
#[cfg(test)]
mod test_support {
    include!("../../cerebellum/tests/it/support/hang_guard.rs");
}
#[cfg(test)]
mod test_call;
#[cfg(test)]
use cerebellum_core::call::TerminalCause;
#[cfg(test)]
use cerebellum_permissions::consent_card;
#[cfg(all(test, unix))]
#[path = "../../cerebellum/src/content_named_fixture.rs"]
mod content_named_fixture;
#[cfg(test)]
use browser::budgets;
#[cfg(test)]
use browser_config::BrowserConfig;
#[cfg(test)]
use cerebellum_core::identity::RouteIdentity;
#[cfg(test)]
use cerebellum_permissions::cancel_handle::CancelHandle;
#[cfg(test)]
use cerebellum_permissions::{
    agent_grants, authorization, browser_signed_in, browser_standing_grants, cingulate_client,
    classification,
};
