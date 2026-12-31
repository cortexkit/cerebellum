#[test]
fn a_closed_handoff_window_is_recorded_as_interrupted() {
    assert_eq!(
        crate::handoff_ending(crate::browser_session::HandoffOutcome::WindowClosed),
        crate::journal::call_records::HandoffEnding::HandoffInterrupted,
    );
}
#[cfg(unix)]
mod login_import;

#[path = "browser/agent_enforcement_tests.rs"]
mod agent_enforcement_tests;
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[path = "browser_launch_service/automatic/tests.rs"]
mod automatic;
#[path = "browser/codemode_tests.rs"]
mod codemode_tests;
#[cfg(target_os = "macos")]
#[path = "browser/navigation/native_select_tests.rs"]
mod native_select_tests;
#[cfg(windows)]
mod windows_rebind;
