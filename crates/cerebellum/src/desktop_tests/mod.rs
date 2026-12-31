//! Tests that exercise the desktop through the whole module.

use cerebellum_desktop::computer_capability::*;
use cerebellum_desktop::for_tests::{
    self, element_actions, held_input, keystrokes, quarantine, serialize,
};
#[cfg(target_os = "linux")]
use for_tests::fronting::FrontingLockFixture;
#[cfg(windows)]
use for_tests::operator_apps;
#[cfg(target_os = "linux")]
use for_tests::preview;
use for_tests::quarantine::CallWorkFixture;
#[cfg(target_os = "linux")]
use for_tests::quarantine::{QuarantineFixture, WorkerFixture};
use for_tests::root::*;

#[cfg(target_os = "linux")]
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

#[cfg(target_os = "linux")]
use cerebellum_computer::app_state::image::ImageUnavailable;
use cerebellum_computer::app_state::person::ActsOn;
#[cfg(windows)]
use cerebellum_computer::app_state::source::AppStateSource;
#[cfg(any(windows, ability_package_host_reviewed))]
use cerebellum_computer::app_state::source::RunningApp;
#[cfg(any(target_os = "linux", ability_package_host_reviewed))]
use cerebellum_computer::capability::ComputerCapability;
#[cfg(target_os = "linux")]
use cerebellum_computer::platform::{
    PermissionLiveness, PlatformDriver, SyntheticAction, SyntheticKeyModifiers,
};
#[cfg(target_os = "linux")]
use cerebellum_core::activity::ActivityLog;
use quarantine::CallWork;
use serde_json::{json, Value};

#[cfg(ability_package_host_reviewed)]
mod ability_reach {
    use super::*;
    use cerebellum_desktop::for_tests::ability_reach::*;
    mod tests;
}
mod app_launch;
mod arbiter_actions;
mod booked_keys_tests;
mod bounded_tests;
#[path = "retained_fronting.rs"]
mod fronting_tests;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(ability_package_host_reviewed)]
mod open_app {
    pub(super) use cerebellum_desktop::for_tests::open_app::*;
}
mod operator_confirm_tests;
mod permission_tests;
#[cfg(target_os = "macos")]
mod serialize_tests;
mod read_state {
    #[cfg(target_os = "linux")]
    use super::*;
    #[cfg(target_os = "linux")]
    use for_tests::read_image::ImageReadPlan;
    mod picture_text {
        #[cfg(target_os = "linux")]
        use super::*;
        #[cfg(target_os = "linux")]
        use cerebellum_desktop::for_tests::picture_text::*;
        #[cfg(target_os = "linux")]
        mod custody_tests;
        mod terminal_wait;
    }
}
mod restore {
    use super::*;
    use cerebellum_core::call::TerminalCause;
    use cerebellum_desktop::computer_capability::restore::*;
    use cerebellum_desktop::for_tests::restore::*;
    mod restore_slot_tests;
}
mod fronting {
    pub(super) use cerebellum_desktop::computer_capability::fronting::*;
}
#[cfg(target_os = "macos")]
mod stopped_typing_tests;
#[cfg(target_os = "macos")]
pub(crate) use cerebellum_desktop::for_tests::turn_stop_driver;
#[cfg(windows)]
mod windows_app_state_tests;
