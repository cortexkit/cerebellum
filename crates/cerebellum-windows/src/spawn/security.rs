use std::{io, mem::size_of, ptr::null_mut};

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::{
    Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
    GetSecurityDescriptorDacl, ACL, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
};

use super::bool_result;

pub(super) struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    pub(super) fn new(sddl: &str) -> io::Result<Self> {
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

    pub(super) fn non_inheritable_attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }

    pub(super) fn dacl(&self) -> io::Result<*mut ACL> {
        let mut present = 0;
        let mut defaulted = 0;
        let mut acl = null_mut();
        // SAFETY: The descriptor is live and the output pointers are writable.
        unsafe {
            bool_result(GetSecurityDescriptorDacl(
                self.0,
                &mut present,
                &mut acl,
                &mut defaulted,
            ))?;
        }
        if present == 0 || acl.is_null() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(acl)
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: The pointer is the live LocalAlloc result we own.
        unsafe { LocalFree(self.0) };
    }
}
