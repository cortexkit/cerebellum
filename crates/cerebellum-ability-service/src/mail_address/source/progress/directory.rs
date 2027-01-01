//! File operations confined to the private progress directory.

use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

pub(super) struct Directory {
    path: PathBuf,
    handle: File,
}

impl Directory {
    pub(super) fn open(path: &Path) -> io::Result<Option<Self>> {
        // Resolve ancestors on Windows so a redirected data home is usable,
        // without ever following a junction in place of the progress directory.
        #[cfg(windows)]
        let resolved = resolve_ancestors(path);
        #[cfg(windows)]
        let path = resolved.as_path();
        match open_directory(path) {
            Ok(handle) => Ok(Some(Self {
                path: path.to_path_buf(),
                handle,
            })),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
    pub(super) fn ensure(path: &Path) -> io::Result<Self> {
        if let Some(tree) = Self::open(path)? {
            return Ok(tree);
        }
        #[cfg(windows)]
        let resolved = resolve_ancestors(path);
        #[cfg(windows)]
        let path = resolved.as_path();
        cerebellum_core::private_fs::create_dir_all_durable(path)?;
        Self::open(path)?.ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    #[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
    pub(super) fn each_name(&self, mut visit: impl FnMut(&str)) -> io::Result<()> {
        const MAX_ENTRIES: usize = 20_000;
        for entry in fs::read_dir(&self.path)?.take(MAX_ENTRIES) {
            if let Ok(name) = entry?.file_name().into_string() {
                visit(&name);
            }
        }
        self.recheck()
    }

    pub(super) fn read(&self, name: &str, max_bytes: usize) -> io::Result<Option<Vec<u8>>> {
        let file = match self.open_entry(name) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let metadata = file.metadata()?;
        if !regular_file(&metadata) || metadata.len() > max_bytes as u64 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut bytes = Vec::new();
        file.take(max_bytes as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > max_bytes {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.recheck()?;
        Ok(Some(bytes))
    }

    // Different assignments share this lock only while changing the directory.
    // Reads do not create a directory, lock, floor or assignment file.
    #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
    pub(super) fn lock(&self) -> io::Result<File> {
        const LOCK: &str = ".progress.lock";
        #[cfg(unix)]
        let file = self.open_unix(LOCK, rustix::fs::OFlags::RDWR | rustix::fs::OFlags::CREATE)?;
        #[cfg(windows)]
        let file = cerebellum_core::private_fs::open_lock(&self.path.join(LOCK))?;
        if !regular_file(&file.metadata()?) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        file.try_lock()?;
        self.recheck()?;
        Ok(file)
    }

    #[cfg(test)]
    pub(super) fn remove(&self, name: &str) -> io::Result<()> {
        if self
            .open_entry(name)
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        {
            return Ok(());
        }
        let _lock = self.lock()?;
        self.recheck()?;
        match self.unlink(name) {
            Ok(()) => self.sync(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
    pub(super) fn prune(
        &self,
        candidate: impl Fn(&str) -> bool,
        current: impl Fn() -> bool,
    ) -> io::Result<()> {
        const MAX_ENTRIES: usize = 20_000;
        let mut candidates = Vec::new();
        for entry in fs::read_dir(&self.path)?.take(MAX_ENTRIES) {
            let entry = entry?;
            if let Ok(name) = entry.file_name().into_string() {
                if candidate(&name) && entry.file_type()?.is_file() {
                    candidates.push(name);
                }
            }
        }
        if candidates.is_empty() || !current() {
            return Ok(());
        }
        let _lock = self.lock()?;
        for name in candidates {
            let is_regular = self
                .open_entry(&name)
                .and_then(|file| file.metadata())
                .is_ok_and(|metadata| regular_file(&metadata));
            if is_regular {
                self.recheck()?;
                if !current() {
                    break;
                }
                self.unlink(&name)?;
                self.sync()?;
            }
        }
        Ok(())
    }

    #[cfg(all(unix, any(any(test, ability_fixtures), mail_source_reviewed)))]
    pub(super) fn replace(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        use std::{
            io::Write as _,
            sync::atomic::{AtomicU64, Ordering},
        };

        use rustix::fs::{renameat, OFlags};

        static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
        let (temporary, mut file) = loop {
            let temporary = format!(
                ".progress.{}.{}.tmp",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            );
            match self.open_unix(&temporary, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL) {
                Ok(file) => break (temporary, file),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        };
        let installed = (|| {
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            self.recheck()?;
            #[cfg(test)]
            if FAIL_REPLACE.take() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            renameat(&self.handle, temporary.as_str(), &self.handle, name)?;
            self.sync()
        })();
        if installed.is_err() {
            let _ = self.unlink(&temporary);
        }
        installed
    }

    #[cfg(all(windows, any(any(test, ability_fixtures), mail_source_reviewed)))]
    pub(super) fn replace(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        #[cfg(test)]
        if FAIL_REPLACE.take() {
            use cerebellum_core::file_replace::replacement_faults::{with_fault, Fault};
            let path = self.path.join(name);
            return with_fault(&path, Fault::Rename, || {
                cerebellum_core::file_replace::write_atomically(&path, bytes)
            });
        }
        cerebellum_core::file_replace::write_atomically(&self.path.join(name), bytes)
    }

    #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
    pub(super) fn sync(&self) -> io::Result<()> {
        #[cfg(unix)]
        self.handle.sync_all()?;
        self.recheck()
    }

    #[cfg(unix)]
    fn recheck(&self) -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let still_there = open_directory(&self.path)?.metadata()?;
        let ours = self.handle.metadata()?;
        if (still_there.dev(), still_there.ino()) != (ours.dev(), ours.ino()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    #[cfg(windows)]
    fn recheck(&self) -> io::Result<()> {
        // The lifetime of the handle pins this directory in the filesystem.
        self.handle.metadata().map(|_| ())
    }

    #[cfg(unix)]
    fn open_unix(&self, name: &str, flags: rustix::fs::OFlags) -> io::Result<File> {
        use rustix::fs::{openat, Mode, OFlags};
        Ok(File::from(openat(
            &self.handle,
            name,
            flags | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?))
    }

    #[cfg(unix)]
    fn open_entry(&self, name: &str) -> io::Result<File> {
        self.open_unix(name, rustix::fs::OFlags::RDONLY)
    }

    #[cfg(windows)]
    fn open_entry(&self, name: &str) -> io::Result<File> {
        open_windows(&self.path.join(name), false)
    }

    #[cfg(all(unix, any(any(test, ability_fixtures), mail_source_reviewed)))]
    fn unlink(&self, name: &str) -> io::Result<()> {
        Ok(rustix::fs::unlinkat(
            &self.handle,
            name,
            rustix::fs::AtFlags::empty(),
        )?)
    }

    #[cfg(all(windows, any(any(test, ability_fixtures), mail_source_reviewed)))]
    fn unlink(&self, name: &str) -> io::Result<()> {
        fs::remove_file(self.path.join(name))
    }
}

#[cfg(test)]
thread_local! {
    pub(in crate::mail_address) static FAIL_REPLACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn regular_file(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    if is_reparse(metadata) {
        return false;
    }
    metadata.is_file()
}

#[cfg(unix)]
fn open_directory(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::PermissionsExt;

    use rustix::fs::{open, Mode, OFlags};
    let handle = File::from(open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    if handle.metadata()?.permissions().mode() & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(handle)
}

#[cfg(windows)]
fn open_directory(path: &Path) -> io::Result<File> {
    let handle = open_windows(path, true)?;
    let metadata = handle.metadata()?;
    if is_reparse(&metadata) || !metadata.is_dir() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(handle)
}

#[cfg(windows)]
fn is_reparse(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
}

#[cfg(windows)]
fn open_windows(path: &Path, directory: bool) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;

    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    fs::OpenOptions::new()
        .read(true)
        .share_mode(if directory { 3 } else { 7 })
        .custom_flags(OPEN_REPARSE_POINT | if directory { BACKUP_SEMANTICS } else { 0 })
        .open(path)
}

#[cfg(windows)]
fn resolve_ancestors(path: &Path) -> PathBuf {
    path.ancestors()
        .skip(1)
        .find_map(|ancestor| {
            let canonical = fs::canonicalize(ancestor).ok()?;
            Some(canonical.join(path.strip_prefix(ancestor).ok()?))
        })
        .unwrap_or_else(|| path.to_owned())
}
