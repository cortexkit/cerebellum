//! Tests that exercise the desktop through the whole module.

use cerebellum_desktop::computer_capability::*;
use cerebellum_desktop::for_tests::{
    self, element_actions, held_input, keystrokes, quarantine, read_image, read_image_background,
    serialize,
};
use for_tests::app_use::LiveAppUseFixture;
#[cfg(target_os = "linux")]
use for_tests::fronting::FrontingLockFixture;
use for_tests::held_input::*;
use for_tests::keystrokes::FocusRefusalFixture;
#[cfg(windows)]
use for_tests::operator_apps;
#[cfg(target_os = "linux")]
use for_tests::preview;
use for_tests::quarantine::CallWorkFixture;
#[cfg(target_os = "linux")]
use for_tests::quarantine::{QuarantineFixture, WorkerFixture};
use for_tests::read_image_background::PicturePlanFixture;
use for_tests::restore::{ReadHoldFixture, RestoreFixture};
use for_tests::root::*;

#[cfg(target_os = "linux")]
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

#[cfg(target_os = "linux")]
use cerebellum_computer::app_state::image::ImageUnavailable;
use cerebellum_computer::app_state::person::ActsOn;
use cerebellum_computer::app_state::source::AppStateSource;
#[cfg(any(windows, ability_package_host_reviewed))]
use cerebellum_computer::app_state::source::RunningApp;
#[cfg(any(target_os = "linux", ability_package_host_reviewed))]
use cerebellum_computer::capability::ComputerCapability;
use cerebellum_computer::capture::CaptureBackend;
#[cfg(target_os = "linux")]
use cerebellum_computer::platform::{PermissionLiveness, PlatformDriver};
use cerebellum_computer::platform::{SyntheticAction, SyntheticKeyModifiers};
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
mod app_use {
    pub(super) use cerebellum_desktop::for_tests::app_use::LiveAppUse;
}
mod arbiter_actions;
mod booked_keys_tests;
mod bounded_tests;
mod fronting_tests;
#[cfg(target_os = "linux")]
mod linux;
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
    pub(super) use cerebellum_desktop::for_tests::fronting::*;
}
#[cfg(target_os = "macos")]
mod stopped_typing_tests;
#[cfg(target_os = "macos")]
pub(crate) use cerebellum_desktop::for_tests::turn_stop_driver;
#[cfg(windows)]
mod windows_app_state_tests;
