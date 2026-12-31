//! Desk-probe overrides for the folders used by the export worker.

use std::{path::PathBuf, sync::OnceLock};

/// Takes the place of the person's home folder in the `export` command.
pub(crate) static PICTURES_HOME: OnceLock<PathBuf> = OnceLock::new();

#[cfg(all(feature = "desk-probe", target_os = "macos"))]
pub(crate) static TEMPORARY: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

#[cfg(all(feature = "desk-probe", target_os = "macos"))]
pub(super) fn temporary_folder() -> Option<PathBuf> {
    TEMPORARY.lock().unwrap().clone()
}
