//! A narrow seam over macOS frameworks, and nothing else.
//!
//! This crate exists so that `cerebellum-computer` can keep
//! `#![forbid(unsafe_code)]`. That is not a style preference there: it is the
//! crate that owns input policy and dispatch, and `forbid` cannot be overridden
//! from inside a crate, so the guarantee holds for every module in it without
//! anyone having to enforce it. Calling into a C API requires `unsafe`, so raw
//! framework construction and delivery live here and the guarantee stays exact.
//!
//! The bargain only works if this crate stays small and stays dumb. It returns
//! plain framework values, exposes one typed accessibility action request, and
//! makes public CoreGraphics post calls. It decides nothing: not which
//! permissions a capability needs, not whether a grant counts, not what a
//! missing reading implies. Every one of those lives in the platform-neutral
//! code, which is built and tested on every host rather than only on this one.
//!
//! The action request asks an application to invoke one control action that the
//! application itself advertised. Input construction produces owned framework
//! events without targeting them, and each event-post request only forwards one
//! such event. The element actions press a retained element, write its text,
//! and ask an application to become frontmost; whether any of those may happen
//! is decided by the platform-neutral code that calls them.
//!
//! Read anything added here as code that no continuous build can check.

// release-build.sh sets CEREBELLUM_RELEASE_SIGNING_TOPOLOGY_REVISION for the
// compiler, even when its caller forwards feature flags. Those shipped builds
// must exclude the probe's ad-hoc parent identity, which does not seal libraries.
#[cfg(feature = "chrome-for-testing-parent-probe")]
const _: () = assert!(
    option_env!("CEREBELLUM_RELEASE_SIGNING_TOPOLOGY_REVISION").is_none(),
    "chrome-for-testing-parent-probe is forbidden in attested release builds"
);

// Desk-only identifiers must never become identities in a staged release.
#[cfg(feature = "desk-probe")]
const _: () = assert!(
    option_env!("CEREBELLUM_RELEASE_SIGNING_TOPOLOGY_REVISION").is_none(),
    "desk-probe is forbidden in attested release builds"
);

