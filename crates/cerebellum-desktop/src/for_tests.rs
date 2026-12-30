//! Desktop fixtures used by the module's tests.

use crate::computer_capability;

pub mod actions {
    pub use super::computer_capability::element_actions::wait_for_badge;
    pub use super::computer_capability::takeover::require_app_grant;
}

#[cfg(target_os = "macos")]
pub mod turn_stop_driver {
    pub use super::computer_capability::turn_stop_driver::{Driver, Sequence};
}

pub mod cursor {
    pub use super::computer_capability::cursor::fixtures::*;
}

pub mod release {
    #[cfg(windows)]
    pub use crate::runtime::release::fixtures::windows_review_bindings;
    pub use crate::runtime::release::{release_inputs_from_build_bindings, BuildReleaseBindings};
}

pub mod read_image {
    pub use super::computer_capability::read_image::{capture, ImageReadPlan, ImageReadTrace};
}

pub mod read_image_background {
    pub use super::computer_capability::read_image_background::fixtures::PicturePlanFixture;
    pub use super::computer_capability::read_image_background::{capture, PicturePlan};
}

pub mod windows_identity_card {
    pub use super::computer_capability::windows_identity_card::{
        package_card_name, package_provenance, program_card_name, program_provenance,
    };
}

pub mod app_launch {
    pub use super::computer_capability::app_launch::{
        apply_open_app_resume_evidence, resume_failure_reply,
    };
    pub use super::computer_capability::app_launch::{
        CreationCleanup, LaunchPermit, WindowsLaunch,
    };

    pub mod creation {
        pub use super::super::computer_capability::app_launch::creation::fixtures::*;
        pub use super::super::computer_capability::app_launch::creation::{
            CreateError, CreationWaiter, DaemonCreation,
        };
        pub use super::super::computer_capability::app_launch::in_job::fixtures::*;
        pub use super::super::computer_capability::app_launch::in_job::InJobLaunch;
        pub use super::super::computer_capability::call::DesktopCall;
    }
}

