//! A narrow seam over Windows process, pipe, window, and filesystem primitives.
//!
//! This crate exists so platform-neutral crates can keep their exact
//! `#![forbid(unsafe_code)]` boundary. It reports raw operating-system readings
//! and holds raw process references; callers decide what those readings mean.
//!
//! Keep additions small and mechanical. This is the auditable place for Windows
//! calls, not a place to move application policy.

#![cfg_attr(
    all(windows, not(feature = "bridge-test-identities")),
    doc = "\nA normal build does not expose the fixture pipe constructor.\n\n```compile_fail,E0432\nuse cerebellum_windows::create_test_pipe_instance_default_security;\n```"
)]

// Windows APIs and their raw handles exist only on Windows. Keeping this module
// and its public surface behind the same gate makes other hosts build an empty
// library rather than a pretend implementation.
#[cfg(any(target_os = "windows", test))]
mod accessibility;
#[cfg(windows)]
mod awake_time;
#[cfg(windows)]
pub use awake_time::unbiased_interrupt_time;
#[cfg(windows)]
mod browser_image;
#[cfg(windows)]
mod browser_session_facts;
#[cfg(windows)]
mod capture_facts;
#[cfg(windows)]
mod component_system;
#[cfg(windows)]
mod daemon_app_facts;
#[cfg(windows)]
pub use daemon_app_facts::{
    clone_daemon_process, daemon_app_handle_facts, resume_daemon_thread, terminate_daemon_process,
    wait_for_daemon_process_exit, DaemonAppHandleFacts,
};
#[cfg(all(windows, feature = "desk-probe", not(debug_assertions)))]
compile_error!("desk-probe is forbidden in Windows release builds");
#[cfg(all(windows, feature = "desk-probe", debug_assertions))]
#[doc(hidden)]
pub use capture_facts::{take_desk_capture_closes, DeskCaptureClose};
#[cfg(all(windows, feature = "desk-probe", debug_assertions))]
#[doc(hidden)]
pub mod desk_trace;
#[cfg(all(windows, feature = "desk-probe", debug_assertions))]
#[doc(hidden)]
#[macro_export]
macro_rules! desk_step {
    ($name:expr, $result:expr) => {
        $crate::desk_trace::Step::start($name).result($result)
    };
}
#[cfg(all(windows, not(all(feature = "desk-probe", debug_assertions))))]
#[doc(hidden)]
#[macro_export]
macro_rules! desk_step {
    ($name:expr, $result:expr) => {
        $result
    };
}
#[cfg(all(windows, feature = "desk-probe", debug_assertions))]
#[doc(hidden)]
#[macro_export]
macro_rules! desk_note {
    ($name:expr, $($detail:tt)*) => {
        $crate::desk_trace::Step::start($name).detail(format_args!($($detail)*))
    };
}
#[cfg(all(windows, not(all(feature = "desk-probe", debug_assertions))))]
#[doc(hidden)]
#[macro_export]
macro_rules! desk_note {
    ($name:expr, $($detail:tt)*) => {{}};
}
#[cfg(windows)]
mod devtools_pipe;
#[cfg(windows)]
mod dll_search;
#[cfg(all(windows, any(test, all(feature = "desk-probe", debug_assertions))))]
mod extended_attributes;
#[cfg(windows)]
mod file_identity;
#[cfg(windows)]
mod foreground_events;
#[cfg(windows)]
mod hot_key;
#[cfg(windows)]
pub mod identity;
#[cfg(windows)]
mod image_file_facts;
#[cfg(windows)]
mod image_namespace;
#[cfg(windows)]
mod input_facts;
#[cfg(all(
    windows,
    any(
        test,
        feature = "spawn-test-fixtures",
        all(feature = "desk-probe", debug_assertions)
    )
))]
mod junction_fixture;
#[cfg(windows)]
mod keyboard_layout;
#[cfg(windows)]
mod launch_facts;
#[cfg(any(windows, test))]
mod launch_reply_slots;
#[cfg(windows)]
mod message_pump;
#[cfg(windows)]
mod named_pipe;
#[cfg(windows)]
mod named_pipe_server;
#[cfg(windows)]
mod ocr;
#[cfg(windows)]
mod package_facts;
#[cfg(any(windows, test))]
mod path_names;
#[cfg(any(windows, test))]
mod pe_product;
#[cfg(all(windows, any(test, feature = "picture-text-fixture")))]
mod picture_text_fixture;
#[cfg(windows)]
mod pointer_facts;
#[cfg(windows)]
pub mod process;
#[cfg(windows)]
mod process_readings;
#[cfg(windows)]
mod process_rights;
#[cfg(windows)]
mod registration;
#[cfg(windows)]
pub use registration::{
    LaunchReplies, LaunchSupport, PreparedCreate, RegistrationHandoff, RegistrationReader,
    SentCreate, SettlementFrame,
};
#[cfg(windows)]
pub use subc_client_rs::app_launch::SuspendedApp;
#[cfg(windows)]
pub use subc_protocol::session::AppLaunchOutcome;
#[cfg(windows)]
pub mod profile_fs;
#[cfg(windows)]
mod program_names;
#[cfg(windows)]
mod raw_input;
#[cfg(windows)]
pub use raw_input::{
    last_raw_input_tick, performance_counter, performance_frequency, raw_input_key_down,
    raw_input_unlock_without_press, DesktopNotice, RawInputKeys, RawInputReadings, RawInputSink,
};
#[cfg(all(windows, feature = "desk-probe", debug_assertions))]
#[doc(hidden)]
pub use raw_input::{SampledPacket, SinkMeterReading, SinkSample};
#[cfg(all(windows, feature = "desk-probe", debug_assertions))]
#[doc(hidden)]
pub mod raw_input_probe;
#[cfg(windows)]
mod registry_values;
#[cfg(all(windows, feature = "spawn-test-fixtures"))]
mod restart_manager_fixture;
#[cfg(any(target_os = "windows", test))]
mod session;
#[cfg(all(windows, any(test, all(feature = "desk-probe", debug_assertions))))]
mod session_drive_fixture;
#[cfg(windows)]
mod signer_facts;
#[cfg(windows)]
pub mod spawn;
#[cfg(test)]
mod test_desktop;
#[cfg(target_os = "windows")]
mod token_facts;
#[cfg(windows)]
mod window_identity_facts;
#[cfg(any(target_os = "windows", test))]
mod window_list;
#[cfg(windows)]
mod window_state_facts;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(windows)]
pub mod writability;

