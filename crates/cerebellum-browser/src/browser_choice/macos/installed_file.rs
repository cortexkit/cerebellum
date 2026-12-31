//! Hold the executable and detect path or file changes across signing reads.

use super::EXECUTABLE;
use rustix::{
    fs::{open, Mode, OFlags},
    process::getuid,
};
use std::{
    fs::{self, File, Metadata},
    io,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};

const WHEEL_GID: u32 = 0;
const ADMIN_GID: u32 = 80;

pub(super) fn trusted_ancestor_owner_and_mode(
    uid: u32,
    gid: u32,
    mode: u32,
    actual_uid: u32,
) -> bool {
    (uid == 0 || uid == actual_uid)
        && mode & 0o002 == 0
        && (mode & 0o020 == 0 || (uid == 0 && matches!(gid, WHEEL_GID | ADMIN_GID)))
}

// Directory entries unrelated to the bundle can change ancestor times and size.
// Only record the directory's identity and ownership/permissions there.
#[derive(Debug, PartialEq, Eq)]
struct AncestorStamp {
    device: u64,
    inode: u64,
    uid: u32,
    gid: u32,
    mode: u32,
}

impl AncestorStamp {
    fn directory(metadata: Metadata) -> io::Result<Self> {
        if !metadata.is_dir() {
            return Err(changed());
        }
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            uid: metadata.uid(),
            gid: metadata.gid(),
            mode: metadata.mode(),
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Stamp {
    device: u64,
    inode: u64,
    mode: u32,
    size: u64,
    changed: (i64, i64),
    modified: (i64, i64),
}

impl From<Metadata> for Stamp {
    fn from(metadata: Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            mode: metadata.mode(),
            size: metadata.size(),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
        }
    }
}

#[derive(Debug)]
pub(crate) struct InstalledFile {
    pub(crate) path: PathBuf,
    file: File,
    file_stamp: Stamp,
    ancestor_stamps: Vec<(PathBuf, AncestorStamp)>,
    path_stamps: Vec<(PathBuf, Stamp)>,
}

impl InstalledFile {
    /// Only a missing bundle or containing directory is absence; a broken
    /// bundle, symlink or unreadable path is not a reason to try another install.
    pub(super) fn open(bundle: &Path) -> io::Result<Option<Self>> {
        Self::open_inner(
            bundle,
            #[cfg(any(test, browser_fixtures))]
            None,
        )
    }

    #[cfg(any(test, browser_fixtures))]
    pub(super) fn open_with_trusted_fixture_root(
        bundle: &Path,
        root: &Path,
    ) -> io::Result<Option<Self>> {
        if !root.is_absolute()
            || root.parent().is_none()
            || !bundle.starts_with(root)
            || bundle == root
        {
            return Err(changed());
        }
        Self::open_inner(bundle, Some(root))
    }

    fn open_inner(
        bundle: &Path,
        #[cfg(any(test, browser_fixtures))] trusted_fixture_root: Option<&Path>,
    ) -> io::Result<Option<Self>> {
        if !bundle.is_absolute() || bundle.components().any(|part| part == Component::ParentDir) {
            return Err(changed());
        }

        let actual_uid = getuid().as_raw();
        let mut ancestor_stamps = Vec::new();
        let ancestors: Vec<_> = bundle.ancestors().skip(1).collect();
        for directory in ancestors.into_iter().rev() {
            match fs::symlink_metadata(directory) {
                Ok(metadata) => {
                    let stamp = AncestorStamp::directory(metadata)?;
                    let trusted = trusted_ancestor_owner_and_mode(
                        stamp.uid, stamp.gid, stamp.mode, actual_uid,
                    );
                    #[cfg(any(test, browser_fixtures))]
                    let trusted = match trusted_fixture_root {
                        Some(root) if directory == root => {
                            stamp.uid == actual_uid && stamp.mode & 0o7777 == 0o700
                        }
                        // Only the parents of a private fixture root may be untrusted.
                        // They still have to be directories and retain their stamps.
                        Some(root) => !directory.starts_with(root) || trusted,
                        None => trusted,
                    };
                    if !trusted {
                        return Err(changed());
                    }
                    ancestor_stamps.push((directory.to_owned(), stamp));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    // A concurrently removed ancestor is not a confirmed miss.
                    check_ancestor_stamps(&ancestor_stamps)?;
                    return Ok(None);
                }
                Err(error) => return Err(error),
            }
        }
        let bundle_metadata = match fs::symlink_metadata(bundle) {
            Ok(metadata) if metadata.is_dir() => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                check_ancestor_stamps(&ancestor_stamps)?;
                return Ok(None);
            }
            Err(error) => return Err(error),
            Ok(_) => return Err(changed()),
        };
        let mut path_stamps = vec![(bundle.to_owned(), bundle_metadata.into())];
        for relative in ["Contents", "Contents/MacOS", "Contents/Info.plist"] {
            let path = bundle.join(relative);
            let metadata = fs::symlink_metadata(&path)?;
            let expected_type = if relative.ends_with(".plist") {
                metadata.is_file()
            } else {
                metadata.is_dir()
            };
            if !expected_type {
                return Err(changed());
            }
            path_stamps.push((path, metadata.into()));
        }

        let path = bundle.join(EXECUTABLE);
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.is_file() || metadata.mode() & 0o111 == 0 {
            return Err(changed());
        }
        // A replaced FIFO or symlink must not turn a file read into a wait or
        // redirect it to another install between stat and open.
        let file = open(
            &path,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map(File::from)?;
        let image = Self {
            path,
            file,
            file_stamp: metadata.into(),
            ancestor_stamps,
            path_stamps,
        };
        image.unchanged()?;
        Ok(Some(image))
    }

    pub(crate) fn unchanged(&self) -> io::Result<()> {
        if Stamp::from(self.file.metadata()?) != self.file_stamp
            || Stamp::from(fs::symlink_metadata(&self.path)?) != self.file_stamp
        {
            return Err(changed());
        }
        check_ancestor_stamps(&self.ancestor_stamps)?;
        check_stamps(&self.path_stamps)
    }

    #[cfg(test)]
    pub(super) fn set_recorded_ancestor_owner(&mut self, ancestor: &Path, uid: u32, gid: u32) {
        let (_, stamp) = self
            .ancestor_stamps
            .iter_mut()
            .find(|(path, _)| path.as_path() == ancestor)
            .unwrap();
        stamp.uid = uid;
        stamp.gid = gid;
    }
}

fn check_ancestor_stamps(stamps: &[(PathBuf, AncestorStamp)]) -> io::Result<()> {
    for (path, stamp) in stamps {
        if AncestorStamp::directory(fs::symlink_metadata(path)?)? != *stamp {
            return Err(changed());
        }
    }
    Ok(())
}

fn check_stamps(stamps: &[(PathBuf, Stamp)]) -> io::Result<()> {
    for (path, stamp) in stamps {
        if Stamp::from(fs::symlink_metadata(path)?) != *stamp {
            return Err(changed());
        }
    }
    Ok(())
}

fn changed() -> io::Error {
    io::Error::other("installed browser path changed or is not a regular bundle")
}
