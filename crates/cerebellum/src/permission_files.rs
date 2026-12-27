//! Shared trust check and operator diagnostics for saved permissions.

use cerebellum_core::private_fs::permission_file;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    OnceLock,
};
#[cfg(unix)]
use std::time::{Duration, SystemTime};

#[cfg(all(test, unix))]
mod tests;

/// For operators. The person reads a sentence that says what it means for them.
pub(crate) const HEALTH_MESSAGE: &str =
    "Saved permissions are unavailable because their files or folders are not safe to use.";

const JOURNAL_FILES: &[&str] = &[
    crate::agent_grants::AGENT_GRANT_STORE_FILE,
    "agent-grants.json.pending",
    "app-approval-exceptions.json",
    crate::agent_grants::REMOVALS_FILE,
    crate::ability_grants::STORE_FILE,
    crate::computer_grants::GRANT_STORE_FILE,
    crate::browser_standing_grants::STANDING_GRANT_STORE_FILE,
    crate::cingulate_client::desk::CINGULATE_RAISED_FILE,
    crate::email_rules::FILE,
    "email-rules.json.pending",
    crate::fleet_permissions::FILE,
    crate::fleet_permissions::RESTORED,
    // An id in it stops a Fonso, so nobody else may add one.
    crate::deleted_fonso::ENDED_FILE,
    // Not permissions, but nobody else may remove or change them either.
    crate::mail_leftovers::FILE,
    crate::mail_replies::FILE,
    crate::mail_restart::FILE,
];

/// Names the folder or file with saved permissions that other accounts could
/// change until a start closed it to them. Closing removes every other trace,
/// so without this file neither `ck doctor` nor the next start could tell.
#[cfg(unix)]
const WERE_OPEN_FILE: &str = "saved-permissions-were-open";

/// Holds the [`WERE_OPEN_FILE`] of an earlier start while this one closes.
#[cfg(unix)]
const EARLIER_WERE_OPEN_FILE: &str = ".saved-permissions-were-open.earlier";

/// How long the person is told. The module often restarts by itself, for
/// example after an update, so ending this with the next start would hide it.
#[cfg(unix)]
const WERE_OPEN_KEPT: Duration = Duration::from_secs(7 * 24 * 60 * 60);

static WERE_OPEN: OnceLock<String> = OnceLock::new();
static PRODUCTION_ROOT: OnceLock<PathBuf> = OnceLock::new();
static UNTRUSTED: AtomicBool = AtomicBool::new(false);

/// Make the module's data private before any permission is read, and return
/// how many entries that failed for.
pub(crate) fn start(root: PathBuf) -> usize {
    #[cfg(unix)]
    let (failures, were_open) = close(&root, SystemTime::now());
    #[cfg(not(unix))]
    let (failures, were_open) = (
        cerebellum_core::private_fs::tighten_data_tree(&root),
        None::<PathBuf>,
    );
    if let Some(entry) = were_open {
        let _ = WERE_OPEN.set(were_open_message(&entry));
    }
    if first_untrusted_folder(&root).is_some() {
        UNTRUSTED.store(true, Ordering::Relaxed);
    }
    let _ = PRODUCTION_ROOT.set(root);
    failures
}

pub(crate) fn degraded() -> bool {
    UNTRUSTED.load(Ordering::Relaxed)
}

/// What health says while the person should still look through the permissions.
pub(crate) fn were_open_health() -> Option<&'static str> {
    WERE_OPEN.get().map(String::as_str)
}

fn were_open_message(entry: &Path) -> String {
    format!(
        "Other accounts on this computer could change saved permissions in {}. That is closed now. Look through the permissions in Alfonso Desktop, because another account may have changed them.",
        entry.display()
    )
}

/// Make the data under `root` private. Return how many entries that failed for,
/// and the folder or file with saved permissions that other accounts could
/// change before, at this start or at one of the last days.
///
/// Another account can have edited a permission file in place, which leaves no
/// trace: the file still belongs to the person. So look before closing.
#[cfg(unix)]
fn close(root: &Path, now: SystemTime) -> (usize, Option<PathBuf>) {
    close_with(root, now, cerebellum_core::private_fs::tighten_data_tree)
}

#[cfg(unix)]
fn close_with(
    root: &Path,
    now: SystemTime,
    tighten: impl FnOnce(&Path) -> usize,
) -> (usize, Option<PathBuf>) {
    // Left by a start that stopped halfway. What that start wrote stays.
    let _ = std::fs::remove_file(root.join(EARLIER_WERE_OPEN_FILE));
    let before = if any_saved(root) {
        untrusted_entries(root)
    } else {
        Vec::new()
    };
    // Closing removes the only trace. If the computer stops right after it,
    // the next start still finds this record.
    let recorded = named_entry(root, &before).is_some_and(|entry| record_before(root, entry));
    let failures = tighten(root);
    let after = untrusted_entries(root);
    // An entry that is still not safe is reported by itself.
    let closed: Vec<_> = before
        .iter()
        .filter(|entry| !after.contains(entry))
        .cloned()
        .collect();
    let Some(entry) = named_entry(root, &closed) else {
        if recorded {
            restore_earlier(root);
        }
        if before.is_empty() && was_open_too_long_ago(root, now) {
            let _ = std::fs::remove_file(root.join(WERE_OPEN_FILE));
        }
        return (failures, recently_open(root));
    };
    // Written again, because until now another account could have removed or
    // replaced it, and because it may name more than was closed. Without it
    // this run's health still tells the person.
    let _ = remember_open(root, entry);
    let _ = std::fs::remove_file(root.join(EARLIER_WERE_OPEN_FILE));
    (failures, Some(entry.to_owned()))
}

