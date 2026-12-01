use std::{io, mem::size_of, ptr::null_mut};

use windows_sys::Win32::Foundation::{LocalFree, HANDLE};
use windows_sys::Win32::Security::{
    Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SetSecurityInfo, SDDL_REVISION_1,
        SE_KERNEL_OBJECT,
    },
    GetSecurityDescriptorDacl, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
};

use super::bool_result;

/// A protected DACL granting SYSTEM full access and limiting the user and owner.
pub fn protected_user_dacl(user: &str, rights: u32) -> String {
    // OWNER RIGHTS replaces the owner's implicit WRITE_DAC and READ_CONTROL.
    format!("D:P(A;;GA;;;SY)(A;;{rights:#010x};;;{user})(A;;{rights:#010x};;;S-1-3-4)")
}

pub(crate) struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    pub(crate) fn new(sddl: &str) -> io::Result<Self> {
        if sddl.contains('\0') {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let wide: Vec<_> = sddl.encode_utf16().chain([0]).collect();
        let mut descriptor = null_mut();
        // SAFETY: The string is terminated UTF-16 and the output is writable.
        unsafe {
            bool_result(ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            ))?;
        }
        Ok(Self(descriptor))
    }

    /// Apply this descriptor's non-null DACL to a live kernel object.
    pub(crate) unsafe fn set_protected_dacl(&self, object: HANDLE) -> io::Result<()> {
        let (mut present, mut acl, mut defaulted) = (0, null_mut(), 0);
        // SAFETY: The owned descriptor is live and each output is writable.
        unsafe {
            bool_result(GetSecurityDescriptorDacl(
                self.0,
                &mut present,
                &mut acl,
                &mut defaulted,
            ))?;
        }
        if present == 0 || acl.is_null() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // SAFETY: The caller supplies a live kernel handle. The ACL points
        // into the still-owned descriptor. Unchanged fields are null.
        let status = unsafe {
            SetSecurityInfo(
                object,
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                acl,
                null_mut(),
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        Ok(())
    }

    pub(super) fn non_inheritable_attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: The pointer is the live LocalAlloc result we own.
        unsafe { LocalFree(self.0) };
    }
}
