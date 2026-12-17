//! Owner-only checkpoint replacement with an explicit durability boundary.

use crate::private_content::{replace_atomically, ReplaceError};
use std::{io, path::Path};

/// Replace the checkpoint with bytes already checked by size admission.
/// The caller owns the checkpoint lock and has authorized this replacement.
pub(in crate::agent_data) fn replace(path: &Path, bytes: &[u8]) -> Result<(), ReplaceError> {
    directory(path).map_err(ReplaceError::BeforeRename)?;
    #[cfg(test)]
    faults::run(path, faults::Point::BeforeReplace).map_err(ReplaceError::BeforeRename)?;
    replace_atomically(path, bytes, |_| {
        #[cfg(test)]
        faults::run(path, faults::Point::AfterRename)?;
        sync_checkpoint(path)
    })
}

fn directory(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "checkpoint has no directory"))
}

/// Confirm the renamed entry after a replacement or to recover without
/// rewriting it. On Windows the replace itself is the durability boundary.
pub(in crate::agent_data) fn sync_checkpoint(path: &Path) -> io::Result<()> {
    #[cfg(test)]
    faults::run(path, faults::Point::Sync)?;
    #[cfg(unix)]
    crate::private_content::sync_directory(directory(path)?)?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
pub(in crate::agent_data) mod faults {
    use super::*;
    use std::{
        collections::BTreeMap,
        path::PathBuf,
        sync::{Arc, Mutex},
    };

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(crate) enum Point {
        BeforeReplace,
        AfterRename,
        Sync,
        FloorRaise,
        BeforeSnapshotAuthorization,
        BeforeFinalAuthorization,
        BeforePublication,
        AfterPublication,
    }

    type Hook = dyn Fn(Point) -> io::Result<()> + Send + Sync;
    static HOOKS: Mutex<BTreeMap<PathBuf, Arc<Hook>>> = Mutex::new(BTreeMap::new());

    pub(crate) struct Installed(PathBuf);

    impl Drop for Installed {
        fn drop(&mut self) {
            HOOKS.lock().unwrap().remove(&self.0);
        }
    }

    pub(crate) fn install(
        path: &Path,
        hook: impl Fn(Point) -> io::Result<()> + Send + Sync + 'static,
    ) -> Installed {
        assert!(HOOKS
            .lock()
            .unwrap()
            .insert(path.to_owned(), Arc::new(hook))
            .is_none());
        Installed(path.to_owned())
    }

    pub(in crate::agent_data) fn run(path: &Path, point: Point) -> io::Result<()> {
        let hook = HOOKS.lock().unwrap().get(path).cloned();
        hook.map_or(Ok(()), |hook| hook(point))
    }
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
    use std::fs;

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
        cerebellum_core::private_fs::create_dir_all(&agent_data).unwrap();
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
