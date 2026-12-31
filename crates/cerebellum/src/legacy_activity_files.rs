//! Retire the action records after copying any sign-in evidence they still hold.

use std::{fs, path::Path};

use cerebellum_core::{
    format_floor::module_directory,
    journal::{FilesystemJournalStorage, StorageError},
};

const BROWSER: &str = "browser.json";
const COMPUTER: &str = "computer.json";

/// Accept refusal-ring floors recorded by earlier releases during staging.
pub(crate) const REFUSAL_RING_READ_FORMAT: cerebellum_core::format_floor::DurableFormat =
    cerebellum_core::format_floor::DurableFormat::new("refusal-ring", 1);

/// Recognize the last browser-entry format during an upgrade, even though no
/// new browser entries are written in that format.
pub(crate) const BROWSER_ENTRY_READ_FORMAT: cerebellum_core::format_floor::DurableFormat =
    cerebellum_core::format_floor::DurableFormat::new("browser-journal-entry", 9);

/// Accept the desktop entry floor left by an earlier release. Staging checks
/// that floor even when this version removes the data file.
pub(crate) const COMPUTER_ENTRY_READ_FORMAT: cerebellum_core::format_floor::DurableFormat =
    cerebellum_core::format_floor::DurableFormat::new("computer-journal-entry", 4);

/// Called only at the production entry point with the module lock held. A
/// failed write or unlink leaves its file available to try again next start.
pub(crate) fn retire(data_home: &Path) {
    let module = module_directory(data_home);
    let directory = module.join("journal");
    if !fs::symlink_metadata(&directory).is_ok_and(|entry| entry.file_type().is_dir()) {
        return;
    }
    let browser = directory.join(BROWSER);
    let keep_browser = match fs::symlink_metadata(&browser) {
        Ok(entry) if entry.is_file() => {
            match FilesystemJournalStorage::new(&browser).load_finalized_export() {
                Ok(export) => !export.is_empty() && !seed(&module, &export),
                Err(StorageError::Corrupt { .. } | StorageError::UnknownSchemaVersion { .. }) => {
                    false
                }
                // It may be readable at the next start.
                Err(_) => true,
            }
        }
        Ok(_) => false,
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    };
    remove_files(&directory, keep_browser);
}

fn seed(module: &Path, export: &str) -> bool {
    let browser = module.join("browser");
    if fs::symlink_metadata(&browser)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        return true;
    }
    let Ok(profiles) = cerebellum_browser::legacy_activity_profiles(&browser) else {
        return false;
    };
    let ended = crate::deleted_fonso::Ended::open(
        module
            .join("journal")
            .join(crate::deleted_fonso::ENDED_FILE),
    );
    let signed_in = crate::browser_signed_in::SignedInDomains::at_browser_root(
        &browser,
        #[cfg(target_os = "macos")]
        |directory| crate::profile::managed::backup::protect_at(directory).is_ok(),
    )
    .with_ended_agents(ended.agents());
    signed_in.migrate_legacy(export, profiles).is_ok()
}

fn remove_files(directory: &Path, keep_browser: bool) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if [BROWSER, COMPUTER].into_iter().any(|target| {
            (target != BROWSER || !keep_browser)
                && name.to_str().is_some_and(|name| belongs_to(name, target))
        }) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Snapshot markers lived inside the JSON. Only the snapshot and probe writes
/// left side files named `.<target>.<role>.<pid>.<sequence>`.
fn belongs_to(name: &str, target: &str) -> bool {
    if name == target {
        return true;
    }
    let Some(rest) = name
        .strip_prefix('.')
        .and_then(|name| name.strip_prefix(target))
        .and_then(|name| name.strip_prefix('.'))
    else {
        return false;
    };
    let Some((role, numbers)) = rest.split_once('.') else {
        return false;
    };
    matches!(role, "tmp" | "probe")
        && numbers.split_once('.').is_some_and(|(pid, seq)| {
            [pid, seq]
                .into_iter()
                .all(|n| !n.is_empty() && n.bytes().all(|byte| byte.is_ascii_digit()))
        })
}

#[cfg(test)]
mod tests;