#[cfg(windows)]
pub use accessibility::scoped::{
    with_scoped_uia, with_scoped_uia_while, ScopedUia, UiaElementRef, UiaPatterns,
};
#[cfg(target_os = "windows")]
pub use accessibility::{
    invoke_accessibility_element, read_accessibility_tree, AccessibilityInvokeBounds,
    AccessibilityInvokeError, AccessibilityInvokeOutcome, AccessibilityReadBounds,
    AccessibilityReadFailure, UiaAccessibilityTree, UiaControlTypeAndName, UiaElement,
    UiaElementIdentity, UiaElementName, UiaRectangle, UiaTreeCompleteness,
};
#[cfg(windows)]
#[doc(hidden)]
pub use browser_image::timing::measure_image_check;
#[cfg(all(windows, feature = "bridge-test-identities"))]
pub use browser_image::timing::{trace_image_checks, ImageCheckTrace};
#[cfg(windows)]
pub use browser_image::{
    image_status, read_authenticode, read_catalog_signer, read_embedded_root_status,
    read_product_names, read_program_files_directory, read_system_directory, AuthenticodeReading,
    ImageReadError, MicrosoftRootReading, OpenedMachineDirectory, OpenedProcessImage,
    ProgramFilesDirectory, SignatureReading, SignerSubject,
};
#[cfg(windows)]
pub use browser_session_facts::{
    current_local_app_data_path, current_process_session_connection, SessionConnection,
    SESSION_STATE_ACTIVE,
};
#[cfg(all(windows, feature = "picture-text-fixture"))]
pub use capture_facts::picture_text_fixture_wic_jpegs;
#[cfg(windows)]
pub use capture_facts::{
    capture_support, first_window_jpeg, per_monitor_v2, set_process_per_monitor_v2,
    window_capture_properties, FrameReadError, WindowCaptureProperties, WindowFrameMetadata,
};
#[cfg(windows)]
pub use component_system::keep_component_system_open;
#[cfg(windows)]
pub use devtools_pipe::{
    DevToolsMailboxWake, DevToolsPipeReader, DevToolsReadiness, PreparedDevToolsPipe,
};
#[cfg(windows)]
pub use dll_search::search_dlls_in_system32_only;
#[cfg(all(windows, feature = "desk-probe", debug_assertions))]
#[doc(hidden)]
pub use extended_attributes::extended_attributes;
#[cfg(all(windows, debug_assertions))]
pub use file_identity::set_file_times;
#[cfg(windows)]
pub use file_identity::{
    file_change_number, file_change_time, file_identity, file_link_count, FileIdentity,
};
#[cfg(windows)]
pub use foreground_events::{ForegroundEvent, ForegroundEvents};
#[cfg(windows)]
pub use hot_key::{try_hot_key, HotKey, RegisteredHotKey};
#[cfg(all(windows, debug_assertions))]
pub use image_file_facts::set_sparse_file;
#[cfg(windows)]
pub use image_file_facts::{
    lock_image_file, package_install_path, retain_image_process, system_windows_directory,
    ImageMappingReading, LockedImageFile, ProcessPackageFields,
};
#[cfg(windows)]
pub use image_namespace::{ImageNamespace, ImageVolume};
#[cfg(windows)]
pub use input_facts::{
    absolute_mouse_probe, async_key_down, input_tick, post_input, post_tagged_input, InputHooks,
    RawInputEvent, RawInputPost,
};
#[cfg(all(
    windows,
    any(
        feature = "spawn-test-fixtures",
        all(feature = "desk-probe", debug_assertions)
    )
))]
pub use junction_fixture::create_test_junction;
#[cfg(windows)]
pub use keyboard_layout::{
    caps_lock_on, key_character, language_input_methods, layout_key, thread_keyboard_layout,
    LayoutKey,
};
#[cfg(windows)]
pub use launch_facts::{
    activate_application, current_process_in_job, last_input_tick, machine_package_root,
    package_applications, process_parents, program_files_and_local_app_data_directories,
    read_shortcut, registered_packages, start_menu_directories, suspended_process,
    PackageApplication, RegisteredPackage, ShortcutFields, SuspendedProcess,
};
#[cfg(all(windows, feature = "bridge-test-identities"))]
pub use named_pipe::create_test_pipe_instance_default_security;
#[cfg(windows)]
pub use named_pipe::{
    named_pipe_client_pid, named_pipe_server_pid, open_named_pipe_client, read_named_pipe_name,
    wait_named_pipe, OverlappedPipe, ERROR_PIPE_BUSY,
};
#[cfg(windows)]
pub use named_pipe_server::create_named_pipe_instance;
#[cfg(windows)]
pub use ocr::{recognize_picture_text, OcrLine, OcrTextPass, OcrWordRect};
#[cfg(windows)]
pub use package_facts::{
    current_user_package_applications, current_user_package_display_names,
    current_user_package_registration, PackageApplicationReadings, PackageApplicationRegistration,
    PackageRegistrationFacts, PackageRegistrationIdentity,
};
#[cfg(windows)]
pub use path_names::read_normalized_path_order;
#[cfg(all(windows, feature = "picture-text-fixture"))]
pub use picture_text_fixture::picture_text_fixture_bgra;
#[cfg(windows)]
pub use pointer_facts::{
    cursor_position, gui_thread_capture, mouse_wheel_routing, virtual_screen, window_at_point,
};
#[cfg(windows)]
pub use process_readings::system_time_100ns;
#[cfg(all(windows, feature = "spawn-test-fixtures"))]
pub use process_rights::fixture as process_rights_fixture;
#[cfg(windows)]
pub use process_rights::leave_image_query_to_the_person;
#[cfg(all(windows, feature = "desk-probe", debug_assertions))]
#[doc(hidden)]
pub use program_names::open_session_folder;
#[cfg(windows)]
pub use program_names::{open_machine_folder, open_native_file, HeldName};
#[cfg(windows)]
pub use registry_values::{
    machine_guid, remove_current_user_default_string, set_current_user_default_string,
};
#[cfg(all(windows, feature = "spawn-test-fixtures"))]
pub use restart_manager_fixture::{restart_manager_file_holders, RestartManagerFileHolder};
#[cfg(all(windows, feature = "desk-probe", debug_assertions))]
#[doc(hidden)]
pub use session_drive_fixture::SessionDriveLetter;
#[cfg(windows)]
pub use signer_facts::{
    machine_root_certificates, AuthenticodeFacts, CatalogMember, MicrosoftRootFacts, SignerFields,
};
#[cfg(windows)]
pub use spawn::{DevToolsProcess, LaunchEnvironment, PreparedSpawn, SpawnError};
#[cfg(all(windows, feature = "spawn-test-fixtures"))]
pub use token_facts::current_process_token_owner_sid;
#[cfg(target_os = "windows")]
pub use token_facts::{
    current_process_token_elevation_type, current_process_token_facts,
    current_process_token_facts_with_privileges, current_process_token_user_sid,
    TokenElevationType, TokenFacts,
};
#[cfg(windows)]
pub use window_identity_facts::{
    child_window_numbers, desktop_window_numbers, direct_child_window_owners, has_console_window,
    window_identity_facts, window_routing_facts, windows_system_directory, ChildWindowOwner,
    WindowIdentityFacts, WindowRoutingFacts,
};
#[cfg(windows)]
pub use window_state_facts::{
    desktop_z_order, flash_taskbar_button, foreground_window_number, gui_thread_windows,
    input_desktop_name, root_window_number, set_foreground_window, shell_window_facts,
    window_owner, window_state_facts, GuiThreadWindows, ShellWindowFacts, WindowStateFacts,
};
#[cfg(target_os = "windows")]
pub use windows::{
    current_session_provenance, enumerate_top_level_windows, enumerated_window_visibility,
    process_start_time, retain_process_handle, retain_process_handle_for_image, session_lock_flag,
    ProcessHandleError, ProcessStartTime, RetainedProcessHandle, WindowVisibility,
};

// Pure data, so it is reachable wherever the readers that carry it are.
#[cfg(any(target_os = "windows", test))]
pub use session::SessionProvenance;
#[cfg(any(target_os = "windows", test))]
pub use window_list::{
    EnumerateWindowsError, TopLevelWindowOwner, TopLevelWindowReading, WindowListCompleteness,
    WindowOwnerUnreadable,
};
