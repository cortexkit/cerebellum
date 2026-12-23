// Only a Mac has the Photoshop these commands ask. Tests run them against a
// pretend one on any system with the file functions they need.
#[cfg(any(
    target_os = "macos",
    all(unix, photoshop_export_reviewed, any(test, app_commands_test_support))
))]
pub(crate) mod command;
#[cfg(any(
    all(feature = "desk-probe", target_os = "macos"),
    all(test, unix, photoshop_export_reviewed)
))]
pub mod desk;
mod file;
mod names;
mod texts;
