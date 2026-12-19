//! Account, group and privilege readings for the desktop ACL subject.

use super::*;
use crate::token_facts::token_elevation_type;
use crate::TokenElevationType;
use std::ffi::c_void;
use windows_sys::Win32::Foundation::{ERROR_BAD_LENGTH, HANDLE, LUID};
#[cfg(test)]
use windows_sys::Win32::Security::EqualSid;
use windows_sys::Win32::Security::{
    CreateWellKnownSid, GetLengthSid, GetTokenInformation, IsTokenRestricted, IsValidSid,
    LookupAccountNameW, LookupPrivilegeValueW, SidTypeUser, TokenElevation, TokenGroups,
    TokenPrivileges, TokenSessionId, TokenStatistics, TokenUser, WinBuiltinAdministratorsSid,
    LUID_AND_ATTRIBUTES, PSID, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, TOKEN_ELEVATION,
    TOKEN_GROUPS, TOKEN_INFORMATION_CLASS, TOKEN_PRIVILEGES, TOKEN_STATISTICS, TOKEN_USER,
};
use windows_sys::Win32::System::RemoteDesktop::{
    WTSDomainName, WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSQuerySessionInformationW,
    WTSUserName, WTS_INFO_CLASS,
};
use windows_sys::Win32::System::SystemServices;

pub const SE_GROUP_ENABLED: u32 = SystemServices::SE_GROUP_ENABLED as u32;
pub const SE_GROUP_ENABLED_BY_DEFAULT: u32 = SystemServices::SE_GROUP_ENABLED_BY_DEFAULT as u32;
pub const SE_GROUP_LOGON_ID: u32 = SystemServices::SE_GROUP_LOGON_ID as u32;
pub const SE_GROUP_USE_FOR_DENY_ONLY: u32 = SystemServices::SE_GROUP_USE_FOR_DENY_ONLY as u32;

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn refused() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

#[cfg(test)]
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
        if group.Attributes & SE_GROUP_USE_FOR_DENY_ONLY != 0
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

#[cfg(test)]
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsoleAccountFacts {
    pub session: u32,
    pub user_sid: Vec<u8>,
    pub account_name: Vec<u16>,
}

