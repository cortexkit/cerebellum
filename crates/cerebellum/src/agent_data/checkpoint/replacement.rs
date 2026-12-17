//! Owner-only checkpoint replacement with an explicit durability boundary.

use cerebellum_core::private_fs;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub(in crate::agent_data) enum ReplaceError {
    /// The target was not replaced.
    BeforeRename(io::Error),
    /// The new bytes are visible, but their survival across a crash is not
    /// confirmed. Retry only the directory sync, not the replacement.
    AfterRename(io::Error),
}

/// Replace the checkpoint with bytes already checked by size admission.
/// The caller owns the checkpoint lock and has authorized this replacement.
pub(in crate::agent_data) fn replace(path: &Path, bytes: &[u8]) -> Result<(), ReplaceError> {
    let directory = directory(path).map_err(ReplaceError::BeforeRename)?;
    rename_into_place(path, directory, bytes).map_err(ReplaceError::BeforeRename)?;
    sync_checkpoint(path).map_err(ReplaceError::AfterRename)
}

fn rename_into_place(path: &Path, directory: &Path, bytes: &[u8]) -> io::Result<()> {
    private_fs::create_dir_all(directory)?;
    let (temporary, mut file) = loop {
        let temporary: PathBuf = path.with_extension(format!(
            "replace.{}.{}.tmp",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        match private_fs::create_new_file(&temporary) {
            Ok(file) => break (temporary, file),
            // A crash can strand a temporary file. Leave it alone, including
            // when the OS has reused the old process ID.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let prepared = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = prepared.and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn directory(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "checkpoint has no directory"))
}

/// Confirm the renamed entry after a replacement or to recover without
/// rewriting it. On Windows the replace itself is the durability boundary.
pub(in crate::agent_data) fn sync_checkpoint(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    crate::private_content::sync_directory(directory(path)?)?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Make the directory chain durable before a floor raise or first version 3
/// replacement. Sync top-down even when all directories already exist.
pub(in crate::agent_data) fn sync_migration_chain(data_home: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let target = cerebellum_core::format_floor::module_directory(data_home).join("agent-data");
        let mut chain = Vec::new();
        for directory in target.ancestors() {
            chain.push(directory);
            if directory == data_home {
                break;
            }
        }
        for directory in chain.into_iter().rev() {
            crate::private_content::sync_directory(directory)?;
        }
    }
    #[cfg(not(unix))]
    let _ = data_home;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_data::tests::Scratch;

    #[test]
    fn failed_rename_keeps_the_old_target_and_removes_only_the_new_temporary() {
        let home = Scratch::new();
        let path = home.0.join("cuts.json");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("kept"), b"old").unwrap();
        let unrelated = home.0.join("cuts.other.tmp");
        fs::write(&unrelated, b"unrelated").unwrap();

        match replace(&path, b"new") {
            Err(ReplaceError::BeforeRename(error)) => {
                assert_ne!(error.kind(), io::ErrorKind::NotFound)
            }
            other => panic!("expected a rename failure, got {other:?}"),
        }
        assert_eq!(fs::read(path.join("kept")).unwrap(), b"old");
        assert_eq!(fs::read(unrelated).unwrap(), b"unrelated");
        assert_eq!(fs::read_dir(&home.0).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn failed_post_rename_sync_leaves_the_new_owner_only_image_for_resync() {
        use crate::private_content::directory_faults;
        use std::os::unix::fs::PermissionsExt;

        let home = Scratch::new();
        let path = home.0.join("cuts.json");
        replace(&path, b"old").unwrap();
        directory_faults::fail(&home.0, io::ErrorKind::Other);
        let result = replace(&path, b"new");
        directory_faults::clear(&home.0);

        assert!(
            matches!(result, Err(ReplaceError::AfterRename(error)) if error.kind() == io::ErrorKind::Other)
        );
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_dir(&home.0).unwrap().count(), 1);
        sync_checkpoint(&path).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"new");
    }

    #[cfg(windows)]
    #[test]
    fn replacement_over_an_existing_file_needs_no_directory_sync() {
        use crate::private_content::directory_faults;

        let home = Scratch::new();
        let path = home.0.join("cuts.json");
        replace(&path, b"old").unwrap();
        directory_faults::fail(&home.0, io::ErrorKind::Other);
        let result = replace(&path, b"new");
        directory_faults::clear(&home.0);
        result.unwrap();
        assert_eq!(fs::read(path).unwrap(), b"new");
        assert!(sync_migration_chain(&home.0).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn migration_resyncs_preexisting_directories_top_down() {
        use crate::private_content::directory_faults;

        let home = Scratch::new();
        let parent = cerebellum_core::format_floor::module_directory(&home.0);
        let agent_data = parent.join("agent-data");
        private_fs::create_dir_all(&agent_data).unwrap();
        let dirs = [home.0.clone(), home.0.join("cortexkit"), parent, agent_data];
        let kinds = [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::Interrupted,
            io::ErrorKind::InvalidInput,
            io::ErrorKind::Other,
        ];
        for (dir, kind) in dirs.iter().zip(kinds) {
            directory_faults::fail(dir, kind);
        }
        let mut observed = Vec::new();
        for dir in &dirs {
            observed.push(sync_migration_chain(&home.0).map_err(|error| error.kind()));
            directory_faults::clear(dir);
        }
        assert_eq!(observed, kinds.map(Err));
        sync_migration_chain(&home.0).unwrap();
    }
}