#[cfg(all(
    target_os = "macos",
    any(feature = "ability-pim", feature = "ability-fda")
))]
pub mod ability_store;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
mod apple_events;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub mod apple_mail;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub mod apple_notes;
#[cfg(all(target_os = "macos", feature = "file-acl"))]
pub mod file_acl;
// How it asks again is compiled for unit tests on every host. They use a stand-in
// for the kernel, because a real one can't be made to refuse at will.
#[cfg(all(target_os = "macos", feature = "desk-probe"))]
mod own_process_group;
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
mod worker_threads;
#[cfg(all(target_os = "macos", feature = "desk-probe"))]
pub use own_process_group::start_own_process_group;
// Pure Rust, so its tests run on every host.
pub mod ax_budget;
// The accessibility traversal is compiled for unit tests on every host, so its
// input-bound checks run even where the macOS framework APIs are unavailable.
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
mod accessibility;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
mod applications;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
mod ax_actions;
// Pure Rust, so its tests run on every host.
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
mod ax_focus;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
mod ax_state;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub mod backup;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use applications::{
    application_url_schemes, inspect_running_application, installed_applications, open_application,
    open_application_with_admission, open_application_with_url, open_running_application_with_url,
    request_application_reopen, responsible_pid, running_application_instances,
    workspace_running_applications, ApplicationOpenResult, InstalledApplication,
    InstalledApplicationList, InstalledInventoryFailure, RunningApplicationInstance,
};
#[cfg(target_os = "macos")]
mod code_signing;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
mod console;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
mod control_permission;
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
mod event_tap;
#[cfg(target_os = "macos")]
pub mod inherited_socket;
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
mod input;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
mod keyboard_layout;
#[cfg(target_os = "macos")]
mod kqueue;
#[cfg(target_os = "macos")]
mod launch;
#[cfg(target_os = "macos")]
mod network_sandbox;
#[cfg(target_os = "macos")]
mod passwd;
#[cfg(all(target_os = "macos", feature = "desk-probe"))]
pub mod peer_identity_probe;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub mod photoshop;
#[cfg(any(target_os = "macos", all(unix, test)))]
mod pinned_executable;
#[cfg(target_os = "macos")]
pub use pinned_executable::PinnedExecutable;
#[cfg(any(target_os = "macos", test))]
mod responsibility;
#[cfg(all(target_os = "macos", feature = "desk-probe"))]
pub use responsibility::spawn_disclaimed_and_wait;
#[cfg(any(target_os = "macos", test))]
pub use responsibility::{require_responsibility_disclaim, ResponsibilityDisclaimUnavailable};
#[cfg(all(target_os = "macos", test))]
#[path = "../../cerebellum/src/content_named_fixture.rs"]
mod content_named_fixture;
// Pure geometry, so its tests run on every host. Off macOS only the tests use
// it, and the drawing constants they do not touch would read as dead code.
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod cursor_geometry;
// How a barred target is released or terminated before it runs, within one
// deadline. The decisions make no system calls, so their tests run on every
// host; off macOS only those tests use them.
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod barred_cleanup;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
mod cursor_overlay;
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
mod cursor_schedule;
// Orders reaping the launcher's own children against a generation-checked
// signal. The ordering makes no system calls, so its tests run on every host.
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod child_status;
// Scripted process calls let every host test cleanup when a child exits
// after the launcher's deadline.
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod late_reap;
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod released_cleanup;
// The badge's timings, shared with the module through one source file: this
// crate cannot depend on `cerebellum-computer`, which declares the same file
// as its own module. The module works out each picture's motion with it and
// sends that on the picture line; the helper takes only the entry's phase
// proportions and the idle fade from it, never a length of its own.
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
#[allow(dead_code)]
#[path = "../../cerebellum-computer/src/cursor_timeline.rs"]
mod cursor_timeline;
// Where the background-mode preview sits and where a window point lands in
// it, shared with the module through one source file in the same way: the
// module times the badge's glides inside a preview with the thumbnail sizes
// the helper draws.
#[cfg(all(target_os = "macos", feature = "computer-use"))]
mod macos;
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
#[allow(dead_code)]
#[path = "../../cerebellum-computer/src/preview_layout.rs"]
mod preview_layout;
// The preview's lifetime and line rules are host-neutral, so their tests run
// on every host; the window that draws them is macOS only. Off macOS only the
// tests use it, and the line fields only the drawing reads would read as dead
// code.
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod preview_schedule;
#[cfg(all(target_os = "macos", feature = "computer-use", feature = "desk-probe"))]
pub use ax_actions::{take_frontmost_call_for_probe, FrontmostCallForProbe};
#[cfg(all(target_os = "macos", feature = "computer-use", feature = "desk-probe"))]
pub use cursor_overlay::{
    prepare_app_use_desk_probe, probe_overlay_capture_exclusion, with_app_use_desk_probe_run_loop,
};
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use cursor_overlay::{
    probe_cursor_hide, probe_cursor_motion, probe_cursor_recipient_load, probe_cursor_run_loop,
    probe_preview_hide, reduce_motion, render_cursor_gallery_png, run_agent_cursor, CursorMotion,
    GalleryShot, HideProbe, MotionProbe, OverlayAccent, OverlayColours, OverlayEvent,
    OverlayGesture, OverlayMessage, OverlaySender, PictureTiming, PreviewHideProbe, ProbePass,
    AVATAR_PIXELS,
};
#[cfg(all(target_os = "macos", feature = "computer-use", feature = "desk-probe"))]
pub use macos::dock_overlay_probe;
#[cfg(all(target_os = "macos", feature = "computer-use", feature = "desk-probe"))]
pub use macos::{
    application_is_active_for_probe, take_posts_for_probe, take_window_list_errors_for_probe,
};
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use preview_schedule::{OverlayFrame, OverlayPreview, OverlayPreviewMotion, PreviewFallback};
#[cfg(all(target_os = "macos", feature = "computer-use", feature = "desk-probe"))]
pub use window_image::{
    floating_windows_for_probe, normal_frontmost_window_for_probe, normal_window_order_for_probe,
    FloatingWindow,
};
#[cfg(target_os = "macos")]
mod directory_identity;
#[cfg(all(target_os = "macos", feature = "computer-use", not(test)))]
pub use macos::request_screen_capture_access;
#[cfg(target_os = "macos")]
mod peer_attestation;
#[cfg(target_os = "macos")]
mod process_table;
#[cfg(target_os = "macos")]
mod system_readings;
#[cfg(all(feature = "computer-use", any(test, feature = "test-support")))]
pub mod test_support;
#[cfg(all(
    target_os = "macos",
    feature = "computer-use",
    any(test, feature = "test-support")
))]
pub use input::{detached_event_source_for_test, DetachedEventSourceGuard};
// The record-offset selection is pure and compiled for unit tests on every
// host; the calls into the private framework are macOS-only.
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
mod skylight;
// The rule for which text of a window is read has no system calls, so its tests
// run on every host.
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
mod permission_window;
#[cfg(all(target_os = "macos", feature = "computer-use", feature = "desk-probe"))]
pub use permission_window::permission_window_count_for_probe;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use permission_window::{
    permission_sentences, permission_window_process, preferred_languages, watch_permission_windows,
    PermissionSentence, PermissionWindowEvent, PermissionWindowWatch, PERMISSION_WINDOW_AGENT,
};
#[cfg(all(target_os = "macos", feature = "computer-use"))]
mod window_follow;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use window_follow::{watch_window, AxWindowChange, AxWindowWatch};
#[cfg(all(target_os = "macos", feature = "desk-probe"))]
#[doc(hidden)]
pub mod keyboard_probe_timing;
#[cfg(all(target_os = "macos", feature = "computer-use", feature = "desk-probe"))]
mod picture_probe_timing;
#[cfg(all(target_os = "macos", feature = "computer-use", feature = "desk-probe"))]
mod pointer_probe;
#[cfg(all(target_os = "macos", feature = "computer-use", feature = "desk-probe"))]
pub use picture_probe_timing::{
    begin_picture_timing_for_probe, note_enumeration_purpose_for_probe,
    take_picture_timing_for_probe,
};
#[cfg(all(target_os = "macos", feature = "computer-use"))]
mod vision_text;
// The fail-closed rule is pure Rust, so its tests run on every host; off
// macOS only those tests use it.
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod window_identity;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
mod window_image;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
mod window_list;
#[cfg(all(target_os = "macos", feature = "computer-use", feature = "desk-probe"))]
pub use pointer_probe::{
    pointer_helper_startup_sample, PointerHelperStartupSample, PointerHelperState,
};
#[cfg(all(target_os = "macos", feature = "computer-use", feature = "desk-probe"))]
pub use window_image::{
    current_app_activation_mode_raw, pointer_hit_test_startup_diagnosis,
    pointer_probe_own_window_count, pointer_probe_posting_permitted, prepare_pointer_hit_tests,
};
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use window_image::{
    cursor_position, display_frames, pointer_window_at, visible_window_frame, visible_window_ids,
};
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
mod window_visibility;
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
pub use window_visibility::{VisibilityRule, WindowVisibility};

