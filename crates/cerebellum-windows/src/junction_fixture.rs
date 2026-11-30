//! Create directory junctions (NTFS mount points) for tests.
//!
//! A junction is the other common directory reparse point besides a symbolic
//! link, and unlike a symbolic link any user may create one. Tests use it to
//! show that code which refuses reparse points also refuses junctions.

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io;
use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

// winioctl.h and winnt.h values, written out to avoid enabling another
// windows-sys feature for a test fixture.
const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00a4;
const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xa000_0003;

/// Create the empty directory `link` and make it a junction to the existing
/// absolute directory `target`.
pub fn create_test_junction(link: &Path, target: &Path) -> io::Result<()> {
    let target = target.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    let target = target.strip_prefix(r"\\?\").unwrap_or(target);
    let print: Vec<u16> = OsStr::new(target).encode_wide().collect();
    let substitute: Vec<u16> = OsStr::new(r"\??\")
        .encode_wide()
        .chain(print.iter().copied())
        .collect();
    let units = |len: usize| u16::try_from(len * 2).map_err(|_| io::ErrorKind::InvalidInput);
    // MountPointReparseBuffer: four u16 name offsets and lengths, then both
    // NUL-terminated names in one UTF-16 buffer.
    let mut names = substitute.clone();
    names.push(0);
    names.extend(&print);
    names.push(0);
    let mut buffer = Vec::new();
    buffer.extend(IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    buffer.extend((units(names.len())? + 8).to_le_bytes());
    buffer.extend(0_u16.to_le_bytes());
    buffer.extend(0_u16.to_le_bytes());
    buffer.extend(units(substitute.len())?.to_le_bytes());
    buffer.extend(units(substitute.len() + 1)?.to_le_bytes());
    buffer.extend(units(print.len())?.to_le_bytes());
    buffer.extend(names.iter().flat_map(|unit| unit.to_le_bytes()));

    std::fs::create_dir(link)?;
    let directory = OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(link)?;
    let mut returned = 0;
    // The directory handle is open for writing and the input buffer is a
    // complete mount-point reparse buffer of the stated length.
    let ok = unsafe {
        DeviceIoControl(
            directory.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            buffer.as_ptr().cast(),
            buffer.len() as u32,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
