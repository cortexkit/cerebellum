//! Keep just the directory of Chrome profiles out of Time Machine. A mark on
//! the parent would also exclude the registry and the signed-in site list.

use crate::profile::{HeldManagedRoot, RootError};
use std::{io, path::Path};

#[cfg(target_os = "macos")]
pub(super) fn protect(root: &HeldManagedRoot) -> Result<(), RootError> {
    use cerebellum_macos::backup::Directory;

    protect_with(
        root,
        Directory::open,
        Directory::excluded_from_backup,
        Directory::exclude_from_backup,
    )
}

fn protect_with<D>(
    root: &HeldManagedRoot,
    open: impl FnOnce(&Path) -> io::Result<D>,
    excluded: impl Fn(&D) -> io::Result<bool>,
    mark: impl FnOnce(&D) -> io::Result<()>,
) -> Result<(), RootError> {
    let name = Path::new("profiles");
    let path = root.canonical_path().join(name);
    // Never use a missing leaf as a reason to create a whole parent chain.
    // A concurrent first launch may have created the same directory.
    let held = match root.open_target(name) {
        Err(RootError::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
            match cerebellum_core::private_fs::create_dir(&path) {
                Ok(()) => cerebellum_core::private_fs::sync_directory(root.canonical_path())?,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
            root.open_target(name)?
        }
        other => other?,
    };
    if held.canonical_path() != path {
        return Err(RootError::Unstable);
    }
    let directory = open(&path)?;
    held.revalidate()?;
    if !excluded(&directory)? {
        held.revalidate()?;
        mark(&directory)?;
        if !excluded(&directory)? {
            return Err(io::Error::other("profile backup exclusion did not stick").into());
        }
    }
    held.revalidate()
}

#[cfg(test)]
mod tests {
    use super::super::ScratchProfileRoot;
    use super::*;
    use std::{cell::Cell, fs, os::unix::fs::symlink};

    #[test]
    fn new_and_existing_profiles_are_marked_once_without_touching_siblings() {
        for existing in [false, true] {
            let scratch = ScratchProfileRoot::create().unwrap();
            let root = HeldManagedRoot::open(&scratch.path).unwrap();
            let profiles = root.canonical_path().join("profiles");
            if existing {
                fs::create_dir_all(profiles.join("earlier")).unwrap();
            }
            let marked = Cell::new(false);
            for _ in 0..2 {
                protect_with(
                    &root,
                    |path| {
                        assert_eq!(path, profiles);
                        assert!(path.is_dir());
                        Ok(())
                    },
                    |_| Ok(marked.get()),
                    |_| {
                        assert!(!marked.replace(true));
                        Ok(())
                    },
                )
                .unwrap();
                assert!(marked.get());
                assert_eq!(profiles.join("earlier").is_dir(), existing);
            }
        }
    }

    #[test]
    fn a_link_or_an_unconfirmed_exclusion_is_not_usable() {
        let scratch = ScratchProfileRoot::create().unwrap();
        let root = HeldManagedRoot::open(&scratch.path).unwrap();
        let profiles = scratch.path.join("profiles");
        let other = ScratchProfileRoot::create().unwrap();
        symlink(&other.path, &profiles).unwrap();
        assert!(protect_with::<()>(&root, |_| panic!(), |_| panic!(), |_| panic!()).is_err());
        fs::remove_file(profiles).unwrap();
        let reads = Cell::new(0);
        assert!(protect_with(
            &root,
            |_| Ok(()),
            |_| {
                reads.set(reads.get() + 1);
                Ok(false)
            },
            |_| Ok(())
        )
        .is_err());
        assert_eq!(reads.get(), 2);
        assert!(protect_with(
            &root,
            |_| Ok(()),
            |_| Err(io::ErrorKind::PermissionDenied.into()),
            |_| panic!()
        )
        .is_err());
    }

    #[test]
    fn replacing_the_folder_while_checking_it_stops_the_write() {
        let scratch = ScratchProfileRoot::create().unwrap();
        let root = HeldManagedRoot::open(&scratch.path).unwrap();
        let path = scratch.path.join("profiles");
        let result = protect_with(
            &root,
            |_| Ok(()),
            |_| {
                fs::rename(&path, scratch.path.join("old"))?;
                fs::create_dir(&path)?;
                Ok(false)
            },
            |_| panic!("the wrong folder would be marked"),
        );
        assert!(matches!(result, Err(RootError::Unstable)));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn opening_the_real_lifecycle_excludes_only_the_profile_directory() {
        use cerebellum_macos::backup::Directory;
        let scratch = ScratchProfileRoot::create().unwrap();
        let root = scratch.path.clone();
        let excluded = |path: &Path| {
            Directory::open(path)
                .unwrap()
                .excluded_from_backup()
                .unwrap()
        };
        let profiles = root.join("profiles");
        let before = excluded(&root);
        for _ in 0..2 {
            super::super::profile_lifecycle_at(root.clone()).unwrap();
            assert!(excluded(&profiles));
            assert_eq!(excluded(&root), before);
        }
    }
}
