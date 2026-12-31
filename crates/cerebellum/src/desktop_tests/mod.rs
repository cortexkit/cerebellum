//! Tests that exercise the desktop through the whole module.

use cerebellum_desktop::computer_capability::*;
use cerebellum_desktop::for_tests::{self, quarantine};
use for_tests::quarantine::CallWorkFixture;

use std::sync::Arc;
use std::time::Duration;

#[cfg(target_os = "linux")]
use cerebellum_computer::app_state::image::ImageUnavailable;
#[cfg(ability_package_host_reviewed)]
use cerebellum_computer::app_state::source::RunningApp;
#[cfg(ability_package_host_reviewed)]
use cerebellum_computer::capability::ComputerCapability;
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
#[path = "retained_fronting.rs"]
mod fronting_tests;
mod operator_confirm_tests;
mod permission_tests;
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
pub(crate) use cerebellum_desktop::for_tests::turn_stop_driver;
