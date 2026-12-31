//! Access to the module internals exercised by whole-module test programs.

use std::sync::Arc;

#[cfg(target_os = "linux")]
pub mod linux;
mod terminal;
pub use terminal::TerminalFixture;
pub(crate) mod routes;
pub use crate::computer_grants_wire_tests::install_cards;
#[cfg(target_os = "macos")]
pub use crate::computer_grants_wire_tests::scope_reply;
pub use crate::planes::RouteTestHandler;
pub use crate::runtime::replies::{send_route_error, send_tool_response};
pub use crate::tool_result::encode as encode_tool_result;
pub use crate::tool_result::model_view_problems;

#[cfg(windows)]
pub mod windows_desktop {
    pub use crate::windows_desktop::{
        blocked, dispatchable, with_current_integrity, ELEMENT_ROWS, LAUNCH_ROW, STATE_ROWS,
    };

    pub fn bind_request(planes: &crate::Planes, frame: &subc_protocol::Frame) {
        crate::install_test_bind(&planes.routes, frame);
    }

    pub fn planes_with_review_inputs(
        context: &crate::ComputerCapabilityAdvertisementContext,
    ) -> crate::Planes {
        super::desktop_planes(std::sync::Arc::new(crate::HealthState::new()))
            .with_windows_desktop(context)
    }
}
#[cfg(target_os = "macos")]
pub use routes::consent_planes;
#[cfg(test)]
pub(crate) use routes::management_bound_planes_with_admission_facts;
pub use routes::{bind_content_reader, management_bound_planes};

/// Fixtures use in-memory state and must supply a scripted macOS desktop before serving a call.
pub fn desktop_planes(health: Arc<crate::HealthState>) -> crate::Planes {
    guard_desktop(crate::Planes::with_browser_config_journaling(
        health,
        None,
        crate::JournalPersistence::Isolated,
    ))
}

fn guard_desktop(planes: crate::Planes) -> crate::Planes {
    #[cfg(module_fixtures)]
    let planes = crate::Planes {
        desktop_fixture: true,
        ..planes
    };
    planes
}

pub fn script_desktop_route(planes: &mut crate::Planes, handler: RouteTestHandler) {
    planes.route_test_handler = Some(handler);
}

