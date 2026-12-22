//! Shared trust check and operator diagnostics for saved permissions.

use cerebellum_core::private_fs::permission_file;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    OnceLock,
};

pub(crate) const HEALTH_MESSAGE: &str =
    "Saved permissions are unavailable because their files or folders are not safe to use.";

const JOURNAL_FILES: &[&str] = &[
    crate::agent_grants::AGENT_GRANT_STORE_FILE,
    "agent-grants.json.pending",
    "app-approval-exceptions.json",
    crate::ability_grants::STORE_FILE,
    crate::computer_grants::GRANT_STORE_FILE,
    crate::browser_standing_grants::STANDING_GRANT_STORE_FILE,
    crate::cingulate_client::desk::CINGULATE_RAISED_FILE,
    crate::email_rules::FILE,
    "email-rules.json.pending",
];

static PRODUCTION_ROOT: OnceLock<PathBuf> = OnceLock::new();
static UNTRUSTED: AtomicBool = AtomicBool::new(false);

pub(crate) fn start(root: PathBuf) {
    if first_untrusted_folder(&root).is_some() {
        UNTRUSTED.store(true, Ordering::Relaxed);
    }
    let _ = PRODUCTION_ROOT.set(root);
}

pub(crate) fn degraded() -> bool {
    UNTRUSTED.load(Ordering::Relaxed)
}

/// Inspect the same locations on disk without loading or repairing any store.
pub(crate) fn first_untrusted_folder(root: &Path) -> Option<PathBuf> {
    for name in JOURNAL_FILES {
        let path = root.join("journal").join(name);
        if let Err(error) = permission_file::check(root, &path) {
            let entry = permission_file::untrusted_entry(&error)?;
            return Some(if entry == path {
                path.parent()?.to_owned()
            } else {
                entry.to_owned()
            });
        }
    }
    None
}

fn checked<T>(path: &Path, call: impl FnOnce(&Path, &Path) -> io::Result<T>) -> io::Result<T> {
    let parent = path.parent().unwrap_or(Path::new(""));
    let root = path
        .ancestors()
        .skip(1)
        .find(|p| p.ends_with("cortexkit/cerebellum"))
        .unwrap_or(parent);
    let result = if root.as_os_str().is_empty() {
        call(Path::new("."), &Path::new(".").join(path))
    } else {
        call(root, path)
    };
    // Keep health insulated from filesystem I/O. Only production stores can
    // put this warning on the process's health reply, not isolated stores.
    if let Err(error) = &result {
        if permission_file::untrusted_entry(error).is_some()
            && PRODUCTION_ROOT
                .get()
                .is_some_and(|root| path.starts_with(root))
        {
            UNTRUSTED.store(true, Ordering::Relaxed);
        }
    }
    result
}

pub(crate) fn open(path: &Path) -> io::Result<File> {
    checked(path, permission_file::open)
}

pub(crate) fn read(path: &Path) -> io::Result<Vec<u8>> {
    checked(path, permission_file::read)
}

pub(crate) fn check(path: &Path) -> io::Result<()> {
    checked(path, permission_file::check)
}
