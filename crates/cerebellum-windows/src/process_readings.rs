use crate::windows::{empty_file_time, file_time_ticks, RetainedProcessHandle};
use std::{io, mem::size_of, ptr::null_mut};
use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessBasicInformation, ProcessCommandLineInformation,
};
use windows_sys::Win32::Foundation::{
    RtlNtStatusToDosError, STATUS_BUFFER_OVERFLOW, STATUS_BUFFER_TOO_SMALL,
    STATUS_INFO_LENGTH_MISMATCH, UNICODE_STRING, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows_sys::Win32::System::Threading::{WaitForSingleObject, PROCESS_BASIC_INFORMATION};

/// Wall-clock time, in the same FILETIME units as process creation times.
pub fn system_time_100ns() -> u64 {
    let mut time = empty_file_time();
    // SAFETY: time points to a writable FILETIME.
    unsafe { GetSystemTimePreciseAsFileTime(&mut time) };
    file_time_ticks(time)
}

impl RetainedProcessHandle {
    /// Read the command line Windows reports for this retained process.
    pub fn command_line_utf16(&self) -> io::Result<Vec<u16>> {
        let mut bytes = 0;
        // SAFETY: A null buffer asks Windows for the command-line buffer size.
        let status = unsafe {
            NtQueryInformationProcess(
                self.raw_handle(),
                ProcessCommandLineInformation,
                null_mut(),
                0,
                &mut bytes,
            )
        };
        if !matches!(
            status,
            STATUS_INFO_LENGTH_MISMATCH | STATUS_BUFFER_TOO_SMALL | STATUS_BUFFER_OVERFLOW
        ) {
            return Err(status_error(status));
        }
        if !(size_of::<UNICODE_STRING>()..=size_of::<UNICODE_STRING>() + 2 * u16::MAX as usize)
            .contains(&(bytes as usize))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut buffer = vec![0_usize; (bytes as usize).div_ceil(size_of::<usize>())];
        // SAFETY: The allocation is pointer aligned and at least `bytes` long.
        let status = unsafe {
            NtQueryInformationProcess(
                self.raw_handle(),
                ProcessCommandLineInformation,
                buffer.as_mut_ptr().cast(),
                bytes,
                null_mut(),
            )
        };
        if status < 0 {
            return Err(status_error(status));
        }
        // SAFETY: The buffer is aligned and holds the initialized header.
        let line = unsafe { &*buffer.as_ptr().cast::<UNICODE_STRING>() };
        if line.Length == 0 {
            return Ok(Vec::new());
        }
        let offset = (line.Buffer as usize)
            .checked_sub(buffer.as_ptr() as usize)
            .filter(|offset| *offset >= size_of::<UNICODE_STRING>())
            .ok_or(io::ErrorKind::InvalidData)?;
        let length = usize::from(line.Length);
        if offset.saturating_add(length) > bytes as usize
            || !offset.is_multiple_of(size_of::<u16>())
            || !length.is_multiple_of(size_of::<u16>())
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // SAFETY: The checked subrange starts at an aligned UTF-16 address
        // inside our buffer and spans exactly `length` bytes.
        Ok(unsafe {
            let start = buffer.as_ptr().cast::<u8>().add(offset).cast::<u16>();
            std::slice::from_raw_parts(start, length / size_of::<u16>()).to_vec()
        })
    }

    /// Read the inherited parent PID from this retained process object.
    pub fn parent_pid(&self) -> io::Result<u32> {
        let mut info = PROCESS_BASIC_INFORMATION::default();
        // SAFETY: the retained handle is live and info is writable with the
        // layout and size required for the process basic information class.
        let status = unsafe {
            NtQueryInformationProcess(
                self.raw_handle(),
                ProcessBasicInformation,
                (&mut info as *mut PROCESS_BASIC_INFORMATION).cast(),
                size_of::<PROCESS_BASIC_INFORMATION>() as u32,
                null_mut(),
            )
        };
        if status < 0 {
            return Err(status_error(status));
        }
        u32::try_from(info.InheritedFromUniqueProcessId).map_err(io::Error::other)
    }

    /// Poll the exit signal without waiting. Requires a handle opened with SYNCHRONIZE.
    pub fn exit_signaled(&self) -> io::Result<bool> {
        // SAFETY: the process handle is live.
        match unsafe { WaitForSingleObject(self.raw_handle(), 0) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

fn status_error(status: i32) -> io::Error {
    // SAFETY: Converting a status by value does not dereference memory.
    io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) as i32 })
}
