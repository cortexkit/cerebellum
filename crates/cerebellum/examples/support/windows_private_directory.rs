//! The protected-folder check shared by the Windows desk examples: a scratch
//! folder must be owned by the console user, with a protected ACL that
//! allows only that user and SYSTEM.

use std::{ffi::OsStr, io, os::windows::ffi::OsStrExt, path::Path, ptr::null_mut};

type Handle = *mut std::ffi::c_void;

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LocalFree(handle: Handle) -> Handle;
}

#[repr(C)]
struct AclHeader {
    revision: u8,
    spare: u8,
    size: u16,
    count: u16,
    spare2: u16,
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn GetNamedSecurityInfoW(
        name: *const u16,
        object: u32,
        information: u32,
        owner: *mut Handle,
        group: *mut Handle,
        dacl: *mut *mut AclHeader,
        sacl: *mut Handle,
        sd: *mut Handle,
    ) -> u32;
    fn GetSecurityDescriptorControl(sd: Handle, control: *mut u16, revision: *mut u32) -> i32;
    fn ConvertSidToStringSidW(sid: Handle, text: *mut *mut u16) -> i32;
    fn GetAce(acl: *const AclHeader, index: u32, ace: *mut Handle) -> i32;
}

struct Local(Handle);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: returned by an API that transfers a LocalFree allocation.
        unsafe { LocalFree(self.0) };
    }
}

fn sid_string(sid: Handle) -> io::Result<String> {
    let mut text = null_mut();
    // SAFETY: the SID is borrowed from a live descriptor/ACE. The output is
    // an allocated, NUL-terminated UUID string owned until Local is dropped.
    unsafe {
        if ConvertSidToStringSidW(sid, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let _owned = Local(text.cast());
        let len = (0..).take_while(|&n| *text.add(n) != 0).count();
        Ok(String::from_utf16_lossy(std::slice::from_raw_parts(
            text, len,
        )))
    }
}

pub fn require_private_directory(path: &Path) -> io::Result<()> {
    let refuse = || {
        io::Error::other("scratch must have a protected ACL owned by the console user, with only the user and SYSTEM allowed")
    };
    let user = cerebellum_windows::current_process_token_user_sid()?;
    let (mut owner, mut acl, mut sd) = (null_mut(), null_mut::<AclHeader>(), null_mut());
    // SAFETY: the filesystem API returns a single owned descriptor and borrowed
    // pointers into it. GetAce walks only that descriptor's validated ACL.
    unsafe {
        let status = GetNamedSecurityInfoW(
            wide(path).as_ptr(),
            1,
            0x01 | 0x04,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut sd,
        );
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let _owned = Local(sd);
        let (mut control, mut revision) = (0, 0);
        if owner.is_null()
            || acl.is_null()
            || sid_string(owner)? != user
            || GetSecurityDescriptorControl(sd, &mut control, &mut revision) == 0
            || control & 0x1000 == 0
        {
            return Err(refuse());
        }
        for index in 0..u32::from((*acl).count) {
            let mut ace = null_mut();
            if GetAce(acl, index, &mut ace) == 0 {
                return Err(io::Error::last_os_error());
            }
            let bytes = ace.cast::<u8>();
            // ACCESS_ALLOWED_ACE: 4-byte header, 4-byte access mask, then SID.
            if *bytes != 0 {
                return Err(refuse());
            }
            let allowed = sid_string(bytes.add(8).cast())?;
            if allowed != user && allowed != "S-1-5-18" {
                return Err(refuse());
            }
        }
    }
    Ok(())
}
