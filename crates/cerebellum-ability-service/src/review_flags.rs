//! The ability switches Rust actually saw in this crate.

// The module compiles this same list with its own cfgs, rather than comparing
// two values reported by the build scripts before rustc sees their flags.
#[doc(hidden)]
pub const ENABLED: [bool; 13] = [
    cfg!(ability_package_host_reviewed),
    cfg!(any_app_commands_reviewed),
    cfg!(app_commands_reviewed),
    cfg!(app_commands_test_support),
    cfg!(macos_ability_readers_reviewed),
    cfg!(macos_picture_text_reviewed),
    cfg!(mail_command_worker),
    cfg!(mail_reviewed),
    cfg!(mail_source_reviewed),
    cfg!(notes_reviewed),
    cfg!(organizer_changes_reviewed),
    cfg!(photoshop_export_reviewed),
    cfg!(windows_agent_browser_reviewed),
];
