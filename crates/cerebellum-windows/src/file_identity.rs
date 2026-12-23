use std::fs::File;
use std::io;
use std::mem::{size_of, MaybeUninit};
use std::os::windows::io::AsRawHandle;
use std::ptr::{null, null_mut};
#[cfg(debug_assertions)]
use windows_sys::Win32::Storage::FileSystem::SetFileInformationByHandle;
use windows_sys::Win32::Storage::FileSystem::{
    FileBasicInfo, FileIdInfo, FileStandardInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO,
    FILE_ID_INFO, FILE_STANDARD_INFO,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    volume_serial_number: u64,
    file_id: [u8; 16],
}

impl FileIdentity {
    pub fn volume_serial_number(&self) -> u64 {
        self.volume_serial_number
    }

    pub fn file_id(&self) -> [u8; 16] {
        self.file_id
    }
}

/// Read the kernel's identity for an open file or directory, without walking a path.
pub fn file_identity(file: &File) -> io::Result<FileIdentity> {
    let mut info = MaybeUninit::<FILE_ID_INFO>::uninit();
    // The handle remains valid through the call, and the buffer is a writable
    // FILE_ID_INFO, whose layout and size match the FileIdInfo request.
    let success = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            info.as_mut_ptr().cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    // Windows initializes the buffer on success.
    let info = unsafe { info.assume_init() };
    Ok(FileIdentity {
        volume_serial_number: info.VolumeSerialNumber,
        file_id: info.FileId.Identifier,
    })
}

/// Read the filesystem's metadata change time, separate from the last write time.
pub fn file_change_time(file: &File) -> io::Result<i64> {
    let mut info = MaybeUninit::<FILE_BASIC_INFO>::uninit();
    // The handle remains open and the writable buffer matches the FileBasicInfo request.
    let success = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            info.as_mut_ptr().cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    // Windows initializes the buffer on success.
    Ok(unsafe { info.assume_init() }.ChangeTime)
}

/// Read how many names (hard links) the file has.
pub fn file_link_count(file: &File) -> io::Result<u32> {
    let mut info = FILE_STANDARD_INFO::default();
    // The handle remains open and the writable buffer matches the FileStandardInfo request.
    let success = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStandardInfo,
            (&mut info as *mut FILE_STANDARD_INFO).cast(),
            size_of::<FILE_STANDARD_INFO>() as u32,
        )
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.NumberOfLinks)
}

/// Set a fixture's last write and change times, as a program that hides a write
/// could.
#[cfg(debug_assertions)]
pub fn set_file_times(file: &File, last_write_time: i64, change_time: i64) -> io::Result<()> {
    // Zero leaves a time or the attributes as they are.
    let info = FILE_BASIC_INFO {
        LastWriteTime: last_write_time,
        ChangeTime: change_time,
        ..Default::default()
    };
    // The handle remains open, and the buffer matches the FileBasicInfo request.
    let success = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileBasicInfo,
            (&info as *const FILE_BASIC_INFO).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Read the file's last entry number in its volume's change journal. Zero
/// means that the journal has no entry for it, or that the volume has none.
pub fn file_change_number(file: &File) -> io::Result<i64> {
    // This request accepts a handle with any access. Its output is the
    // journal's record of the file (Windows' USN_RECORD), which ends with the
    // file's name of at most 255 UTF-16 units.
    const FSCTL_READ_FILE_USN_DATA: u32 = 0x0009_00eb;
    #[repr(C, align(8))]
    struct Record([u8; 1024]);
    let mut record = Record([0; 1024]);
    let mut returned = 0;
    // The handle remains open, and the output buffer is writable for its whole
    // length and aligned for the record.
    let success = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_READ_FILE_USN_DATA,
            null(),
            0,
            record.0.as_mut_ptr().cast(),
            record.0.len() as u32,
            &mut returned,
            null_mut(),
        )
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    change_number_in(&record.0[..record.0.len().min(returned as usize)])
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

fn change_number_in(record: &[u8]) -> Option<i64> {
    let version = u16::from_le_bytes(record.get(4..6)?.try_into().ok()?);
    // The number follows the file's and its folder's references, of 8 bytes
    // each in version 2 and of 16 bytes each in version 3.
    let at = match version {
        2 => 24,
        3 => 40,
        _ => return None,
    };
    Some(i64::from_le_bytes(record.get(at..at + 8)?.try_into().ok()?))
}
