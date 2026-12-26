//! Lets a test look at a process as another program of the person does.

use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::{io, ptr::null_mut};

use windows_sys::Win32::Foundation::{
    GetLastError, LocalFree, ERROR_NOT_ALL_ASSIGNED, ERROR_SUCCESS, LUID,
};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges,
    Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
        SE_KERNEL_OBJECT,
    },
    LookupPrivilegeValueW, DACL_SECURITY_INFORMATION, LUID_AND_ATTRIBUTES, PSECURITY_DESCRIPTOR,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken};

use crate::spawn::security::Descriptor;

/// The access list of a process, as Windows writes it.
pub fn process_access_list(process: &impl AsHandle) -> io::Result<String> {
    let mut descriptor = null_mut();
    // SAFETY: The handle is live and the output is a writable descriptor pointer.
    let status = unsafe {
        GetSecurityInfo(
            process.as_handle().as_raw_handle(),
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let text = written(descriptor);
    // SAFETY: GetSecurityInfo allocated the descriptor, and nothing uses it now.
    unsafe { LocalFree(descriptor) };
    text
}

/// `list` the way Windows writes it, with its own short names for people.
pub fn as_windows_writes(list: &str) -> io::Result<String> {
    written(Descriptor::new(list)?.raw())
}

fn written(descriptor: PSECURITY_DESCRIPTOR) -> io::Result<String> {
    let mut text = null_mut();
    // SAFETY: The descriptor is live and the output is a writable text pointer.
    let done = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut text,
            null_mut(),
        )
    };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Windows returned terminated UTF-16 that is freed after the copy.
    unsafe {
        let length = (0..).take_while(|&unit| *text.add(unit) != 0).count();
        let copy = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        Ok(copy)
    }
}

/// The error of opening the process with `access`, or `None` if it opens.
pub fn open_process_error(pid: u32, access: u32) -> Option<i32> {
    // SAFETY: Both inputs are plain numbers.
    let handle = unsafe { OpenProcess(access, 0, pid) };
    if handle.is_null() {
        return io::Error::last_os_error().raw_os_error();
    }
    // SAFETY: The call returned a handle that nothing else owns.
    drop(unsafe { OwnedHandle::from_raw_handle(handle) });
    None
}

/// Give up the debug privilege of an administrator, which opens every process
/// whatever its access list says. The programs of a person don't have it.
pub fn give_up_debug_privilege() -> io::Result<()> {
    let mut token = null_mut();
    // SAFETY: The pseudo handle is always live and the output is writable.
    let opened = unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY | TOKEN_ADJUST_PRIVILEGES,
            &mut token,
        )
    };
    if opened == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The call returned a handle that nothing else owns.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut privilege = LUID::default();
    // SAFETY: The name is a constant wide string and the output is writable.
    let found = unsafe {
        LookupPrivilegeValueW(
            std::ptr::null(),
            windows_sys::core::w!("SeDebugPrivilege"),
            &mut privilege,
        )
    };
    if found == 0 {
        return Err(io::Error::last_os_error());
    }
    let off = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: privilege,
            Attributes: 0,
        }],
    };
    // SAFETY: The token is live and the input describes exactly one privilege.
    let (changed, code) = unsafe {
        let changed =
            AdjustTokenPrivileges(token.as_raw_handle(), 0, &off, 0, null_mut(), null_mut());
        (changed, GetLastError())
    };
    // A token without the privilege has nothing to give up.
    if changed == 0 || ![ERROR_SUCCESS, ERROR_NOT_ALL_ASSIGNED].contains(&code) {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    Ok(())
}
