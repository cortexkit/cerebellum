//! Hold the executable and detect path or file changes across signing reads.

use super::EXECUTABLE;
use rustix::fs::{open, Mode, OFlags};
use std::{
    fs::{self, File, Metadata},
    io,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};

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
    path_stamps: Vec<(PathBuf, Stamp)>,
}

impl InstalledFile {
    /// Only a missing bundle or containing directory is absence; a broken
    /// bundle, symlink or unreadable path is not a reason to try another install.
    pub(super) fn open(bundle: &Path) -> io::Result<Option<Self>> {
        if !bundle.is_absolute() || bundle.components().any(|part| part == Component::ParentDir) {
            return Err(changed());
        }

        let mut path_stamps = Vec::new();
        let ancestors: Vec<_> = bundle.ancestors().collect();
        for directory in ancestors.into_iter().rev() {
            match fs::symlink_metadata(directory) {
                Ok(metadata) if metadata.is_dir() => {
                    path_stamps.push((directory.to_owned(), metadata.into()));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    // A concurrently removed ancestor is not a confirmed miss.
                    check_stamps(&path_stamps)?;
                    return Ok(None);
                }
                Err(error) => return Err(error),
                Ok(_) => return Err(changed()),
            }
        }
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
        check_stamps(&self.path_stamps)
    }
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
