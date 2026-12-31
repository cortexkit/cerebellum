mod result_schemas;
#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    all(windows, windows_agent_browser_reviewed)
))]
pub(crate) mod startup;
mod vault;

#[test]
fn a_closed_handoff_window_is_recorded_as_interrupted() {
    assert_eq!(
        crate::handoff_ending(crate::browser_session::HandoffOutcome::WindowClosed),
        crate::journal::call_records::HandoffEnding::HandoffInterrupted,
    );
}
mod browser_choice;
#[path = "login_capture/tests.rs"]
mod capture;
#[cfg(unix)]
mod login_import;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod off_start;
mod refusals;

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
#[cfg(any(target_os = "linux", all(windows, windows_agent_browser_reviewed)))]
#[path = "browser_choice/native_tests.rs"]
mod native_tests;
#[cfg(all(windows, windows_agent_browser_reviewed))]
#[path = "browser_choice/windows/tests.rs"]
pub(crate) mod windows_choice;
#[cfg(all(windows, windows_agent_browser_reviewed))]
mod windows_health;
#[cfg(all(windows, windows_agent_browser_reviewed))]
#[path = "windows_launch/real_browser_tests.rs"]
mod windows_real;
#[cfg(windows)]
mod windows_rebind;
#[cfg(all(windows, windows_agent_browser_reviewed))]
mod windows_startup;
