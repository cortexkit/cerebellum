//! Atomic replacement of an owner-only file, with explicit durability phases.

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum ReplaceError {
    /// The target was not replaced.
    BeforeRename(io::Error),
    /// The target may have been replaced, but the result is not confirmed
    /// durable. Recover the surviving image before publishing it.
    AfterRename(io::Error),
}

/// Write an owner-only file atomically, without distinguishing the phase of
/// a failure. A failed directory sync still returns its original I/O error.
pub fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_atomically(path, bytes, sync_directory).map_err(|error| match error {
        ReplaceError::BeforeRename(error) | ReplaceError::AfterRename(error) => error,
    })
}

/// Write and sync an owner-only temporary file, then rename it over the
/// target. The caller supplies its directory sync so it can also use the
/// same sync to recover durability after a rename.
pub fn replace_atomically(
    path: &Path,
    bytes: &[u8],
    sync_parent: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), ReplaceError> {
    let directory = path
        .parent()
        .expect("directory of an atomically written file");
    rename_into_place(path, directory, bytes)?;
    sync_parent(directory).map_err(ReplaceError::AfterRename)
}

/// Remove the temporary files that earlier processes left in `directory` when
/// they were cut off while writing. Call it only while no other process of
/// this module can write there. This process's own files stay: a store may
/// already be writing. Anything that can't be read or removed is left alone.
pub fn remove_abandoned(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let abandoned = entry
            .file_name()
            .to_str()
            .and_then(temporary_owner)
            .is_some_and(|process| process != std::process::id())
            && entry.file_type().is_ok_and(|kind| kind.is_file());
        if abandoned {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The process in a name that [`rename_into_place`] gives: `<name>.<process>.<number>.tmp`.
fn temporary_owner(name: &str) -> Option<u32> {
    let mut parts = name.strip_suffix(".tmp")?.rsplitn(3, '.');
    parts.next()?.parse::<u64>().ok()?;
    let process = parts.next()?.parse().ok()?;
    parts.next().filter(|name| !name.is_empty())?;
    Some(process)
}

fn rename_into_place(path: &Path, directory: &Path, bytes: &[u8]) -> Result<(), ReplaceError> {
    crate::private_fs::create_dir_all_durable(directory).map_err(ReplaceError::BeforeRename)?;
    let (temporary, mut file) = loop {
        let temporary = path.with_extension(format!(
            "{}.{}.tmp",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        match crate::private_fs::create_new_file(&temporary) {
            Ok(file) => break (temporary, file),
            // A crash can strand a temporary file. Leave it alone here, also
            // when the OS has reused the old process ID; the next start
            // removes it (`remove_abandoned`).
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(ReplaceError::BeforeRename(error)),
        }
    };
    #[cfg(any(test, feature = "test-support"))]
    let fault = replacement_faults::take(path);
    #[cfg(any(test, feature = "test-support"))]
    let bytes = if fault == Some(replacement_faults::Fault::Write) {
        &bytes[..bytes.len().min(1)]
    } else {
        bytes
    };
    // On Windows File::sync_all calls FlushFileBuffers for this open temp.
    let prepared = file.write_all(bytes).and_then(|()| {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(fault @ replacement_faults::Fault::Write) = fault {
            return Err(replacement_faults::failure(&temporary, fault));
        }
        file.sync_all()
    });
    drop(file);
    let result = prepared.map_err(ReplaceError::BeforeRename).and_then(|()| {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(fault @ replacement_faults::Fault::Rename) = fault {
            return Err(ReplaceError::BeforeRename(replacement_faults::failure(
                &temporary, fault,
            )));
        }
        #[cfg(any(test, feature = "test-support"))]
        let path = if replacement_faults::interrupt_prepared_rename(&temporary, path) {
            directory
        } else {
            path
        };
        rename_prepared(&temporary, path)
    });
    if matches!(result, Err(ReplaceError::BeforeRename(_))) {
        let _ = fs::remove_file(temporary);
    }
    result
}

#[cfg(any(test, feature = "test-support"))]
pub mod replacement_faults {
    use std::{
        cell::RefCell,
        fmt, fs, io,
        path::{Path, PathBuf},
    };

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum Fault {
        Write,
        Rename,
    }

    #[derive(Debug)]
    pub struct StagedFailure {
        pub fault: Fault,
        pub temporary: PathBuf,
        pub bytes: Vec<u8>,
    }

    impl fmt::Display for StagedFailure {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "injected atomic replacement {:?} failure", self.fault)
        }
    }

    impl std::error::Error for StagedFailure {}

    type BeforeRename = Box<dyn FnOnce(&Path, &Path)>;

    thread_local! {
        static INTERRUPT: RefCell<Option<BeforeRename>> = const { RefCell::new(None) };
        static FAULT: RefCell<Option<(PathBuf, Fault)>> = const { RefCell::new(None) };
    }

    /// Inspect the next prepared rename on this thread, then force it to fail.
    /// The hook runs for the next destination, even if it is unexpected.
    pub fn interrupt_next_prepared_rename(inspect: impl FnOnce(&Path, &Path) + 'static) {
        INTERRUPT.with(|slot| slot.replace(Some(Box::new(inspect))));
    }

    pub(super) fn interrupt_prepared_rename(temporary: &Path, path: &Path) -> bool {
        let Some(inspect) = INTERRUPT.take() else {
            return false;
        };
        inspect(temporary, path);
        true
    }

    /// Fail one replacement of this target during a synchronous call.
    pub fn with_fault<T>(path: &Path, fault: Fault, run: impl FnOnce() -> T) -> T {
        struct Restore(Option<(PathBuf, Fault)>);
        impl Drop for Restore {
            fn drop(&mut self) {
                FAULT.with(|current| current.replace(self.0.take()));
            }
        }
        let _restore = Restore(FAULT.with(|current| current.replace(Some((path.into(), fault)))));
        run()
    }

    pub(super) fn take(path: &Path) -> Option<Fault> {
        FAULT.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.as_ref().is_some_and(|(target, _)| target == path) {
                slot.take().map(|(_, fault)| fault)
            } else {
                None
            }
        })
    }

    pub(super) fn failure(temporary: &Path, fault: Fault) -> io::Error {
        // Read the actual temp before cleanup, not the bytes the writer meant to stage.
        match fs::read(temporary) {
            Ok(bytes) => io::Error::new(
                io::ErrorKind::PermissionDenied,
                StagedFailure {
                    fault,
                    temporary: temporary.into(),
                    bytes,
                },
            ),
            Err(error) => error,
        }
    }
}

