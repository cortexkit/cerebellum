//! ACL controls for test-owned install copies. Never used by the access probe.

use super::*;
#[cfg(feature = "spawn-test-fixtures")]
use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt, path::Path};
use windows_sys::Wdk::Storage::FileSystem::NtSetSecurityObject;
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::PROTECTED_DACL_SECURITY_INFORMATION;
#[cfg(feature = "spawn-test-fixtures")]
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
};

pub(super) const READ_EXECUTE: u32 = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;

pub(super) fn set_acl(handle: &File, user: &str, rights: u32) -> io::Result<()> {
    // Owner Rights suppresses the owner's implicit WRITE_DAC. Both application
    // package groups have the same read/execute permissions on every fixture.
    let sddl = format!(
        "D:P(A;;0x{rights:x};;;{user})(A;;0x{READ_EXECUTE:x};;;AC)(A;;0x{READ_EXECUTE:x};;;S-1-15-2-2)(A;;0x{rights:x};;;OW)"
    );
    set_sddl(handle, &sddl)
}

pub(super) fn set_sddl(handle: &File, sddl: &str) -> io::Result<()> {
    let descriptor = fixture_descriptor(sddl)?;
    // The descriptor and pre-opened WRITE_DAC handle stay live during the call.
    let status = unsafe {
        NtSetSecurityObject(
            handle.as_raw_handle(),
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

pub(super) fn fixture_descriptor(sddl: &str) -> io::Result<SecurityDescriptor> {
    let sddl: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
    let mut descriptor = null_mut();
    // The text is NUL-terminated. The returned descriptor uses LocalFree.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(SecurityDescriptor(descriptor))
}

/// A WRITE_DAC handle taken before protecting the fixture. The writability
/// probe never uses this handle. Drop gives the fixture owner cleanup access.
#[cfg(feature = "spawn-test-fixtures")]
pub struct InstallFixtureAcl {
    handle: File,
    user: String,
}

#[cfg(feature = "spawn-test-fixtures")]
impl InstallFixtureAcl {
    pub fn open(path: &Path) -> io::Result<Self> {
        let handle = OpenOptions::new()
            .access_mode(WRITE_DAC)
            .share_mode(SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        Ok(Self {
            handle,
            user: crate::current_process_token_user_sid()?,
        })
    }

    pub fn read_execute(&self) -> io::Result<()> {
        set_acl(&self.handle, &self.user, READ_EXECUTE)
    }

    pub fn add_write_data(&self) -> io::Result<()> {
        set_acl(&self.handle, &self.user, READ_EXECUTE | FILE_WRITE_DATA)
    }

    pub fn remove_read_control(&self) -> io::Result<()> {
        set_acl(&self.handle, &self.user, READ_EXECUTE & !READ_CONTROL)
    }
}

#[cfg(feature = "spawn-test-fixtures")]
impl Drop for InstallFixtureAcl {
    fn drop(&mut self) {
        let result = set_acl(&self.handle, &self.user, FILE_ALL_ACCESS);
        if !std::thread::panicking() {
            result.expect("restore access to the test-owned install entry");
        }
    }
}