// The export gate MATCHES the module gate above. `accessibility` compiles off
// macOS under `test` on purpose, so its platform-neutral logic -- cycle
// detection, traversal bounds, name resolution -- stays covered on Linux CI.
// Exporting only on macOS left that module built with no public surface there,
// so items reachable only through these names read as dead code and failed the
// deny-warnings build. Two gates describing one decision have to agree.
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
pub use accessibility::{
    AxAccessibilityTree, AxAction, AxActionError, AxActionOptions, AxActionRequestOutcome,
    AxElement, AxElementName, AxElementNameError, AxElementReadError, AxElementReadFailure,
    AxElementReadback, AxFrame, AxReadError, AxReadOptions, AxReadbackAttribute,
    AxTreeCompleteness,
};
// The entry points themselves call the framework, so they exist only on macOS.
// The TYPES above do not, and that split is what lets the platform-neutral
// logic stay covered on Linux CI while the FFI stays where it belongs.
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use accessibility::{
    accessibility_is_permitted, focused_application_pid, read_accessibility_element,
    read_accessibility_tree, request_accessibility_action, FocusReadError,
};
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use ax_actions::enable_manual_accessibility;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use ax_actions::{
    apple_menu_shortcuts, application_is_hidden, cancel_element, cursor_caret_frame,
    cursor_element_frame, cursor_element_label, cursor_element_window, cursor_focused_window,
    element_at_position, element_enabled, element_facts, element_first_child, element_parent,
    element_selected, element_selected_range, element_text_value, element_window_number,
    focused_element, focused_window, menu_item_shortcut, prepare_frontmost, press_element,
    request_frontmost, request_frontmost_while, select_element_range, show_element_menu,
    watch_addressed_ax_send, window_minimized, window_root_number_until, write_element_text,
    AxElementActionError, AxElementFacts, AxHitScope, AxMenuShortcut, AxTextAttribute,
    PreparedFrontmost,
};
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use control_permission::{control_permission, ControlPermission};
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use manual_accessibility::prepare_manual_accessibility;
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
mod manual_accessibility;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use ax_state::{
    read_app_state, read_app_state_with_menus, read_element_state, AxAppState, AxAppStateBounds,
    AxAppStateError, AxRetainedElement, AxStateElement, AxStateValue,
};
#[cfg(target_os = "macos")]
pub use code_signing::installed_image_identity;
#[cfg(target_os = "macos")]
pub use code_signing::{
    audit_token_satisfies_requirement, bundle_code_requirement_all_architectures,
    bundle_code_satisfies_requirement, bundle_code_signing_identity, code_satisfies_requirement,
    code_satisfies_requirement_blocking, code_signing_identity, current_process_leaf_sha1,
    BundleCodeReading, CodeSigningError, CodeSigningIdentity, RequirementCheck,
};
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use console::{console_user_id, effective_user_id};
#[cfg(target_os = "macos")]
pub use directory_identity::{directory_identity, DirectoryIdentity, DirectoryIdentityError};
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use event_tap::{uptime_now_ns, SessionEventTap};
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
pub use event_tap::{SessionEvent, SessionEventTapError};
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use input::{
    event_post_access, heartbeat_marker_event, horizontal_scroll_wheel_event,
    input_monitoring_access, key_code_events, key_combination_events, listen_event_is_permitted,
    mouse_click_events, mouse_drag_events, mouse_move_event, mouse_move_event_from_private_source,
    scroll_wheel_event, seconds_since_last_deliberate_input, seconds_since_last_input,
    text_input_events,
};
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
pub use input::{
    EventPoint, EventSourceStateTable, InputEventConstructionError, InputMonitoringAccess,
    KeyModifiers, ScrollUnit, VirtualKey,
};
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use keyboard_layout::{
    enabled_keyboard_layout_characters, input_method_is_enabled, input_method_layout_characters,
    input_source_follows_document, keyboard_layout_characters, keyboard_layout_identifier,
    on_screen_window_layers, window_owners, LAYOUT_KEY_CODES, LAYOUT_STATES,
};
#[cfg(all(target_os = "macos", feature = "computer-use", feature = "desk-probe"))]
pub use keyboard_layout::{keyboard_layout_is_enabled_for_probe, select_keyboard_layout_for_probe};
#[cfg(target_os = "macos")]
pub use launch::{
    executed_image_identity, process_descriptors, spawn_barred, spawn_barred_cursor,
    spawn_barred_socket, spawn_barred_stdin, spawn_barred_stdout_until, spawn_barred_until,
    terminate_exact_generation, BarredChild, ExecutedImageIdentity, ImageIdentityError,
    ProcessControlError, ProcessGeneration, ReleasedChild, SpawnError, TerminationOutcome,
};
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use macos::fronted_visibility::unobscured_window_visibility;
#[cfg(all(target_os = "macos", feature = "computer-use", feature = "desk-probe"))]
pub use macos::responsible_desk_identity;
#[cfg(all(
    target_os = "macos",
    feature = "computer-use",
    any(test, feature = "test-support")
))]
pub use macos::ScriptedVisibility;
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use macos::{
    activate_application, activate_application_while, application_bundle_path, capture_window,
    capture_window_fenced, capture_window_owned_by, encode_png, enumerate_windows,
    establish_window_server_connection, frontmost_process_id, hardware_uuid, is_off_main_thread,
    post_event_at_hid_tap_for_measurement, post_event_globally, post_event_to_pid,
    prepare_window_capture, responsible_process, running_application_name, running_applications,
    screen_capture_is_permitted, screen_is_locked, CaptureError, CaptureSourceRect,
    CgEventPostCall, FrontedVisibilityPrepareError, FrontedWindowProof, OverlayExemption,
    OverlayRefusal, OwnedCgEvent, PreparedFrontedVisibility, PreparedWindowCapture, RawCapture,
    RawWindow, RunningApplication, SystemOverlay,
};
#[cfg(all(feature = "computer-use", any(target_os = "macos", test)))]
pub use manual_accessibility::{ManualAccessibility, ManualAccessibilityScope};
#[cfg(target_os = "macos")]
pub use network_sandbox::{apply_helper_sandbox, HelperSandbox};
#[cfg(target_os = "macos")]
pub use passwd::home as user_home_for_uid;
#[cfg(target_os = "macos")]
pub use peer_attestation::{
    local_socket_peer_audit_token, local_socket_peer_pid, parent_peer_satisfies_requirement,
    parent_satisfies_chrome_requirement, peer_satisfies_requirement, ParentPeerError,
    ProcessRequirementError, CHROME_PARENT_REQUIREMENT,
};
#[cfg(all(target_os = "macos", feature = "chrome-for-testing-parent-probe"))]
pub use peer_attestation::{
    parent_satisfies_chrome_for_testing_probe_requirement, CHROME_FOR_TESTING_PARENT_PROBE_VERSION,
};
#[cfg(target_os = "macos")]
pub use process_table::{
    all_process_ids, host_name, process_arguments, process_executable_path, process_owner,
    process_start_time, process_start_time_micros, ProcessArguments, ProcessOwner,
    ProcessStartTime,
};
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use skylight::{
    keyboard_auth_available, post_key_to_pid, post_single_key_to_pid, post_single_key_to_pid_after,
    skylight_available, OwnedKeyEvent, PostResult,
};
#[cfg(target_os = "macos")]
pub use system_readings::{macos_major_version, macos_version, system_time_zone_name};
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use vision_text::{
    detect_picture_rectangles, recognize_picture_text, VisionQuad, VisionTextLine, VisionTextPass,
};
#[cfg(all(target_os = "macos", feature = "computer-use"))]
pub use window_image::{
    encode_scaled_jpeg, frontmost_window_id, process_window_counts, register_cursor_generation,
    topmost_window_at, visible_cursor_point, window_visibility, window_visibility_decision,
    ProcessWindowCounts,
};
#[cfg(all(target_os = "macos", feature = "computer-use", feature = "desk-probe"))]
pub use window_image::{
    observe_window_overlap_for_probe, sample_window_overlap_for_probe, WindowOverlapSample,
};