#[cfg(not(windows))]
fn rename_prepared(temporary: &Path, path: &Path) -> Result<(), ReplaceError> {
    fs::rename(temporary, path).map_err(ReplaceError::BeforeRename)
}

#[cfg(windows)]
fn rename_prepared(temporary: &Path, path: &Path) -> Result<(), ReplaceError> {
    cerebellum_windows::profile_fs::rename_write_through(temporary, path, true)
        .map_err(|error| windows_rename_failure(temporary, error))
}

#[cfg(windows)]
fn windows_rename_failure(temporary: &Path, error: io::Error) -> ReplaceError {
    // A write-through failure alone does not establish that the namespace
    // is unchanged. Only a source that is still present proves that here.
    match temporary.try_exists() {
        Ok(true) => ReplaceError::BeforeRename(error),
        Ok(false) | Err(_) => ReplaceError::AfterRename(error),
    }
}

#[cfg(all(test, windows))]
#[test]
fn windows_move_error_with_a_vanished_temp_has_an_unknown_outcome() {
    use std::hash::BuildHasher;
    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    // The test runner's temporary path may be an alias or junction.
    let root = fs::canonicalize(std::env::temp_dir()).unwrap();
    let home = Scratch(root.join(format!(
        "cerebellum-replace-{:x}",
        std::hash::RandomState::new().hash_one(())
    )));
    crate::private_fs::create_dir_all(&home.0).unwrap();
    let target = home.0.join("replacement.json");
    let temp = target.with_extension("tmp");
    fs::write(&temp, b"new image").unwrap();
    let error = || io::Error::other("injected write-through failure");
    assert!(matches!(
        windows_rename_failure(&temp, error()),
        ReplaceError::BeforeRename(_)
    ));
    rename_prepared(&temp, &target).unwrap();
    assert!(matches!(
        windows_rename_failure(&temp, error()),
        ReplaceError::AfterRename(_)
    ));
    assert_eq!(fs::read(target).unwrap(), b"new image");
}

