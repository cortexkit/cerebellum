//! Tests that exercise the desktop through the whole module.

mod app_use;
mod cancel_wire_tests;
mod development_build_tests;
mod foreground_cursor_tests;
#[cfg(not(windows))]
mod open_app {
    pub(super) use cerebellum_desktop::for_tests::open_app::*;
    mod reopen_effect_tests;
}
mod open_app_tests;
mod outcome_tests;
mod preview_wire_tests;
mod refusal_text_tests;
#[cfg(windows)]
mod release;
#[cfg(any(target_os = "macos", windows))]
mod wait_lock_tests;
