//! Tests that exercise the desktop through the whole module.

use crate::computer_capability::apps::AppRefusal;
use cerebellum_desktop::computer_capability::*;
use cerebellum_desktop::for_tests::{
    self, element_actions, held_input, keystrokes, operator_apps, preview, quarantine, read_image,
    read_image_background, serialize,
};
use for_tests::app_use::LiveAppUseFixture;
use for_tests::cursor::CursorFixture;
#[cfg(target_os = "linux")]
use for_tests::fronting::FrontingLockFixture;
use for_tests::fronting::FrontingReplyFixture;
use for_tests::held_input::*;
use for_tests::keystrokes::FocusRefusalFixture;
use for_tests::preview::{
    PreviewGaugesFixture, PreviewPlaneFixture, PreviewWindowFixture, PreviewWorkerFixture,
};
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
#[cfg(not(windows))]
use cerebellum_computer::app_state::source::InstalledApp;
use cerebellum_computer::app_state::source::{AppStateSource, RunningApp};
use cerebellum_computer::capability::ComputerCapability;
use cerebellum_computer::capture::CaptureBackend;
use cerebellum_computer::dispatch::post_condition::PostCondition;
use cerebellum_computer::dispatch::{DispatchError, WaitEvidence, WaitOutcome, WaitResult};
use cerebellum_computer::platform::vocabulary::validate_capability_result;
use cerebellum_computer::platform::{
    AccessibilityElementName, HeldStateDisposition, SyntheticAction, SyntheticKeyModifiers,
};
#[cfg(target_os = "linux")]
use cerebellum_computer::platform::{PermissionLiveness, PlatformDriver};
use cerebellum_core::activity::ActivityLog;
use cerebellum_core::reply_notes::STATE_TEXT_FIELD;
use cerebellum_permissions::computer_grants::ConsentRefusal;
use quarantine::CallWork;
use serde_json::{json, Value};

#[cfg(ability_package_host_reviewed)]
mod ability_reach {
    use super::*;
    use cerebellum_desktop::for_tests::ability_reach::*;
    mod tests;
}
mod app_launch;
mod app_use;
mod arbiter_actions;
mod booked_keys_tests;
mod bounded_tests;
mod cancel_wire_tests;
mod development_build_tests;
mod foreground_cursor_tests;
mod fronting_tests;
#[cfg(target_os = "linux")]
mod linux;
mod open_app {
    #[cfg(not(windows))]
    use super::*;
    pub(super) use cerebellum_desktop::for_tests::open_app::*;
    #[cfg(not(windows))]
    mod reopen_effect_tests;
}
mod open_app_tests;
mod operator_confirm_tests;
mod outcome_tests;
mod permission_tests;
mod preview_wire_tests;
#[cfg(windows)]
mod release;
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
#[cfg(any(target_os = "macos", windows))]
mod wait_lock_tests;
#[cfg(windows)]
mod windows_app_state_tests;
