// Only a Mac has the Photoshop these commands ask. Tests run them against a
// pretend one on any system with the file functions they need.
#[cfg(any(target_os = "macos", all(test, unix, photoshop_export_reviewed)))]
pub(crate) mod command;
mod file;
mod names;
mod texts;