pub fn console_account_facts() -> io::Result<ConsoleAccountFacts> {
    let session = unsafe { WTSGetActiveConsoleSessionId() };
    if session == u32::MAX {
        crate::desk_note!("WTSGetActiveConsoleSessionId", "no active console session");
        return Err(refused());
    }
    let name = crate::desk_step!("console.WTSQuerySessionInformationW", account_name(session))?;
    let mut sid = crate::desk_step!("console.LookupAccountNameW", lookup_user(&name))?;
    let user_sid = crate::desk_step!("console.account_sid", sid_bytes(sid.as_mut_ptr().cast()))?;
    if unsafe { WTSGetActiveConsoleSessionId() } != session
        || crate::desk_step!(
            "console.recheck.WTSQuerySessionInformationW",
            account_name(session)
        )? != name
        || unsafe { WTSGetActiveConsoleSessionId() } != session
    {
        crate::desk_note!(
            "console.account_facts",
            "console session or account changed during read"
        );
        return Err(refused());
    }
    Ok(ConsoleAccountFacts {
        session,
        user_sid,
        account_name: name,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopTokenFacts {
    pub session: u32,
    pub authentication_id: (u32, i32),
    pub user_sid: Vec<u8>,
    pub groups: Vec<(Vec<u8>, u32)>,
    pub elevated: bool,
    pub elevation_type: Option<TokenElevationType>,
    pub restricted: bool,
    pub ownership_privilege: Option<bool>,
    pub token_id: (u32, i32),
    pub modified_id: (u32, i32),
}

pub fn administrators_sid() -> io::Result<Vec<u8>> {
    let mut sid = [0u32; (SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<u32>())];
    let mut length = size_of_val(&sid) as u32;
    // The output storage is aligned and large enough for the well-known SID.
    if unsafe {
        CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            null_mut(),
            sid.as_mut_ptr().cast(),
            &mut length,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    sid_bytes(sid.as_mut_ptr().cast())
}

pub struct DesktopAclToken(OwnedHandle);

impl DesktopAclToken {
    pub fn current() -> io::Result<Self> {
        impersonation_token().map(Self)
    }

    pub fn facts(&self) -> io::Result<DesktopTokenFacts> {
        read_token(self.0.as_raw_handle())
    }

    pub(crate) fn namespace_access_facts(
        &self,
        ancestors: &[File],
        leaf: &File,
        executable: bool,
    ) -> NamespaceAccessFacts {
        namespace_access_facts(&self.0, ancestors, leaf, executable)
    }

    pub(crate) fn namespace_access_facts_with_load_directory(
        &self,
        ancestors: &[File],
        leaf: &File,
        extra_load_directory: usize,
    ) -> NamespaceAccessFacts {
        super::namespace_access_facts_with_load_directory(
            &self.0,
            ancestors,
            leaf,
            extra_load_directory,
        )
    }
}

impl crate::RetainedProcessHandle {
    pub fn primary_desktop_token_facts(&self) -> io::Result<DesktopTokenFacts> {
        let mut token = null_mut();
        // This queries the primary token of the retained process, not the
        // current thread or a token obtained from a numeric session ID.
        if unsafe { OpenProcessToken(self.raw_handle(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        read_token(token.as_raw_handle())
    }
}

fn build_id(id: LUID) -> (u32, i32) {
    (id.LowPart, id.HighPart)
}

fn read_token(token: HANDLE) -> io::Result<DesktopTokenFacts> {
    let stats = crate::desk_step!(
        "GetTokenInformation(TokenStatistics)",
        token_value::<TOKEN_STATISTICS>(token, TokenStatistics)
    )?;
    let user = crate::desk_step!(
        "GetTokenInformation(TokenUser)",
        token_data(token, TokenUser)
    )?;
    let user_sid = sid_bytes(user.value::<TOKEN_USER>()?.User.Sid)?;
    let data = crate::desk_step!(
        "GetTokenInformation(TokenGroups)",
        token_data(token, TokenGroups)
    )?;
    let groups = data
        .entries::<SID_AND_ATTRIBUTES>(offset_of!(TOKEN_GROUPS, Groups))?
        .iter()
        .map(|group| Ok((sid_bytes(group.Sid)?, group.Attributes)))
        .collect::<io::Result<Vec<_>>>()?;
    let session = crate::desk_step!(
        "GetTokenInformation(TokenSessionId)",
        token_value::<u32>(token, TokenSessionId)
    )?;
    let elevated = crate::desk_step!(
        "GetTokenInformation(TokenElevation)",
        token_value::<TOKEN_ELEVATION>(token, TokenElevation)
    )?
    .TokenIsElevated
        != 0;
    let elevation_type = crate::desk_step!(
        "GetTokenInformation(TokenElevationType)",
        token_elevation_type(token)
    )
    .ok();
    crate::desk_note!("token.elevation_type", "{elevation_type:?}");
    let restricted = unsafe { IsTokenRestricted(token) } != 0;
    let ownership_privilege =
        crate::desk_step!("token.ownership_privilege", ownership_privilege(token)).ok();
    let after = crate::desk_step!(
        "recheck.GetTokenInformation(TokenStatistics)",
        token_value::<TOKEN_STATISTICS>(token, TokenStatistics)
    )?;
    if build_id(stats.ModifiedId) != build_id(after.ModifiedId) {
        crate::desk_note!("token.facts", "token modified during read");
        return Err(refused());
    }
    Ok(DesktopTokenFacts {
        session,
        authentication_id: build_id(stats.AuthenticationId),
        user_sid,
        groups,
        elevated,
        elevation_type,
        restricted,
        ownership_privilege,
        token_id: build_id(stats.TokenId),
        modified_id: build_id(stats.ModifiedId),
    })
}

fn token_value<T: Default>(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> io::Result<T> {
    let mut value = T::default();
    let len = size_of::<T>() as u32;
    let mut written = 0;
    // The fixed-size classes have documented layouts. Query their exact
    // buffers directly rather than depending on their null-buffer behavior.
    if unsafe {
        GetTokenInformation(
            token,
            class,
            (&mut value as *mut T).cast(),
            len,
            &mut written,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if written != len {
        return Err(invalid());
    }
    Ok(value)
}

fn sid_bytes(sid: PSID) -> io::Result<Vec<u8>> {
    // Each caller keeps the SID storage live while Windows checks its length.
    if sid.is_null() || unsafe { IsValidSid(sid) } == 0 {
        return Err(invalid());
    }
    let len = unsafe { GetLengthSid(sid) };
    if !(1..=SECURITY_MAX_SID_SIZE).contains(&len) {
        return Err(invalid());
    }
    Ok(unsafe { std::slice::from_raw_parts(sid.cast(), len as usize) }.to_vec())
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
    fn value<T: Copy>(&self) -> io::Result<T> {
        if self.bytes < size_of::<T>() {
            return Err(invalid());
        }
        // The validated prefix holds the aligned fixed fields; TokenUser also
        // includes the SID bytes after its fixed header.
        Ok(unsafe { *self.words.as_ptr().cast::<T>() })
    }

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
    sized_token_data(|buffer, bytes, written| {
        // The first call passes null with length zero; the second supplies the
        // aligned, bounded buffer allocated for the reported length.
        if unsafe { GetTokenInformation(token, class, buffer, bytes, written) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    })
}

fn sized_token_data(
    mut query: impl FnMut(*mut c_void, u32, &mut u32) -> io::Result<()>,
) -> io::Result<TokenData> {
    let mut bytes = 0;
    let error = query(null_mut(), 0, &mut bytes).err().ok_or_else(invalid)?;
    // A length error from the sizing call is useful only if Windows supplies
    // a bounded size. It is not a successful token reading.
    if !matches!(
        error.raw_os_error().map(|code| code as u32),
        Some(ERROR_INSUFFICIENT_BUFFER | ERROR_BAD_LENGTH)
    ) || !(4..=1024 * 1024).contains(&bytes)
    {
        return Err(error);
    }
    let mut words = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
    let mut written = 0;
    query(words.as_mut_ptr().cast(), bytes, &mut written)?;
    if written > bytes {
        return Err(invalid());
    }
    Ok(TokenData {
        words,
        bytes: written as usize,
    })
}

pub(super) fn has_ownership_privilege(token: &OwnedHandle) -> io::Result<bool> {
    ownership_privilege(token.as_raw_handle())
}

fn ownership_privilege(token: HANDLE) -> io::Result<bool> {
    let data = token_data(token, TokenPrivileges)?;
    let entries = data.entries::<LUID_AND_ATTRIBUTES>(offset_of!(TOKEN_PRIVILEGES, Privileges))?;
    ownership_privilege_in(entries)
}

fn ownership_privilege_in(entries: &[LUID_AND_ATTRIBUTES]) -> io::Result<bool> {
    for name in ["SeRestorePrivilege", "SeTakeOwnershipPrivilege"] {
        if privilege_attributes_in(entries, name)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn privilege_attributes<const N: usize>(
    token: HANDLE,
    names: [&str; N],
) -> io::Result<[Option<u32>; N]> {
    let data = token_data(token, TokenPrivileges)?;
    let entries = data.entries::<LUID_AND_ATTRIBUTES>(offset_of!(TOKEN_PRIVILEGES, Privileges))?;
    let mut attributes = [None; N];
    for (name, value) in names.into_iter().zip(&mut attributes) {
        *value = privilege_attributes_in(entries, name)?;
    }
    Ok(attributes)
}

fn privilege_attributes_in(entries: &[LUID_AND_ATTRIBUTES], name: &str) -> io::Result<Option<u32>> {
    let id = privilege_id(name)?;
    Ok(entries
        .iter()
        .find(|entry| entry.Luid.LowPart == id.LowPart && entry.Luid.HighPart == id.HighPart)
        .map(|entry| entry.Attributes))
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
