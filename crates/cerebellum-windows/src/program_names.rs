//! Kernel names of a running program and of the folder it should be in.
//!
//! A drive letter is only a link, and Windows looks it up in the caller's own
//! logon session first. An ordinary account can therefore make `C:` mean any
//! folder it likes for every program in its session, this one included. The
//! readers here never go through that lookup: folders are opened through the
//! machine-wide list of drive letters and programs by their volume's device
//! name. Every open asks for attributes only, because Windows refuses more
//! for a Store app's files.

use crate::identity::{final_path, process_native_path};
use crate::image_namespace::on_fixed_local_volume;
use crate::RetainedProcessHandle;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::{fs::OpenOptionsExt, io::AsHandle};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, VOLUME_NAME_NT,
};

#[cfg(test)]
mod tests;

/// The drive letters every logon session shares. Only administrators and the
/// system can change this list.
const MACHINE_DRIVES: &str = r"\\?\GLOBALROOT\GLOBAL??\";

impl RetainedProcessHandle {
    /// The program's name as Windows recorded it when the process started, as
    /// `\Device\HarddiskVolumeN\...`. Junctions and mapped drives are already
    /// resolved in it, an 8.3 name or an unusual letter case is not, and
    /// renaming the file later doesn't change it.
    pub fn native_start_name(&self) -> io::Result<String> {
        process_native_path(self.as_handle())
    }
}

/// A file or folder held open for its attributes, so that its name can be read
/// from the open object.
#[derive(Debug)]
pub struct HeldName(File);

impl HeldName {
    /// The normalized name of the open object, as `\Device\HarddiskVolumeN\...`.
    pub fn final_native_path(&self) -> io::Result<String> {
        final_path(&self.0, FILE_NAME_NORMALIZED | VOLUME_NAME_NT)
    }

    /// Whether the open object is on a local disk without removable media.
    pub fn fixed_local_volume(&self) -> io::Result<bool> {
        on_fixed_local_volume(&self.0)
    }
}

fn open_attributes(path: &str, flags: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(flags)
        .open(path)
}

fn open_folder(path: &str) -> io::Result<HeldName> {
    // CreateFileW opens a folder only with backup semantics.
    let folder = open_attributes(path, FILE_FLAG_BACKUP_SEMANTICS)?;
    if !folder.metadata()?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    Ok(HeldName(folder))
}

/// Open the folder `X:\...` through the machine-wide drive letters.
pub fn open_machine_folder(drive_path: &str) -> io::Result<HeldName> {
    open_folder(&format!("{MACHINE_DRIVES}{drive_path}"))
}

/// Open the folder `X:\...` through this logon session's drive letters, which
/// an ordinary account can redirect. Only the test of that attack uses this.
#[cfg(any(test, all(feature = "desk-probe", debug_assertions)))]
pub fn open_session_folder(drive_path: &str) -> io::Result<HeldName> {
    open_folder(&format!(r"\\?\{drive_path}"))
}

/// Open a file by its `\Device\...` name. Links are followed, so that a link
/// put in the program's place since it started shows up as another final name.
pub fn open_native_file(native: &str) -> io::Result<HeldName> {
    if !native.starts_with(r"\Device\") {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    open_attributes(&format!(r"\\?\GLOBALROOT{native}"), 0).map(HeldName)
}
