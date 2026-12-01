//! Windows thread-object readings for the native spawn fixtures.

use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationThread, ThreadQuerySetWin32StartAddress,
};
use windows_sys::Win32::Foundation::{
    LocalFree, ERROR_NO_MORE_FILES, HMODULE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32EnumProcessModules, K32GetModuleFileNameExW, K32GetModuleInformation, MODULEINFO,
};
use windows_sys::Win32::System::Threading::{
    GetProcessIdOfThread, GetThreadDescription, OpenThread,
};
pub use windows_sys::Win32::System::Threading::{
    PROCESS_SUSPEND_RESUME, PROCESS_VM_OPERATION, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION,
    THREAD_SET_CONTEXT, THREAD_SUSPEND_RESUME,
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

/// Read the Windows-reported start address, not the current instruction pointer.
pub fn thread_start_address(thread: &OwnedHandle, pid: u32) -> io::Result<usize> {
    // SAFETY: The thread handle is live. Check its process in case the thread
    // identifier was reused after the snapshot but before the fixture opened it.
    let owner = unsafe { GetProcessIdOfThread(thread.as_raw_handle()) };
    if owner == 0 {
        return Err(io::Error::last_os_error());
    }
    if owner != pid {
        return Err(io::Error::other(
            "thread no longer belongs to the target process",
        ));
    }
    let mut address = null::<std::ffi::c_void>();
    // SAFETY: This information class writes one pointer-sized address to the
    // output slot. The result is a number in the target process, not dereferenced.
    let status = unsafe {
        NtQueryInformationThread(
            thread.as_raw_handle(),
            ThreadQuerySetWin32StartAddress,
            std::ptr::from_mut(&mut address).cast(),
            size_of::<usize>() as u32,
            null_mut(),
        )
    };
    if status < 0 || address.is_null() {
        return Err(io::Error::other(format!(
            "NtQueryInformationThread start address unavailable (NTSTATUS {status:#x})"
        )));
    }
    Ok(address.addr())
}

/// Look up addresses against the target process's loaded images, using the
/// fixture's existing child handle rather than opening a new process handle.
pub fn thread_start_modules(
    process: BorrowedHandle<'_>,
    addresses: &[usize],
) -> io::Result<Vec<Option<String>>> {
    if addresses.is_empty() {
        return Ok(Vec::new());
    }
    let mut names = vec![None; addresses.len()];
    for module in process_modules(process)? {
        let mut info = MODULEINFO::default();
        // SAFETY: The child handle and output buffer are live. PSAPI interprets
        // the module handle in that child, not in this process.
        if unsafe {
            K32GetModuleInformation(
                process.as_raw_handle(),
                module,
                &mut info,
                size_of::<MODULEINFO>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let base = info.lpBaseOfDll.addr();
        let Some(end) = base.checked_add(info.SizeOfImage as usize) else {
            return Err(io::Error::other("invalid loaded image range"));
        };
        let range = base..end;
        if addresses.iter().any(|address| range.contains(address)) {
            let name = module_file_name(process, module)?;
            for (address, entry) in addresses.iter().zip(&mut names) {
                if range.contains(address) {
                    *entry = Some(name.clone());
                }
            }
        }
    }
    Ok(names)
}

fn process_modules(process: BorrowedHandle<'_>) -> io::Result<Vec<HMODULE>> {
    let mut modules = vec![null_mut(); 128];
    for _ in 0..4 {
        let bytes = u32::try_from(size_of_val(modules.as_slice())).map_err(io::Error::other)?;
        let mut needed = 0;
        // SAFETY: The buffer has `bytes` writable bytes and the child handle is live.
        if unsafe {
            K32EnumProcessModules(
                process.as_raw_handle(),
                modules.as_mut_ptr(),
                bytes,
                &mut needed,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let count = needed as usize / size_of::<HMODULE>();
        if needed <= bytes {
            modules.truncate(count);
            return Ok(modules);
        }
        modules.resize(count, null_mut());
    }
    Err(io::Error::other("loaded module list did not stabilize"))
}

fn module_file_name(process: BorrowedHandle<'_>, module: HMODULE) -> io::Result<String> {
    let mut path = vec![0_u16; 32_768];
    // SAFETY: The child handle and buffer are live, and the length is in UTF-16 units.
    let len = unsafe {
        K32GetModuleFileNameExW(
            process.as_raw_handle(),
            module,
            path.as_mut_ptr(),
            path.len() as u32,
        )
    } as usize;
    if len == 0 {
        Err(io::Error::last_os_error())
    } else if len >= path.len() - 1 {
        Err(io::Error::other("loaded module path may be truncated"))
    } else {
        Ok(String::from_utf16_lossy(&path[..len]))
    }
}