pub mod root {
    pub use super::computer_capability::chord_blocked_refusal;
    pub use super::computer_capability::fixtures::*;
    pub use super::computer_capability::parse_read_state_request;
    pub use super::computer_capability::parse_synthetic_request;
    pub use super::computer_capability::read_state::picture_text::PictureTextWorkerTest;
    pub use super::computer_capability::screen_locked_reply;
    pub use super::computer_capability::served_request_fields;
    pub use super::computer_capability::settle_held_input;
    pub use super::computer_capability::synthetic_dispatch_refusal;
    pub use super::computer_capability::synthetic_success_reply;
    pub use super::computer_capability::synthetic_wire_envelope;
    pub use super::computer_capability::target_resolution::display_app;
    pub use super::computer_capability::target_resolution::match_target_name;
    pub use super::computer_capability::target_resolution::TargetSyntax;
    pub use super::computer_capability::wait_reply::cancelled_before_polling_reply;
    pub use super::computer_capability::wait_reply::wait_indeterminate_reply;
    pub use super::computer_capability::wait_reply::wait_wire_reply;
    #[cfg(target_os = "macos")]
    pub use super::computer_capability::ScriptedComputerPlane;
    pub use super::computer_capability::MAX_WAIT_TIMEOUT_MS;
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod future_size_tests {
    pub use super::computer_capability::future_size_tests::sizes;
}

#[cfg(ability_package_host_reviewed)]
pub mod ability_reach {
    pub use super::computer_capability::ability_reach::ability_app_target;
    pub use super::computer_capability::ability_reach::filter_ability_apps;
    pub use super::computer_capability::ability_reach::installed_identity;
    pub use super::computer_capability::ability_reach::ProcessCheck;
    pub use super::computer_capability::ability_reach::ReachTarget;
    #[cfg(ability_package_host_reviewed)]
    pub use super::computer_capability::ability_reach::REACH_BOUND;
}

pub mod app_use {
    pub use super::computer_capability::app_use::fixtures::LiveAppUseFixture;
    pub use super::computer_capability::app_use::resolve;
    pub use super::computer_capability::app_use::LiveAppUse;
    pub use super::computer_capability::app_use::SUMMARY;
}

pub mod fronting {
    pub use super::computer_capability::fronting::boxed_hooks;
    pub use super::computer_capability::fronting::decide_with_restore_budget;
    pub use super::computer_capability::fronting::fixtures::*;
    pub use super::computer_capability::fronting::front_one_way;
    pub use super::computer_capability::fronting::held_input_confirmed;
    pub use super::computer_capability::fronting::hooked_fronting;
    pub use super::computer_capability::fronting::not_fronted_reply;
    pub use super::computer_capability::fronting::Fronting;
    pub use super::computer_capability::fronting::FrontingLock;
    pub use super::computer_capability::fronting::HookedEnd;
    pub use super::computer_capability::fronting::OneWayFront;
    pub use super::computer_capability::fronting::PrepareStop;
    pub use super::computer_capability::fronting::Purpose;
    pub use super::computer_capability::fronting::Restore;
    pub use super::computer_capability::fronting::SecondFront;
    pub use super::computer_capability::fronting::REFUSE_NEXT_RESTORE_THREAD;
}

pub mod held_input {
    pub use super::computer_capability::held_input::fixtures::*;
    pub use super::computer_capability::held_input::held_input_unconfirmed_reply;
    pub use super::computer_capability::held_input::HeldInput;
    pub use super::computer_capability::held_input::HeldPress;
    pub use super::computer_capability::held_input::HeldRoute;
    pub use super::computer_capability::held_input::{
        release_booked_one, release_one_observed, release_pending,
    };
}

pub mod element_actions {
    pub use super::computer_capability::element_actions::add_effect_result_line;
    pub use super::computer_capability::element_actions::add_no_observed_diff;
    pub use super::computer_capability::element_actions::person_check_before_action;
    pub use super::computer_capability::element_actions::point_in_another_window_reply;
    #[cfg(target_os = "macos")]
    pub use super::computer_capability::element_actions::press_under_call;
    pub use super::computer_capability::element_actions::settle_scripted_view;
    pub use super::computer_capability::element_actions::state_changed_by_person_reply;
    pub use super::computer_capability::element_actions::ElementEffects;
    pub use super::computer_capability::element_actions::ElementReadback;
    pub use super::computer_capability::element_actions::PersonCheck;
    pub use super::computer_capability::element_actions::PersonWatch;
}

pub mod keystrokes {
    pub use super::computer_capability::keystrokes::await_typed_text;
    pub use super::computer_capability::keystrokes::dispatch_refusal_reply;
    pub use super::computer_capability::keystrokes::fixtures::{typed_part, FocusRefusalFixture};
    pub use super::computer_capability::keystrokes::needs_foreground_reply;
    pub use super::computer_capability::keystrokes::typed_text_arrived;
    pub use super::computer_capability::keystrokes::FocusRefusal;
    pub use super::computer_capability::keystrokes::TargetFocus;
    pub use super::computer_capability::keystrokes::{post_call_made, refused_before_posting};
}

pub mod operator_apps {
    pub use super::computer_capability::development_build_snapshot;
    pub use super::computer_capability::operator_apps::driver_named_by;
    pub use super::computer_capability::operator_apps::drives_development_builds;
    pub use super::computer_capability::operator_apps::identity_blocked;
    pub use super::computer_capability::operator_apps::operator_program;
    pub use super::computer_capability::operator_apps::refusal;
    pub use super::computer_capability::operator_apps::title_names_operator_app;
    pub use super::computer_capability::operator_apps::unreadable_program_location;
    pub use super::computer_capability::operator_apps::Lookup;
    pub use super::computer_capability::operator_apps::BOUND_DRIVER;
    pub use super::computer_capability::operator_apps::RELEASE_TEAM_ID;
    pub use super::computer_capability::operator_apps::REVIEW_COPY_DRIVER;
}

pub mod open_app {
    #[cfg(windows)]
    pub use super::computer_capability::open_app::fixtures::*;
    pub use super::computer_capability::open_app::BEFORE_OPEN_APP_EFFECT;
    #[cfg(any(target_os = "macos", windows))]
    pub use crate::open_app_history::fixtures::*;
}

#[cfg(windows)]
pub mod windows_identity {
    pub use crate::computer_capability::windows_identity::{
        app_identity, blocked, card_name, grant_for_pid, provenance, resolve_in_inventory,
        resolve_target, running_code, unreadable,
    };
}

pub mod preview {
    pub use super::computer_capability::preview::diagnostics::PreviewGauges;
    pub use super::computer_capability::preview::fixtures::*;
    pub use super::computer_capability::preview::CaptureJob;
    pub use super::computer_capability::preview::NoFrameReason;
    pub use super::computer_capability::preview::PreviewCapturer;
    pub use super::computer_capability::preview::PreviewJpeg;
    pub use super::computer_capability::preview::PreviewPlane;
    pub use super::computer_capability::preview::PreviewRequest;
    pub use super::computer_capability::preview::PreviewWindow;
    pub use super::computer_capability::preview::PreviewWorker;
    pub use super::computer_capability::preview::ShowOutcome;
    pub use super::computer_capability::preview::WindowVisibilityRead;
}

pub mod quarantine {
    pub use super::computer_capability::quarantine::capacity_exhausted_reply;
    pub use super::computer_capability::quarantine::fixtures::*;
    pub use super::computer_capability::quarantine::stopped_before_dispatch_reply;
    pub use super::computer_capability::quarantine::target_busy_reply;
    pub use super::computer_capability::quarantine::ArbiterGate;
    pub use super::computer_capability::quarantine::CallWork;
    pub use super::computer_capability::quarantine::ExecutionQuarantine;
}

pub mod serialize {
    #[cfg(target_os = "macos")]
    pub use super::computer_capability::serialize::fixtures::*;
    pub use super::computer_capability::serialize::refused_in_queue;
    pub use super::computer_capability::serialize::Serializer;

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub fn queued_positions(serializer: &Serializer, count: usize) -> bool {
        crate::computer_capability::fixtures::queued_positions(serializer, count)
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub fn entered_positions(
        serializer: &Serializer,
    ) -> Vec<cerebellum_core::journal::ComputerOrderRecord> {
        crate::computer_capability::fixtures::entered_positions(serializer)
    }
}

pub mod permissions {
    pub use super::computer_capability::permissions::fixtures::PermissionReadingsFixture;
    pub use super::computer_capability::permissions::live_for_test;
    pub use super::computer_capability::permissions::running_accessibility_pane_name;
    pub use super::computer_capability::permissions::CallPermissions;
}

#[cfg(target_os = "linux")]
pub mod linux {
    #[cfg(target_os = "linux")]
    pub use super::computer_capability::linux::driver_for_scripted_app_state;
    pub use super::computer_capability::linux::fixtures::*;
    pub use super::computer_capability::linux::keyboard_dispatch_refusal;
    pub use super::computer_capability::linux::launch_failure;
    pub use super::computer_capability::linux::launch_settle_reply;
    pub use super::computer_capability::linux::prove_accessibility_daemon;
    pub use super::computer_capability::linux::require_daemon_pid_namespace;
    pub use super::computer_capability::linux::select_inventory_app;
    pub use super::computer_capability::linux::semantic_element_refusal;
    pub use super::computer_capability::linux::semantic_read_refusal;
    pub use super::computer_capability::linux::DaemonReadings;
    pub use super::computer_capability::linux::KeyboardCheckpoint;
    pub use super::computer_capability::linux::LinuxSession;
    pub use super::computer_capability::linux::PictureFrontTest;
    pub use super::computer_capability::linux::SessionReading;
    pub use super::computer_capability::linux::TestKeyboardCheckpoint;
    pub use super::computer_capability::linux::WriteTimingForTest;
    pub use super::computer_capability::linux::X11ProofForTest;
    pub use super::computer_capability::linux::SESSION_READ_LIMIT;
}

pub mod picture_text {
    pub use super::computer_capability::read_state::picture_text::observe_during_wait;
    pub use super::computer_capability::read_state::picture_text::observe_stop;
    pub use super::computer_capability::read_state::picture_text::recognize;
    pub use super::computer_capability::read_state::picture_text::released_picture_is_eligible;
    pub use super::computer_capability::read_state::picture_text::reread_numbered_shell;
    pub use super::computer_capability::read_state::picture_text::route_allows_picture_text;
    pub use super::computer_capability::read_state::picture_text::stop_is_clear;
    pub use super::computer_capability::read_state::picture_text::supplement_released_picture;
    pub use super::computer_capability::read_state::picture_text::tests::{
        assert_slot_empty, dispatch_end, released_picture, returns_now, Fixture, Passes, IMAGE_ID,
    };
    pub use super::computer_capability::read_state::picture_text::PictureTextJobTest;
    pub use super::computer_capability::read_state::picture_text::PictureTextTestRecorder;
    pub use super::computer_capability::read_state::picture_text::PictureTextWorkerTest;
    pub use super::computer_capability::read_state::picture_text::PublicationPause;
    pub use super::computer_capability::read_state::picture_text::RecognitionTimingTest;
    pub use super::computer_capability::read_state::picture_text::SyntheticCapture;
    pub use super::computer_capability::read_state::picture_text::MAX_RECOGNITION_TIME;
    pub use super::computer_capability::read_state::synthetic_legacy_read_backend;
}

pub mod picture_slot {
    pub use super::computer_capability::picture_slot::fixtures::*;
    pub use super::computer_capability::picture_slot::set_picture_text;
    pub use super::computer_capability::picture_slot::PICTURE_TEXT_TEST;
    pub use super::computer_capability::picture_slot::PICTURE_TEXT_TEST_BASE_PADDING;
}

pub use crate::computer_capability::booked_keys_tests::Script as ScriptedBookedKeys;
#[cfg(target_os = "macos")]
pub use crate::computer_capability::serialize::reserve_arrival_on_script;

pub mod restore {
    pub use crate::computer_capability::restore::fixtures::*;
    pub use crate::computer_capability::restore::late_fronting::{
        cancel_late_fronting_target, hold_pending_watch_for_test, hold_watch_for_test,
    };
    #[cfg(target_os = "linux")]
    pub use crate::computer_capability::restore::late_fronting::{
        x11_watch_stop_for_test, X11WatchObserver,
    };
}
