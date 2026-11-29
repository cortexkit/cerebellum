//! Account, group and privilege readings for the desktop ACL subject.

use super::*;
use windows_sys::Win32::Foundation::{HANDLE, LUID};
use windows_sys::Win32::Security::{
    CreateWellKnownSid, EqualSid, GetTokenInformation, IsTokenRestricted, IsValidSid,
    LookupAccountNameW, LookupPrivilegeValueW, SidTypeUser, TokenGroups, TokenPrivileges,
    TokenUser, WinBuiltinAdministratorsSid, LUID_AND_ATTRIBUTES, SECURITY_MAX_SID_SIZE,
    SID_AND_ATTRIBUTES, TOKEN_GROUPS, TOKEN_INFORMATION_CLASS, TOKEN_PRIVILEGES, TOKEN_USER,
};
use windows_sys::Win32::System::RemoteDesktop::{
    WTSDomainName, WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSQuerySessionInformationW,
    WTSUserName, WTS_INFO_CLASS,
};
use windows_sys::Win32::System::SystemServices::SE_GROUP_USE_FOR_DENY_ONLY;

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn refused() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

pub(super) fn check_account(token: &OwnedHandle) -> io::Result<()> {
    let token = token.as_raw_handle();
    // The handle has TOKEN_QUERY and stays live for all the token readings.
    if unsafe { IsTokenRestricted(token) } != 0 {
        return Err(refused());
    }
    let session = unsafe { WTSGetActiveConsoleSessionId() };
    if session == u32::MAX {
        return Err(refused());
    }
    let name = account_name(session)?;
    let console_sid = lookup_user(&name)?;
    check_user(token, &console_sid)?;

    let mut admins = [0u32; (SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<u32>())];
    let mut length = size_of_val(&admins) as u32;
    // The buffer is aligned for a SID and the size is its writable capacity.
    if unsafe {
        CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            null_mut(),
            admins.as_mut_ptr().cast(),
            &mut length,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let data = token_data(token, TokenGroups)?;
    for group in data.entries::<SID_AND_ATTRIBUTES>(offset_of!(TOKEN_GROUPS, Groups))? {
        if group.Attributes & SE_GROUP_USE_FOR_DENY_ONLY as u32 != 0
            && (group.Sid.is_null()
                || unsafe {
                    IsValidSid(group.Sid) == 0
                        || EqualSid(group.Sid, admins.as_mut_ptr().cast()) == 0
                })
        {
            return Err(refused());
        }
    }
    if unsafe { WTSGetActiveConsoleSessionId() } != session
        || account_name(session)? != name
        || unsafe { WTSGetActiveConsoleSessionId() } != session
    {
        return Err(refused());
    }
    Ok(())
}

fn check_user(token: HANDLE, console_sid: &[u32]) -> io::Result<()> {
    let data = token_data(token, TokenUser)?;
    if data.bytes < size_of::<TOKEN_USER>() {
        return Err(invalid());
    }
    // A successful TokenUser read returns a SID pointer into the live data.
    let user = unsafe { (*data.words.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    if user.is_null()
        || unsafe {
            IsValidSid(user) == 0 || EqualSid(user, console_sid.as_ptr().cast_mut().cast()) == 0
        }
    {
        return Err(refused());
    }

    Ok(())
}

fn account_name(session: u32) -> io::Result<Vec<u16>> {
    let mut domain = session_part(session, WTSDomainName)?;
    let user = session_part(session, WTSUserName)?;
    domain.push(b'\\' as u16);
    domain.extend(user);
    domain.push(0);
    Ok(domain)
}

fn session_part(session: u32, kind: WTS_INFO_CLASS) -> io::Result<Vec<u16>> {
    struct WtsBuffer(*mut u16);
    impl Drop for WtsBuffer {
        fn drop(&mut self) {
            // The successful WTS query transferred this allocation.
            unsafe { WTSFreeMemory(self.0.cast()) };
        }
    }
    let mut buffer = null_mut();
    let mut bytes = 0;
    // A null server selects this machine; the two outputs are writable.
    if unsafe { WTSQuerySessionInformationW(null_mut(), session, kind, &mut buffer, &mut bytes) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    let buffer = WtsBuffer(buffer);
    if buffer.0.is_null() || !(4..=8192).contains(&bytes) || bytes % 2 != 0 {
        return Err(invalid());
    }
    // The two requested WTS classes return UTF-16 strings in a byte-sized allocation.
    let text = unsafe { std::slice::from_raw_parts(buffer.0, bytes as usize / 2) };
    let part = text.strip_suffix(&[0]).ok_or_else(invalid)?;
    if part.is_empty() || part.iter().any(|&ch| matches!(ch, 0 | 0x2f | 0x5c)) {
        return Err(invalid());
    }
    Ok(part.to_vec())
}

fn lookup_user(name: &[u16]) -> io::Result<Vec<u32>> {
    let (mut sid_bytes, mut domain_chars, mut kind) = (0, 0, 0);
    // The first lookup supplies no output buffers and asks for their lengths.
    let sized = unsafe {
        LookupAccountNameW(
            null(),
            name.as_ptr(),
            null_mut(),
            &mut sid_bytes,
            null_mut(),
            &mut domain_chars,
            &mut kind,
        )
    };
    let error = io::Error::last_os_error();
    if sized != 0 || error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
        return Err(error);
    }
    if !(1..=SECURITY_MAX_SID_SIZE).contains(&sid_bytes) || !(1..=4096).contains(&domain_chars) {
        return Err(invalid());
    }
    let mut sid = vec![0u32; (sid_bytes as usize).div_ceil(size_of::<u32>())];
    let mut domain = vec![0u16; domain_chars as usize];
    // SID storage is aligned, and both buffers have the requested capacities.
    if unsafe {
        LookupAccountNameW(
            null(),
            name.as_ptr(),
            sid.as_mut_ptr().cast(),
            &mut sid_bytes,
            domain.as_mut_ptr(),
            &mut domain_chars,
            &mut kind,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if kind != SidTypeUser || unsafe { IsValidSid(sid.as_mut_ptr().cast()) } == 0 {
        return Err(invalid());
    }
    Ok(sid)
}

struct TokenData {
    words: Vec<usize>,
    bytes: usize,
}

impl TokenData {
    fn entries<T>(&self, offset: usize) -> io::Result<&[T]> {
        if self.bytes < offset || self.bytes < size_of::<u32>() {
            return Err(invalid());
        }
        // Both TokenGroups and TokenPrivileges begin with a u32 entry count.
        let count = unsafe { *self.words.as_ptr().cast::<u32>() } as usize;
        if count > (self.bytes - offset) / size_of::<T>() {
            return Err(invalid());
        }
        // offset is the native struct's typed array offset. The validated count
        // fits inside the aligned, live allocation.
        Ok(unsafe {
            std::slice::from_raw_parts(self.words.as_ptr().cast::<u8>().add(offset).cast(), count)
        })
    }
}

fn token_data(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> io::Result<TokenData> {
    let mut bytes = 0;
    // A null buffer asks the system for the size of its variable-length result.
    let sized = unsafe { GetTokenInformation(token, class, null_mut(), 0, &mut bytes) };
    let error = io::Error::last_os_error();
    if sized != 0 || error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
        return Err(error);
    }
    if !(4..=1024 * 1024).contains(&bytes) {
        return Err(invalid());
    }
    let mut words = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
    let mut written = 0;
    // Pointer-aligned storage has space for the complete native result.
    if unsafe { GetTokenInformation(token, class, words.as_mut_ptr().cast(), bytes, &mut written) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    if written > bytes {
        return Err(invalid());
    }
    Ok(TokenData {
        words,
        bytes: written as usize,
    })
}

pub(super) fn has_ownership_privilege(token: &OwnedHandle) -> io::Result<bool> {
    let data = token_data(token.as_raw_handle(), TokenPrivileges)?;
    let entries = data.entries::<LUID_AND_ATTRIBUTES>(offset_of!(TOKEN_PRIVILEGES, Privileges))?;
    ownership_privilege_in(entries)
}

fn ownership_privilege_in(entries: &[LUID_AND_ATTRIBUTES]) -> io::Result<bool> {
    for name in ["SeRestorePrivilege", "SeTakeOwnershipPrivilege"] {
        let id = privilege_id(name)?;
        if entries
            .iter()
            .any(|entry| entry.Luid.LowPart == id.LowPart && entry.Luid.HighPart == id.HighPart)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn privilege_id(name: &str) -> io::Result<LUID> {
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut id = LUID::default();
    // A null system name selects the local LSA; the output LUID is writable.
    if unsafe { LookupPrivilegeValueW(null(), name.as_ptr(), &mut id) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(id)
}

#[cfg(test)]
pub(super) mod tests;
