//! Ability and Mail services for the module.

#![forbid(unsafe_code)]
#![recursion_limit = "256"]
#![cfg_attr(
    all(test, photoshop_export_reviewed, not(app_commands_reviewed)),
    allow(dead_code)
)]

pub mod ability;
pub mod ability_catalog;
pub mod ability_helper;
pub mod ability_runtime;
pub mod ability_source;
pub mod ability_use;
#[cfg(any(
    target_os = "macos",
    mail_source_reviewed,
    mail_command_worker,
    all(any(test, ability_fixtures), mail_reviewed),
    all(
        unix,
        photoshop_export_reviewed,
        any(test, ability_fixtures, app_commands_test_support)
    )
))]
mod automation_question;
pub mod mail_address;
pub mod mail_restrictions;
pub mod mail_rule_save;
#[cfg(target_os = "macos")]
pub mod mail_threads;
#[cfg(any(
    test,
    ability_fixtures,
    notes_reviewed,
    all(target_os = "macos", feature = "desk-probe")
))]
pub mod notes_port;
pub mod organizer_wording;
pub mod photoshop_export;

use cerebellum_browser::outlook_guard;
#[cfg(ability_package_host_reviewed)]
use cerebellum_browser::{
    browser::{self, BrowserPlane},
    browser_choice,
    browser_config::BrowserConfig,
    browser_launch, browser_session, network,
};
#[cfg(any(test, ability_fixtures, mail_command_worker))]
use cerebellum_core::call::TerminalCause;
#[cfg(any(test, ability_fixtures, ability_package_host_reviewed))]
use cerebellum_core::identity::RouteIdentity;
#[cfg(target_os = "macos")]
use cerebellum_core::runtime::clock::wall_clock_ms;
use cerebellum_core::{
    call_context, call_queue,
    identity::{AcceptedBindFacts, RouteSurface},
    principal::principal_label,
    runtime::error::ModuleError,
};
#[cfg(any(test, mail_command_worker, all(ability_fixtures, mail_reviewed)))]
use cerebellum_permissions::consent_card;
#[cfg(ability_package_host_reviewed)]
use cerebellum_permissions::permission_scope;
#[cfg(any(
    test,
    ability_fixtures,
    all(target_os = "macos", feature = "desk-probe")
))]
use cerebellum_permissions::permission_scope::correlations::control_flags;
use cerebellum_permissions::{
    ability_grants, agent_grants, cancel_handle::CancelHandle, cingulate_client, computer_grants,
    email_rules, grant_enforcement,
};
#[cfg(any(mail_command_worker, all(any(test, ability_fixtures), mail_reviewed)))]
use cerebellum_permissions::{fleet_permissions, mail_handoffs, mail_leftovers, mail_restart};
use subc_protocol::Frame;

#[cfg(any(test, ability_fixtures))]
use cerebellum_permissions::test_support;
#[cfg(any(test, ability_fixtures))]
type RouteTestHandler = std::sync::Arc<
    dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync,
>;

#[doc(hidden)]
pub mod review_flags;

#[cfg(any(test, ability_fixtures, app_commands_test_support))]
#[doc(hidden)]
pub mod for_tests;

#[cfg(ability_fixtures)]
const FIXTURES_MARKER: &str = "CEREBELLUM_ABILITY_SERVICE_TEST_SUPPORT_V1";
