mod browser_choice;
#[path = "login_capture/tests.rs"]
mod capture;
#[cfg(any(target_os = "linux", all(windows, windows_agent_browser_reviewed)))]
#[path = "browser_choice/native_tests.rs"]
mod native_tests;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod off_start;
mod refusals;
mod result_schemas;
#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    all(windows, windows_agent_browser_reviewed)
))]
mod startup;
mod vault;
#[cfg(all(windows, windows_agent_browser_reviewed))]
#[path = "browser_choice/windows/tests.rs"]
mod windows_choice;
#[cfg(all(windows, windows_agent_browser_reviewed))]
mod windows_health;
#[cfg(all(windows, windows_agent_browser_reviewed))]
#[path = "windows_launch/real_browser_tests.rs"]
mod windows_real;
#[cfg(all(windows, windows_agent_browser_reviewed))]
mod windows_startup;
