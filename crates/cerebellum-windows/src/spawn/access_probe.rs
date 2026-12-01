//! Windows thread-object readings for the native spawn fixtures.

use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{LocalFree, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows_sys::Win32::System::Threading::{GetThreadDescription, OpenThread};
pub use windows_sys::Win32::System::Threading::{
    PROCESS_SUSPEND_RESUME, PROCESS_VM_OPERATION, THREAD_GET_CONTEXT, THREAD_SET_CONTEXT,
    THREAD_SUSPEND_RESUME,
};

pub fn thread_ids(pid: u32) -> io::Result<Vec<u32>> {
    // SAFETY: Toolhelp returns a new snapshot handle; thread snapshots ignore the PID argument.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The valid snapshot handle was just returned and is owned by this function.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..THREADENTRY32::default()
    };
    // SAFETY: The snapshot and the correctly sized output are live.
    let mut found = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
    let mut ids = Vec::new();
    while found != 0 {
        if entry.th32OwnerProcessID == pid {
            ids.push(entry.th32ThreadID);
        }
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        // SAFETY: The snapshot and the correctly sized output are live.
        found = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
        return Err(error);
    }
    ids.sort_unstable();
    Ok(ids)
}

pub fn open_thread_with_access(tid: u32, access: u32) -> io::Result<OwnedHandle> {
    // SAFETY: OpenThread consumes only scalar arguments and returns a fresh handle or null.
    let raw = unsafe { OpenThread(access, 0, tid) };
    if raw.is_null() {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: OpenThread transferred ownership of the new handle.
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }
}

pub fn thread_description(thread: &OwnedHandle) -> io::Result<String> {
    let mut description = null_mut();
    // SAFETY: The thread handle and output pointer are live. On success Windows
    // returns a nul-terminated UTF-16 string that this caller frees with LocalFree.
    unsafe {
        let status = GetThreadDescription(thread.as_raw_handle(), &mut description);
        if status < 0 {
            return Err(io::Error::other(format!(
                "GetThreadDescription HRESULT {status:#x}"
            )));
        }
        let mut len = 0;
        while *description.add(len) != 0 {
            len += 1;
        }
        let name = String::from_utf16_lossy(std::slice::from_raw_parts(description, len));
        LocalFree(description.cast());
        Ok(name)
    }
}
