// Only a Mac has the Photoshop these commands ask. Tests run them against a
// pretend one on any system with the file functions they need.
#[cfg(any(
    target_os = "macos",
    all(
        unix,
        photoshop_export_reviewed,
        any(test, ability_fixtures, app_commands_test_support)
    )
))]
pub(crate) mod command;
#[cfg(all(target_os = "macos", photoshop_export_reviewed))]
pub use command::clean_up_at_start;
#[cfg(any(
    all(feature = "desk-probe", target_os = "macos"),
    all(any(test, ability_fixtures), unix, photoshop_export_reviewed)
))]
#[cfg_attr(
    not(all(feature = "desk-probe", target_os = "macos")),
    allow(dead_code, reason = "only the attended check on a Mac uses all of it")
)]
pub mod desk;
mod file;
#[cfg(any(
    target_os = "macos",
    all(
        unix,
        photoshop_export_reviewed,
        any(test, ability_fixtures, app_commands_test_support)
    )
))]
mod front;
mod names;
mod texts;
