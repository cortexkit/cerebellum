//! Install a resource attribute on a test-owned file, never on the live read path.

use super::*;
use windows_sys::Win32::Foundation::{
    GetLastError, SetLastError, ERROR_ACCESS_DENIED, ERROR_PRIVILEGE_NOT_HELD, LUID,
};
use windows_sys::Win32::Security::Authorization::SetSecurityInfo;
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, ACL, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
};

const OWNER_ACCESS: u32 = WRITE_DAC | WRITE_OWNER | READ_CONTROL;
// winnt.h: this access bit is granted at open time with SeSecurityPrivilege.
const ACCESS_SYSTEM_SECURITY: u32 = 0x0100_0000;
const OWNER_VARIANT: &str = "WRITE_DAC|WRITE_OWNER|READ_CONTROL";
const SACL_VARIANT: &str = "WRITE_DAC|WRITE_OWNER|READ_CONTROL|ACCESS_SYSTEM_SECURITY";

pub(super) fn install(path: &Path, attribute: &SecurityDescriptor) -> Result<(), String> {
    let mut acl = null_mut();
    let (mut present, mut defaulted) = (0, 0);
    // The parsed resource-attribute descriptor retains its SACL throughout setup.
    if unsafe { GetSecurityDescriptorSacl(attribute.0, &mut present, &mut acl, &mut defaulted) }
        == 0
    {
        return Err(format!(
            "fixture GetSecurityDescriptorSacl: {:?}",
            io::Error::last_os_error()
        ));
    }
    let acl = unsafe { acl.as_ref() }
        .filter(|_| present != 0)
        .ok_or("fixture descriptor did not contain a SACL")?;
    let owner = set_attribute(path, acl, OWNER_ACCESS);
    let owner_status = status(&owner);
    println!("resource-attribute {OWNER_VARIANT}: {owner_status}");
    let Err((_, error)) = owner else {
        return Ok(());
    };
    if !matches!(
        error.raw_os_error().map(|code| code as u32),
        Some(ERROR_ACCESS_DENIED | ERROR_PRIVILEGE_NOT_HELD)
    ) {
        return Err(format!(
            "{OWNER_VARIANT}: {owner_status}; the privileged variant is only tried after a denial"
        ));
    }

    let privileged = (|| {
        let _privilege =
            SecurityPrivilege::enable().map_err(|error| ("enable SeSecurityPrivilege", error))?;
        set_attribute(path, acl, OWNER_ACCESS | ACCESS_SYSTEM_SECURITY)
    })();
    let privileged_status = status(&privileged);
    println!("resource-attribute {SACL_VARIANT}: {privileged_status}");
    privileged.map_err(|_| {
        format!("{OWNER_VARIANT}: {owner_status}; {SACL_VARIANT}: {privileged_status}")
    })
}

type Attempt = Result<(), (&'static str, io::Error)>;

fn status(attempt: &Attempt) -> String {
    match attempt {
        Ok(()) => "SetSecurityInfo succeeded: 0 (0x00000000)".into(),
        Err((step, error)) => match error.raw_os_error() {
            Some(code) => format!("{step} failed: {code} ({:#010x})", code as u32),
            None => format!("{step} failed: {error}"),
        },
    }
}

fn set_attribute(path: &Path, acl: &ACL, access: u32) -> Attempt {
    let handle = OpenOptions::new()
        .access_mode(access)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| ("open write handle", error))?;
    // Install just the resource-attribute information on the scratch file.
    let code = unsafe {
        SetSecurityInfo(
            handle.as_raw_handle(),
            SE_FILE_OBJECT,
            ATTRIBUTE_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null(),
            acl,
        )
    };
    if code != 0 {
        return Err(("SetSecurityInfo", io::Error::from_raw_os_error(code as i32)));
    }
    Ok(())
}

struct SecurityPrivilege {
    token: OwnedHandle,
    previous: TOKEN_PRIVILEGES,
}

impl SecurityPrivilege {
    fn enable() -> io::Result<Self> {
        let mut raw = null_mut();
        // Only the test process token can be adjusted by this helper.
        if unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
                &mut raw,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let token = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut luid = LUID::default();
        if unsafe {
            LookupPrivilegeValueW(
                null(),
                windows_sys::core::w!("SeSecurityPrivilege"),
                &mut luid,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let new = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        let mut previous = TOKEN_PRIVILEGES::default();
        let mut length = 0;
        // Capture the previous attributes; a nonzero return can still report
        // ERROR_NOT_ALL_ASSIGNED when the privilege is absent from the token.
        let (ok, code) = unsafe {
            SetLastError(0);
            let ok = AdjustTokenPrivileges(
                token.as_raw_handle(),
                0,
                &new,
                size_of::<TOKEN_PRIVILEGES>() as u32,
                &mut previous,
                &mut length,
            );
            (ok, GetLastError())
        };
        if ok == 0 || code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        Ok(Self { token, previous })
    }
}

impl Drop for SecurityPrivilege {
    fn drop(&mut self) {
        if self.previous.PrivilegeCount == 0 {
            return;
        }
        // Restore exactly the state Windows saved, even after a setup error.
        let (ok, code) = unsafe {
            SetLastError(0);
            let ok = AdjustTokenPrivileges(
                self.token.as_raw_handle(),
                0,
                &self.previous,
                0,
                null_mut(),
                null_mut(),
            );
            (ok, GetLastError())
        };
        assert!(
            ok != 0 && code == 0,
            "restore test SeSecurityPrivilege failed: {code} ({code:#010x})"
        );
    }
}
