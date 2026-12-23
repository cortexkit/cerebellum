use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::OnceLock;

use cerebellum_windows::{
    current_process_token_user_sid, file_identity, profile_fs::file_access_list,
};

use crate::private_fs::is_reparse_point;

const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const GENERIC_READ: u32 = 0x8000_0000;
const READ_CONTROL: u32 = 0x0002_0000;
const READ_ATTRIBUTES: u32 = 0x80;
const SHARE_READ_WRITE: u32 = 0x03;

pub(super) fn open(path: &Path, directory: bool) -> io::Result<File> {
    if directory {
        // Keep the checked directory from being renamed while opening its child.
        OpenOptions::new()
            .access_mode(READ_CONTROL | READ_ATTRIBUTES)
            .share_mode(SHARE_READ_WRITE)
            .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
            .open(path)
    } else {
        OpenOptions::new()
            .access_mode(GENERIC_READ)
            .custom_flags(OPEN_REPARSE_POINT)
            .open(path)
    }
}

pub(super) fn names(path: &Path, file: &File) -> io::Result<bool> {
    let named = OpenOptions::new()
        .access_mode(READ_ATTRIBUTES)
        .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
        .open(path)?;
    Ok(!is_reparse_point(&named.metadata()?) && file_identity(&named)? == file_identity(file)?)
}

pub(super) struct Subject;

impl Subject {
    pub(super) fn new() -> Self {
        Self
    }

    pub(super) fn trusts(&mut self, file: &File, directory: bool) -> io::Result<bool> {
        let metadata = file.metadata()?;
        if is_reparse_point(&metadata)
            || (if directory {
                !metadata.is_dir()
            } else {
                !metadata.is_file()
            })
        {
            return Ok(false);
        }
        static USER: OnceLock<String> = OnceLock::new();
        let user = match USER.get() {
            Some(user) => user,
            None => {
                let _ = USER.set(current_process_token_user_sid()?);
                USER.get().expect("process user SID is set")
            }
        };
        let list = file_access_list(file)?;
        let trusted = |sid: &str| sid == user || matches!(sid, "S-1-5-18" | "S-1-5-32-544");
        if !trusted(&list.owner) {
            return Ok(false);
        }
        let Some(entries) = list.entries else {
            return Ok(false);
        };
        const INHERIT_ONLY: u8 = 0x08;
        // Generic write/all, change owner/list, delete, write attributes,
        // delete child, write extended attributes, append, or write data.
        const WRITE: u32 = 0x500d_0156;
        Ok(entries.into_iter().all(|entry| {
            entry.flags & INHERIT_ONLY != 0
                || entry.mask & WRITE == 0
                || matches!(entry.kind, 1 | 6 | 10 | 12) // deny entries
                || entry.allow_sid.as_deref().is_some_and(|sid| {
                    // OWNER RIGHTS refers to the verified owner of this object.
                    trusted(sid) || sid == "S-1-3-4"
                })
        }))
    }
}
