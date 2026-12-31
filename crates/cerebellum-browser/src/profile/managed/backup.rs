//! Restoring a registry without its profiles would leave it pointing at
//! directories that no longer exist. Protect the whole browser folder.

use crate::profile::{HeldManagedRoot, RootError};
use std::{io, path::Path};

#[cfg(target_os = "macos")]
#[doc(hidden)]
pub fn protect_at(browser: &Path) -> Result<(), RootError> {
    protect(&HeldManagedRoot::open(browser)?)
}

#[cfg(target_os = "macos")]
pub(crate) fn protect(root: &HeldManagedRoot) -> Result<(), RootError> {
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
    let directory = open(root.canonical_path())?;
    root.revalidate()?;
    if !excluded(&directory)? {
        root.revalidate()?;
        mark(&directory)?;
        if !excluded(&directory)? {
            return Err(io::Error::other("browser backup exclusion did not stick").into());
        }
    }
    root.revalidate()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cortexkit_test_support::ScratchDir;
    use std::{cell::Cell, fs, os::unix::fs::symlink};

    fn browser(scratch: &ScratchDir) -> HeldManagedRoot {
        let path = scratch.join("browser");
        fs::create_dir(&path).unwrap();
        HeldManagedRoot::open(path).unwrap()
    }

    #[test]
    fn marks_the_browser_root_once_even_before_any_profile_exists() {
        for existing in [false, true] {
            let scratch = ScratchDir::new("browser-backup");
            let root = browser(&scratch);
            let profiles = root.canonical_path().join("profiles");
            if existing {
                fs::create_dir_all(profiles.join("earlier")).unwrap();
            }
            let marked = Cell::new(false);
            for _ in 0..2 {
                protect_with(
                    &root,
                    |path| {
                        assert_eq!(path, scratch.join("browser").canonicalize().unwrap());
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
                assert_eq!(profiles.exists(), existing);
                assert_eq!(profiles.join("earlier").is_dir(), existing);
            }
        }
    }

    #[test]
    fn a_link_or_an_unconfirmed_exclusion_is_not_usable() {
        let scratch = ScratchDir::new("browser-backup");
        let link = scratch.join("browser");
        symlink(scratch.path(), &link).unwrap();
        assert!(matches!(
            HeldManagedRoot::open(&link),
            Err(RootError::SymlinkNotAllowed)
        ));
        fs::remove_file(link).unwrap();
        let root = browser(&scratch);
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
        let scratch = ScratchDir::new("browser-backup");
        let root = browser(&scratch);
        let path = root.canonical_path();
        let result = protect_with(
            &root,
            |_| Ok(()),
            |_| {
                fs::rename(path, scratch.join("old"))?;
                fs::create_dir(path)?;
                Ok(false)
            },
            |_| panic!("the wrong folder would be marked"),
        );
        assert!(matches!(result, Err(RootError::Unstable)));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_redirected_browser_folder_gets_neither_an_archive_nor_a_replacement() {
        use crate::browser_signed_in::SignedInDomains;
        const FILE: &str = "signed-in-domains.json";

        let scratch = ScratchDir::new("signed-in-backup");
        let other = scratch.join("other");
        let browser = scratch.join("browser");
        fs::create_dir(&other).unwrap();
        fs::write(other.join(FILE), b"corrupt").unwrap();
        symlink(&other, &browser).unwrap();
        let store =
            SignedInDomains::at_browser_root(&browser, |directory| protect_at(directory).is_ok());
        assert_eq!(
            store.record("agent", "default", "https://example.org"),
            Err("browser backup exclusion unavailable".into())
        );
        assert_eq!(fs::read(other.join(FILE)).unwrap(), b"corrupt");
        assert_eq!(fs::read_dir(other).unwrap().count(), 1);
    }
}
