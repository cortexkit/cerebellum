//! Raw named-pipe operations; connection and authentication policy live in callers.

use std::ffi::{OsStr, OsString};
use std::io;
use std::num::NonZeroU32;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
pub use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;
use windows_sys::Win32::Foundation::{
    GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::{
    GetNamedPipeClientProcessId, GetNamedPipeServerProcessId, WaitNamedPipeW,
};

mod overlapped;
pub use overlapped::OverlappedPipe;

const OBJECT_NAME_INFORMATION: i32 = 1;

#[link(name = "ntdll")]
extern "system" {
    fn NtQueryObject(
        handle: HANDLE,
        information_class: i32,
        information: *mut std::ffi::c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
}

/// Open a local overlapped pipe client and return the FILETIME sampled before CreateFileW.
pub fn open_named_pipe_client(name: &OsStr) -> io::Result<(OwnedHandle, u64)> {
    let name = wide_name(name)?;
    let connected_at = crate::system_time_100ns();
    // SAFETY: name is NUL-terminated; all optional pointers are null. The
    // flags request duplex overlapped I/O without granting impersonation.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateFileW returned a new owned handle, not INVALID_HANDLE_VALUE.
    Ok((
        unsafe { OwnedHandle::from_raw_handle(handle) },
        connected_at,
    ))
}

/// Create a fixture-only instance with default security. The production
/// listener supplies its own explicit security descriptor instead.
#[cfg(feature = "bridge-test-identities")]
pub fn create_test_pipe_instance_default_security(
    name: &OsStr,
    buffer_bytes: u32,
) -> io::Result<OwnedHandle> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS};
    let name = wide_name(name)?;
    // SAFETY: name is NUL-terminated. Null security attributes request the
    // process's default DACL and a non-inheritable handle.
    let handle = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS,
            1,
            buffer_bytes,
            buffer_bytes,
            0,
            null(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateNamedPipeW returned an independently owned handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

pub fn named_pipe_client_pid(pipe: BorrowedHandle<'_>) -> io::Result<u32> {
    let mut pid = 0;
    // SAFETY: the pipe handle is borrowed for the call and pid is writable.
    bool_result(unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut pid) })?;
    Ok(pid)
}

pub fn named_pipe_server_pid(pipe: BorrowedHandle<'_>) -> io::Result<u32> {
    let mut pid = 0;
    // SAFETY: the pipe handle is borrowed for the call and pid is writable.
    bool_result(unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) })?;
    Ok(pid)
}

/// Read the pipe name from an existing handle, without opening a second handle.
pub fn read_named_pipe_name(pipe: BorrowedHandle<'_>) -> io::Result<OsString> {
    // GetFileInformationByHandleEx excludes pipe handles. Query the kernel
    // object name instead, with aligned storage for its UNICODE_STRING.
    let mut information = [0usize; 256];
    let capacity = std::mem::size_of_val(&information);
    let mut returned = 0;
    // SAFETY: the handle is borrowed and the output buffers are writable.
    let status = unsafe {
        NtQueryObject(
            pipe.as_raw_handle(),
            OBJECT_NAME_INFORMATION,
            information.as_mut_ptr().cast(),
            capacity as u32,
            &mut returned,
        )
    };
    if status != 0 {
        return Err(io::Error::other(format!(
            "pipe object name query returned {status:#x}"
        )));
    }
    let header = std::mem::size_of::<UNICODE_STRING>();
    let returned = returned as usize;
    if !(header..=capacity).contains(&returned) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let base = information.as_ptr().cast::<u8>();
    // SAFETY: the buffer is pointer-aligned and contains a full initialized header.
    let name = unsafe { base.cast::<UNICODE_STRING>().read() };
    let bytes = usize::from(name.Length);
    let offset = (name.Buffer as usize).wrapping_sub(base as usize);
    if bytes == 0
        || !bytes.is_multiple_of(2)
        || !offset.is_multiple_of(2)
        || offset < header
        || offset > returned
        || bytes > returned - offset
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // SAFETY: the validated aligned range is contained in the initialized output buffer.
    let name = unsafe { std::slice::from_raw_parts(base.add(offset).cast(), bytes / 2) };
    Ok(OsString::from_wide(name))
}

/// Wait for an available pipe instance. A successful wait does not reserve it.
pub fn wait_named_pipe(name: &OsStr, timeout_ms: NonZeroU32) -> io::Result<()> {
    let name = wide_name(name)?;
    // SAFETY: name points to a live NUL-terminated UTF-16 string.
    bool_result(unsafe { WaitNamedPipeW(name.as_ptr(), timeout_ms.get()) })
}

fn wide_name(name: &OsStr) -> io::Result<Vec<u16>> {
    let mut name: Vec<_> = name.encode_wide().collect();
    if name.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    name.push(0);
    Ok(name)
}

fn bool_result(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsHandle;

    #[tokio::test]
    async fn pipe_name_and_server_pid_are_readable_from_a_write_only_client() {
        let name = format!(r"\\.\pipe\ck-stdio-reading-{}", std::process::id());
        let sid = crate::current_process_token_user_sid().unwrap();
        let _server = crate::create_named_pipe_instance(&name, &[&sid], true, true).unwrap();
        let client = std::fs::OpenOptions::new().write(true).open(&name).unwrap();
        assert_eq!(
            named_pipe_server_pid(client.as_handle()).unwrap(),
            std::process::id()
        );
        let observed = read_named_pipe_name(client.as_handle()).unwrap();
        assert_eq!(
            observed.to_str().unwrap().rsplit('\\').next(),
            name.rsplit('\\').next(),
        );
    }
}