/// Make the entries of `directory` durable. Windows cannot open a directory
/// for syncing; its write-through replacement is the durability boundary.
/// Only a test fault can make this operation fail on Windows.
pub fn sync_directory(directory: &Path) -> io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    directory_faults::check(directory)?;
    #[cfg(unix)]
    fs::File::open(directory)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = directory;
    Ok(())
}

/// Deterministic directory sync faults for tests, keyed by directory so tests
/// running in parallel never see each other's faults.
#[cfg(any(test, feature = "test-support"))]
pub mod directory_faults {
    use std::{
        collections::BTreeMap,
        io,
        path::{Path, PathBuf},
        sync::Mutex,
    };

    static FAILING: Mutex<BTreeMap<PathBuf, io::ErrorKind>> = Mutex::new(BTreeMap::new());

    /// Every later sync of `directory` fails with `kind` until [`clear`].
    pub fn fail(directory: &Path, kind: io::ErrorKind) {
        FAILING.lock().unwrap().insert(directory.to_owned(), kind);
    }

    pub fn clear(directory: &Path) {
        FAILING.lock().unwrap().remove(directory);
    }

    pub(super) fn check(directory: &Path) -> io::Result<()> {
        match FAILING.lock().unwrap().get(directory) {
            Some(kind) => Err(io::Error::new(*kind, "injected directory fault")),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(std::path::PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_next_start_removes_only_what_a_cut_off_write_left() {
        let scratch = Scratch(
            std::env::temp_dir().join(format!("cerebellum-file-replace-{}", std::process::id())),
        );
        let directory = scratch.0.as_path();
        fs::create_dir_all(directory).unwrap();
        let mine = std::process::id();
        let other = mine.wrapping_add(1);
        let kept = [
            "calls.jsonl".to_owned(),
            format!("calls.{mine}.0.tmp"),
            format!("{other}.0.tmp"),
            "calls.old.0.tmp".to_owned(),
            format!("calls.{other}.tmp"),
        ];
        let left = [
            format!("calls.{other}.0.tmp"),
            format!(".format-floor.json.{other}.12.tmp"),
        ];
        for name in kept.iter().chain(&left) {
            fs::write(directory.join(name), b"half").unwrap();
        }
        fs::create_dir(directory.join(format!("folder.{other}.0.tmp"))).unwrap();

        remove_abandoned(directory);

        for name in &kept {
            assert!(directory.join(name).exists(), "{name}");
        }
        for name in &left {
            assert!(!directory.join(name).exists(), "{name}");
        }
        assert!(directory.join(format!("folder.{other}.0.tmp")).is_dir());
        remove_abandoned(&directory.join("missing"));
    }

    /// The names that a write really gives are the ones that are looked for.
    #[test]
    fn a_cut_off_write_leaves_a_name_that_is_recognized() {
        let path = Path::new("call_records.jsonl");
        let temporary = path.with_extension(format!("{}.{}.tmp", 598_480, 0));
        assert_eq!(
            temporary_owner(temporary.file_name().unwrap().to_str().unwrap()),
            Some(598_480)
        );
    }
}
