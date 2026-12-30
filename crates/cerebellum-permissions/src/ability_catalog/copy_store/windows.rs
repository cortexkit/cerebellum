use std::{
    cmp::Ordering,
    ffi::OsString,
    fs,
    io::{self, Write},
    os::windows::fs::MetadataExt,
    path::Path,
};

use cerebellum_core::private_fs;
use cerebellum_windows::profile_fs::{self, HeldRoot, OpenError};

pub(in crate::ability_catalog) struct Directory(HeldRoot);

impl Directory {
    pub(in crate::ability_catalog) fn open(path: &Path, create: bool) -> io::Result<Self> {
        HeldRoot::open(path, create, |expected, actual| {
            (profile_fs::path_order(expected, actual) == Some(Ordering::Equal))
                .then_some(())
                .ok_or(OpenError::Unstable)
        })
        .map(Self)
        .map_err(|error| match error {
            OpenError::Io(error) => error,
            _ => super::invalid(),
        })
    }

    pub(super) fn child(&self, name: &str) -> io::Result<Self> {
        Self::open(&self.0.path().join(name), false)
    }

    pub(super) fn create(&self, name: &str) -> io::Result<Self> {
        let path = self.0.path().join(name);
        private_fs::create_dir(&path)?;
        Self::open(&path, false)
    }

    pub(in crate::ability_catalog) fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let mut file = private_fs::create_new_file(&self.0.path().join(name))?;
        file.write_all(bytes)?;
        file.sync_all()
    }

    pub(in crate::ability_catalog) fn read(&self, name: &str, limit: u64) -> io::Result<Vec<u8>> {
        profile_fs::read_bounded_no_follow(&self.0.path().join(name), limit)
    }

    pub(super) fn names(&self, limit: usize) -> io::Result<Vec<OsString>> {
        // HeldRoot keeps every path component from being renamed while enumerating it.
        fs::read_dir(self.0.path())?
            .take(limit)
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect()
    }

    pub(super) fn publish(&self, source: &str, destination: &str) -> io::Result<()> {
        // Use the profile store's write-through rename for durability; Windows
        // has no POSIX directory fsync. The root handle pins both paths.
        profile_fs::rename_write_through(
            &self.0.path().join(source),
            &self.0.path().join(destination),
            false,
        )
    }

    pub(in crate::ability_catalog) fn sync(&self) -> io::Result<()> {
        Ok(())
    }

    pub(in crate::ability_catalog) fn replace_file(
        &self,
        source: &str,
        name: &str,
    ) -> io::Result<()> {
        profile_fs::rename_write_through(
            &self.0.path().join(source),
            &self.0.path().join(name),
            true,
        )
    }

    pub(in crate::ability_catalog) fn remove_file(&self, name: &str) -> io::Result<()> {
        fs::remove_file(self.0.path().join(name))
    }

    pub(super) fn remove_tree(&self, name: &str) -> io::Result<()> {
        let path = self.0.path().join(name);
        let metadata = fs::symlink_metadata(&path)?;
        let attributes = metadata.file_attributes();
        if attributes & 0x10 == 0 {
            fs::remove_file(path)
        } else if attributes & 0x400 != 0 {
            fs::remove_dir(path)
        } else {
            fs::remove_dir_all(path)
        }
    }
}
