use std::{io, mem::size_of, ptr::null_mut};

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::{
    Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
    GetSecurityDescriptorDacl, ACL, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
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

    #[cfg(feature = "spawn-test-fixtures")]
    pub(crate) fn raw(&self) -> PSECURITY_DESCRIPTOR {
        self.0
    }

    /// The access list inside this descriptor, valid as long as the descriptor. A
    /// missing list would allow everything to everybody, so it is an error.
    pub(crate) fn access_list(&self) -> io::Result<*mut ACL> {
        let (mut present, mut defaulted) = (0, 0);
        let mut list = null_mut();
        // SAFETY: The descriptor is live and the outputs are writable.
        unsafe {
            bool_result(GetSecurityDescriptorDacl(
                self.0,
                &mut present,
                &mut list,
                &mut defaulted,
            ))?;
        }
        if present == 0 || list.is_null() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(list)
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
