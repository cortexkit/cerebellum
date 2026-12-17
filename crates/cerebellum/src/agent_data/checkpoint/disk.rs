//! Directory syncs and whole-file replacement for the checkpoint.
//!
//! A replacement writes an owner-only temporary file, syncs it, renames it
//! over the checkpoint and then syncs the directory, so a crash leaves the
//! old file or the new one. Windows cannot open a directory for syncing; its
//! replace is the durability boundary there, as for the format floor writer.

use std::{
    fs,
    io::{self, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Make the entries of `directory` durable. On Windows only a test fault can
/// make this fail.
pub(super) fn sync_directory(directory: &Path) -> io::Result<()> {
    #[cfg(test)]
    faults::check(directory)?;
    #[cfg(unix)]
    std::fs::File::open(directory)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = directory;
    Ok(())
}

/// Replace the file at `path` with `bytes`. An error after the rename (the
/// directory sync) leaves the new bytes in place without knowing whether
/// they are durable.
pub(super) fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let directory = path.parent().expect("checkpoint directory");
    let temporary = path.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let renamed = (|| -> io::Result<()> {
        cerebellum_core::private_fs::create_dir_all(directory)?;
        let mut file = cerebellum_core::private_fs::create_new_file(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if renamed.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    renamed?;
    sync_directory(directory)
}

/// Deterministic directory faults for tests, keyed by directory so tests
/// running in parallel never see each other's faults.
#[cfg(test)]
pub(in crate::agent_data) mod faults {
    use std::{
        collections::BTreeMap,
        io,
        path::{Path, PathBuf},
        sync::Mutex,
    };

    static FAILING: Mutex<BTreeMap<PathBuf, io::ErrorKind>> = Mutex::new(BTreeMap::new());

    /// Every later sync of `directory` fails with `kind` until [`clear`].
    pub(in crate::agent_data) fn fail(directory: &Path, kind: io::ErrorKind) {
        FAILING.lock().unwrap().insert(directory.to_owned(), kind);
    }

    pub(in crate::agent_data) fn clear(directory: &Path) {
        FAILING.lock().unwrap().remove(directory);
    }

    pub(super) fn check(directory: &Path) -> io::Result<()> {
        match FAILING.lock().unwrap().get(directory) {
            Some(kind) => Err(io::Error::new(*kind, "injected directory fault")),
            None => Ok(()),
        }
    }
}
