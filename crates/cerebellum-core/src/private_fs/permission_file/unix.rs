use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use rustix::fs::OFlags;

pub(super) fn open(path: &Path, directory: bool) -> io::Result<File> {
    let mut flags = OFlags::NOFOLLOW | OFlags::NONBLOCK;
    if directory {
        flags |= OFlags::DIRECTORY;
    }
    OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(path)
}

pub(super) fn names(path: &Path, file: &File) -> io::Result<bool> {
    let named = fs::symlink_metadata(path)?;
    let held = file.metadata()?;
    Ok(!named.is_symlink() && (named.dev(), named.ino()) == (held.dev(), held.ino()))
}

pub(super) struct Subject {
    uid: u32,
    #[cfg(target_os = "macos")]
    uuids: Option<([u8; 16], [u8; 16])>,
}

impl Subject {
    pub(super) fn new() -> Self {
        Self {
            uid: rustix::process::geteuid().as_raw(),
            #[cfg(target_os = "macos")]
            uuids: None,
        }
    }

    pub(super) fn trusts(&mut self, file: &File, directory: bool) -> io::Result<bool> {
        let metadata = file.metadata()?;
        if (if directory {
            !metadata.is_dir()
        } else {
            !metadata.is_file()
        }) || metadata.uid() != self.uid
            || metadata.mode() & 0o022 != 0
        {
            return Ok(false);
        }
        // On Linux the group bits include the POSIX access list mask, which
        // also limits writes by named users and groups in the list.
        #[cfg(target_os = "macos")]
        if !self.trusts_acl(file)? {
            return Ok(false);
        }
        Ok(true)
    }

    #[cfg(target_os = "macos")]
    fn trusts_acl(&mut self, file: &File) -> io::Result<bool> {
        use cerebellum_macos::file_acl::{file_access_list, user_uuid};

        const DENY: i32 = 2;
        // Write data, delete, append, delete child, write attributes, write
        // extended attributes, write security, or change owner (Darwin acl.h).
        const WRITE: u64 = (1 << 2)
            | (1 << 4)
            | (1 << 5)
            | (1 << 6)
            | (1 << 8)
            | (1 << 10)
            | (1 << 12)
            | (1 << 13);
        for entry in file_access_list(file)? {
            if entry.tag == DENY || entry.inherit_only || entry.permissions & WRITE == 0 {
                continue;
            }
            let (user, root) = match self.uuids {
                Some(uuids) => uuids,
                None => *self.uuids.insert((user_uuid(self.uid)?, user_uuid(0)?)),
            };
            if entry.subject != user && entry.subject != root {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
