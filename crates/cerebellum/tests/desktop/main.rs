//! Tests that exercise the desktop through the whole module.

mod app_use;
mod cancel_wire_tests;
mod development_build_tests;
mod foreground_cursor_tests;
mod fronting {
    pub(super) use cerebellum_desktop::computer_capability::fronting::*;
    pub(super) use cerebellum_desktop::for_tests::fronting::*;
}
mod fronting_tests;
use cerebellum_desktop::computer_capability::image_freshness;
use cerebellum_desktop::for_tests::picture_text::PictureTextWorkerTest;
#[cfg(target_os = "macos")]
use cerebellum_desktop::for_tests::turn_stop_driver;
use cerebellum_desktop::for_tests::{
    held_input, keystrokes, quarantine, read_image, read_image_background,
};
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