pub fn route_terminal(frame: subc_protocol::Frame) -> Arc<crate::TerminalArbiter> {
    Arc::new(crate::TerminalArbiter::new(frame))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn desktop_route_identity(
    planes: &crate::Planes,
    channel: u16,
    epoch: u32,
) -> Option<(String, String)> {
    let identity = planes.routes.get(channel, epoch)?.identity;
    Some((identity.conversation_key, identity.agent_project_id))
}

#[cfg(target_os = "macos")]
pub fn bind_plain_reply_reader(planes: &crate::Planes, content_reader: u16, plain_reader: u16) {
    let mut facts = planes.routes.get(content_reader, 1).unwrap();
    facts.consumer_capabilities = vec!["elicitation".into()];
    planes.routes.insert(plain_reader, 1, facts);
}

pub fn with_process_gauges(report: crate::ModuleControlResponse) -> crate::ModuleControlResponse {
    crate::with_process_gauges(report)
}

pub async fn with_terminal<T>(
    terminal: Arc<crate::TerminalArbiter>,
    future: impl std::future::Future<Output = T>,
) -> T {
    crate::terminal_arbiter::scope_call(terminal, future).await
}

#[cfg(ability_package_host_reviewed)]
pub fn begin_scripted_ability_block(terminal: &crate::TerminalArbiter) -> bool {
    terminal.begin_ability_block(crate::fixture_dispatch_witness())
}

pub fn consent_service(
    planes: &crate::Planes,
) -> Option<&Arc<cerebellum_permissions::computer_grants::tests::CardService>> {
    planes.consent_test.as_ref()
}

#[cfg(all(module_fixtures, target_os = "macos"))]
pub(crate) fn assert_not_native_desktop(desktop_fixture: bool) {
    assert!(
        !desktop_fixture,
        "a desktop fixture tried to use the native desktop"
    );
}

#[cfg(any(target_os = "macos", windows))]
pub fn install_substitute_desktop(
    planes: &mut crate::Planes,
    plane: crate::computer_capability::RunningComputerPlane,
    source: Arc<dyn cerebellum_computer::app_state::source::AppStateSource>,
    locked: Option<bool>,
) {
    planes.computer = Ok(Arc::new(
        cerebellum_desktop::for_tests::root::with_substitute_desktop(plane, source, locked),
    ));
}

#[cfg(all(module_fixtures, target_os = "macos"))]
pub(crate) fn assert_substitute_desktop(
    desktop_fixture: bool,
    plane: &crate::computer_capability::RunningComputerPlane,
) {
    assert_not_native_desktop(
        desktop_fixture && !cerebellum_desktop::for_tests::root::has_substitute_desktop(plane),
    );
}

pub fn script_cursor_route(
    planes: &mut crate::Planes,
    cursor: crate::computer_capability::cursor::Coordinator,
    handler: RouteTestHandler,
) {
    planes.cursor_for_test = Some(cursor);
    planes.route_test_handler = Some(handler);
}

pub async fn handle_frame(
    frame: subc_protocol::Frame,
    writer: &tokio::sync::mpsc::Sender<subc_protocol::Frame>,
    planes: &crate::Planes,
) -> Result<bool, crate::ModuleError> {
    crate::handle_frame(frame, writer, planes).await
}

#[cfg(target_os = "macos")]
pub async fn dispatch_desktop_frames<R: tokio::io::AsyncRead + Unpin>(
    input: &mut R,
    tx: tokio::sync::mpsc::Sender<subc_protocol::Frame>,
    planes: crate::Planes,
) -> Result<(), crate::ModuleError> {
    let health = planes.health.clone();
    let clock = health.clock().clone();
    let mut idle = crate::PeriodicIdleWake {
        period: std::time::Duration::from_secs(1),
    };
    crate::run_dispatch_loop(input, &health, &clock, &mut idle, move |frame| {
        let planes = planes.clone();
        let tx = tx.clone();
        async move { crate::handle_frame(frame, &tx, &planes).await }
    })
    .await
}

pub fn consent_context(
    planes: &crate::Planes,
    facts: &crate::AcceptedBindFacts,
    writer: &tokio::sync::mpsc::Sender<subc_protocol::Frame>,
    channel: u16,
    epoch: u32,
) -> crate::computer_grants::ConsentContext {
    crate::consent_context(planes, facts, writer, channel, epoch)
}

#[cfg(target_os = "macos")]
pub fn script_desktop(
    planes: &mut crate::Planes,
    scripted: Arc<crate::computer_capability::ScriptedComputerPlane>,
) {
    planes.computer_for_test = Some(scripted);
}

pub fn app_use_settings(
    view: &subc_protocol::config::ConfigView,
) -> Result<crate::computer_capability::AppUseSettings, String> {
    crate::settings::config_apply(view).map(crate::settings::LiveSettings::app_use_settings)
}

#[cfg(windows)]
pub fn canonical_computer_declarations(
    context: &crate::ComputerCapabilityAdvertisementContext,
) -> (
    Vec<crate::ComputerCapabilityDeclaration>,
    std::collections::BTreeMap<&'static str, crate::ComputerGateOutcome>,
) {
    crate::canonical_computer_declarations(context)
}

#[cfg(all(test, module_fixtures, target_os = "macos"))]
mod desktop_safety {
    use super::*;
    use crate::computer_capability::{NativeComputerPlatformDriver, RunningComputerPlane};

    #[test]
    #[should_panic(expected = "a desktop fixture tried to use the native desktop")]
    fn a_fixture_without_substitute_readers_cannot_enter_the_native_plane() {
        let planes = desktop_planes(Arc::default());
        let plane =
            RunningComputerPlane::with_synthetic_driver(NativeComputerPlatformDriver::default);
        assert_substitute_desktop(planes.desktop_fixture, &plane);
    }

    fn with_substitutes() -> crate::Planes {
        let mut planes = desktop_planes(Arc::default());
        install_substitute_desktop(
            &mut planes,
            RunningComputerPlane::with_synthetic_driver(NativeComputerPlatformDriver::default),
            Arc::new(cerebellum_computer::app_state::source::UnsupportedAppStateSource),
            Some(false),
        );
        planes
    }

    #[test]
    fn substitute_readers_allow_the_normal_serve_arm() {
        let planes = with_substitutes();
        assert_substitute_desktop(planes.desktop_fixture, planes.computer.as_ref().unwrap());
    }

    #[test]
    #[should_panic(expected = "a desktop fixture tried to use the native desktop")]
    fn substitute_readers_do_not_allow_native_capture() {
        let planes = with_substitutes();
        assert_not_native_desktop(planes.desktop_fixture);
    }

    #[test]
    fn desktop_planes_have_no_browser_session_or_admission() {
        let planes = desktop_planes(Arc::default());
        assert!(planes.browser_config.is_none());
        assert!(planes.runtime_browser.is_none());
        assert!(!planes.browser_dispatch_admitted());
    }
}
pub(crate) mod browser_consent;
pub(crate) mod browser_marks;
pub(crate) mod browser_permissions;
pub mod browsers;
pub(crate) mod held_browser;
