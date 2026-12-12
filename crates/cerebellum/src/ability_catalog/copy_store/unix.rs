use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Component, Path},
};

use rustix::fs::{mkdirat, open, openat, renameat, unlinkat, AtFlags, Dir, Mode, OFlags};

pub(in crate::ability_catalog) struct Directory(File);

const WALK: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

impl Directory {
    pub(in crate::ability_catalog) fn open(path: &Path, create: bool) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(super::invalid());
        }
        let mut current = Self(open("/", WALK, Mode::empty())?.into());
        for component in path.components() {
            let name = match component {
                Component::RootDir => continue,
                Component::Normal(name) => name,
                _ => return Err(super::invalid()),
            };
            // The parent descriptor, not a joined pathname, anchors every lookup.
            let mut next = openat(&current.0, name, WALK, Mode::empty());
            if create && matches!(next, Err(rustix::io::Errno::NOENT)) {
                match mkdirat(&current.0, name, Mode::RWXU) {
                    Ok(()) => {
                        if let Err(error) = current.sync() {
                            // A retry must not mistake an unsynced new ancestor for a durable one.
                            let _ = unlinkat(&current.0, name, AtFlags::REMOVEDIR);
                            return Err(error);
                        }
                    }
                    Err(rustix::io::Errno::EXIST) => (),
                    Err(error) => return Err(error.into()),
                }
                next = openat(&current.0, name, WALK, Mode::empty());
            }
            current = Self(next?.into());
        }
        current.private()?;
        Ok(current)
    }

    fn private(&self) -> io::Result<()> {
        let metadata = self.0.metadata()?;
        if metadata.uid() != rustix::process::geteuid().as_raw() || metadata.mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }

    pub(super) fn child(&self, name: &str) -> io::Result<Self> {
        let directory = Self(openat(&self.0, name, WALK, Mode::empty())?.into());
        directory.private()?;
        Ok(directory)
    }

    pub(super) fn create(&self, name: &str) -> io::Result<Self> {
        mkdirat(&self.0, name, Mode::RWXU)?;
        self.child(name)
    }

    pub(in crate::ability_catalog) fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        // Exclusive, owner-only creation prevents a planted entry from capturing writes.
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut file = File::from(openat(&self.0, name, flags, Mode::RUSR | Mode::WUSR)?);
        file.write_all(bytes)?;
        file.sync_all()
    }

    pub(in crate::ability_catalog) fn read(&self, name: &str, limit: u64) -> io::Result<Vec<u8>> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        let file = File::from(openat(&self.0, name, flags, Mode::empty())?);
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > limit {
            return Err(super::invalid());
        }
        let mut bytes = Vec::new();
        file.take(limit + 1).read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    pub(super) fn names(&self, limit: usize) -> io::Result<Vec<OsString>> {
        let mut names = Vec::new();
        for entry in Dir::read_from(&self.0)? {
            let entry = entry?;
            let name = entry.file_name().to_bytes();
            if matches!(name, b"." | b"..") {
                continue;
            }
            names.push(OsString::from_vec(name.to_vec()));
            if names.len() == limit {
                break;
            }
        }
        Ok(names)
    }

    pub(in crate::ability_catalog) fn publish(
        &self,
        source: &str,
        destination: &str,
    ) -> io::Result<()> {
        renameat(&self.0, source, &self.0, destination)?;
        Ok(())
    }

    pub(in crate::ability_catalog) fn sync(&self) -> io::Result<()> {
        self.0.sync_all()
    }

    pub(in crate::ability_catalog) fn replace_file(
        &self,
        source: &str,
        name: &str,
    ) -> io::Result<()> {
        self.publish(source, name)
    }

    pub(in crate::ability_catalog) fn remove_file(&self, name: &str) -> io::Result<()> {
        Ok(unlinkat(&self.0, name, AtFlags::empty())?)
    }

    pub(super) fn remove_tree(&self, name: &str) -> io::Result<()> {
        self.remove_entry(name.as_ref(), 0)
    }

    fn remove_entry(&self, name: &std::ffi::OsStr, depth: usize) -> io::Result<()> {
        // Package copies are flat. Bound the depth even if someone changes one on disk.
        if depth > 32 {
            return Err(super::invalid());
        }
        match openat(&self.0, name, WALK, Mode::empty()) {
            Ok(directory) => {
                let directory = Self(directory.into());
                for child in Dir::read_from(&directory.0)? {
                    let child = child?;
                    let child = child.file_name().to_bytes();
                    if !matches!(child, b"." | b"..") {
                        directory.remove_entry(std::ffi::OsStr::from_bytes(child), depth + 1)?;
                    }
                }
                unlinkat(&self.0, name, AtFlags::REMOVEDIR)?;
            }
            Err(rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) => {
                unlinkat(&self.0, name, AtFlags::empty())?;
            }
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }
}
