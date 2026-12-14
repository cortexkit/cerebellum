//! Native Windows fixture for restoring a directory with a foreign owner.

use super::*;
use std::os::windows::{fs::OpenOptionsExt, io::OwnedHandle};
use windows_sys::Wdk::Storage::FileSystem::NtSetSecurityObject;
use windows_sys::Win32::Foundation::{GetLastError, SetLastError, LUID};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, ImpersonateSelf, LookupPrivilegeValueW, RevertToSelf,
    SecurityImpersonation, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
    TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

pub fn set_fixture_dacl_user_only(path: &Path) -> io::Result<()> {
    let file = std::fs::OpenOptions::new()
        .access_mode(WRITE_DAC | READ_CONTROL | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if attributes(&file)? & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let user = current_process_token_user_sid()?;
    let descriptor = Descriptor::new(&format!("D:P(A;;FA;;;{user})"))?;
    // Change only the held fixture object, not its descendants.
    let status = unsafe {
        NtSetSecurityObject(
            file.as_raw_handle(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor.0,
        )
    };
    if status < 0 {
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ));
    }
    Ok(())
}

pub fn read_fixture_file_security(path: &Path) -> io::Result<String> {
    let file = std::fs::OpenOptions::new()
        .access_mode(READ_CONTROL)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    owner_and_dacl(&file)
}

pub fn set_fixture_owner_to_system(path: &Path) -> io::Result<()> {
    struct Impersonation;
    impl Drop for Impersonation {
        fn drop(&mut self) {
            // Leave all other threads' tokens untouched and restore this one.
            assert_ne!(unsafe { RevertToSelf() }, 0);
        }
    }

    let file = std::fs::OpenOptions::new()
        .access_mode(WRITE_OWNER | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    ordinary_directory(&file).map_err(|error| io::Error::other(format!("{error:?}")))?;
    // Assigning an owner that is not in this token requires SeRestorePrivilege.
    // Enable it on a thread token so other native tests retain their usual rights.
    if unsafe { ImpersonateSelf(SecurityImpersonation) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _impersonation = Impersonation;
    let mut handle = null_mut();
    if unsafe {
        OpenThreadToken(
            GetCurrentThread(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            1,
            &mut handle,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut luid = LUID::default();
    if unsafe {
        LookupPrivilegeValueW(
            null(),
            windows_sys::core::w!("SeRestorePrivilege"),
            &mut luid,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };
    let (ok, code) = unsafe {
        SetLastError(0);
        let ok = AdjustTokenPrivileges(
            token.as_raw_handle(),
            0,
            &privileges,
            0,
            null_mut(),
            null_mut(),
        );
        (ok, GetLastError())
    };
    if ok == 0 || code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    Descriptor::new("O:SY")?.apply_owner(&file)
}
