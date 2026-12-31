//! Desktop application reading, actuation and focus restoration.

#![forbid(unsafe_code)]

pub use cerebellum_core::action_result_line;
pub mod computer_capability;
pub mod open_app_history;
pub mod runtime;

#[cfg(any(test, desktop_fixtures))]
pub mod for_tests;

#[cfg(desktop_fixtures)]
const FIXTURES_MARKER: &str = "CEREBELLUM_DESKTOP_TEST_SUPPORT_V1";

#[cfg(any(test, desktop_fixtures))]
mod test_support {
    include!("../../cerebellum/tests/it/support/hang_guard.rs");
}