/// The one place to name for these entries: the entry itself, or the folder
/// that several files are in.
#[cfg(unix)]
fn named_entry<'a>(root: &'a Path, entries: &'a [PathBuf]) -> Option<&'a Path> {
    match entries {
        [] => None,
        [entry] => Some(entry),
        [first, ..] => Some(first.parent().unwrap_or(root)),
    }
}

/// Write the record before anything is closed, and keep an earlier one aside
/// for [`restore_earlier`]. `false` when nothing was written; an earlier record
/// that can't be kept is left as it is.
#[cfg(unix)]
fn record_before(root: &Path, entry: &Path) -> bool {
    let earlier = root.join(EARLIER_WERE_OPEN_FILE);
    // A second name for the same file keeps its text and its date, and the
    // record is never missing in between.
    match std::fs::hard_link(root.join(WERE_OPEN_FILE), &earlier) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return false,
    }
    let written = remember_open(root, entry).is_ok();
    if !written {
        let _ = std::fs::remove_file(earlier);
    }
    written
}

/// Nothing was closed, so put back what [`record_before`] replaced: the earlier
/// record, or none.
#[cfg(unix)]
fn restore_earlier(root: &Path) {
    let marker = root.join(WERE_OPEN_FILE);
    if let Err(error) = std::fs::rename(root.join(EARLIER_WERE_OPEN_FILE), &marker) {
        if error.kind() == io::ErrorKind::NotFound {
            let _ = std::fs::remove_file(marker);
        }
    }
}

#[cfg(unix)]
fn any_saved(root: &Path) -> bool {
    saved_files(root).any(|path| path.symlink_metadata().is_ok())
}

#[cfg(unix)]
fn was_open_too_long_ago(root: &Path, now: SystemTime) -> bool {
    std::fs::symlink_metadata(root.join(WERE_OPEN_FILE))
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|written| {
            now.duration_since(written)
                .is_ok_and(|age| age > WERE_OPEN_KEPT)
        })
}

#[cfg(unix)]
fn remember_open(root: &Path, entry: &Path) -> io::Result<()> {
    use cerebellum_core::private_fs;
    use std::io::Write;

    let name = entry.strip_prefix(root).unwrap_or(Path::new(""));
    // Random, because the account that this record warns about can still write
    // here: with a folder under a name it can guess it would stop the record.
    let mut random = [0_u8; 16];
    getrandom::getrandom(&mut random).map_err(io::Error::other)?;
    let temporary = root.join(format!(
        ".{WERE_OPEN_FILE}.{:032x}.tmp",
        u128::from_ne_bytes(random)
    ));
    let written = (|| {
        let mut file = private_fs::create_new_file(&temporary)?;
        file.write_all(name.to_string_lossy().as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, root.join(WERE_OPEN_FILE))?;
        private_fs::sync_directory(root)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// The folder or file with saved permissions that other accounts could change
/// until one of the last starts, for as long as the person is told.
#[cfg(unix)]
pub(crate) fn recently_open(root: &Path) -> Option<PathBuf> {
    let marker = root.join(WERE_OPEN_FILE);
    marker.symlink_metadata().ok()?;
    let named = permission_file::read(root, &marker).unwrap_or_default();
    // Only show a place that this module can have named.
    let known = std::iter::once(root.join("journal"))
        .chain(saved_files(root))
        .find(|path| {
            path.strip_prefix(root)
                .is_ok_and(|path| path.to_string_lossy().as_bytes() == named)
        });
    Some(known.unwrap_or_else(|| root.to_owned()))
}

fn saved_files(root: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    JOURNAL_FILES
        .iter()
        .map(|name| root.join("journal").join(name))
}

/// Every folder or file with saved permissions that isn't safe to use. A file
/// in a folder that isn't safe counts as that folder.
#[cfg(unix)]
fn untrusted_entries(root: &Path) -> Vec<PathBuf> {
    let mut entries = Vec::new();
    for path in saved_files(root) {
        let checked = permission_file::check(root, &path);
        if let Some(entry) = checked
            .as_ref()
            .err()
            .and_then(permission_file::untrusted_entry)
        {
            if !entries.iter().any(|known| known == entry) {
                entries.push(entry.to_owned());
            }
        }
    }
    entries
}

/// Inspect the same locations on disk without loading or repairing any store.
pub(crate) fn first_untrusted_folder(root: &Path) -> Option<PathBuf> {
    for path in saved_files(root) {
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
