//! Measure install writability without opening any target for mutation.

use crate::{identity::HeldExecutable, pe_product::read_file_version};
use std::fs::File;
use std::io;
use std::mem::{offset_of, size_of, size_of_val};
use std::os::windows::fs::FileExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    NtCreateFile, FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
};
use windows_sys::Win32::Foundation::{
    LocalFree, RtlNtStatusToDosError, ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_FILES,
    UNICODE_STRING,
};
use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
use windows_sys::Win32::Security::{
    AccessCheck, DuplicateToken, GetLengthSid, GetSecurityDescriptorDacl,
    GetSecurityDescriptorSacl, IsValidSid, SecurityImpersonation, ACCESS_ALLOWED_CALLBACK_ACE,
    ACE_HEADER, ACL, ATTRIBUTE_SECURITY_INFORMATION, DACL_SECURITY_INFORMATION, GENERIC_MAPPING,
    GROUP_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PRIVILEGE_SET, PSECURITY_DESCRIPTOR,
    SCOPE_SECURITY_INFORMATION, SID, TOKEN_DUPLICATE, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    FileAttributeTagInfo, FileFullDirectoryInfo, GetFileInformationByHandleEx, DELETE,
    FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_ALL_ACCESS, FILE_APPEND_DATA,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
    FILE_DELETE_CHILD, FILE_FULL_DIR_INFO, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA,
    READ_CONTROL, SYNCHRONIZE, WRITE_DAC, WRITE_OWNER,
};
use windows_sys::Win32::System::SystemServices::{
    ACCESS_ALLOWED_ACE_TYPE, ACCESS_ALLOWED_CALLBACK_ACE_TYPE, ACCESS_DENIED_ACE_TYPE,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

const DIRECTORY_MASK: u32 =
    FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY | FILE_DELETE_CHILD | DELETE | WRITE_DAC | WRITE_OWNER;
const FILE_MASK: u32 = FILE_WRITE_DATA | DELETE | WRITE_DAC | WRITE_OWNER;
const NAMESPACE_DIRECTORY_MASK: u32 = DIRECTORY_MASK | FILE_WRITE_ATTRIBUTES | FILE_WRITE_EA;
const IMAGE_FILE_MASK: u32 = FILE_MASK | FILE_APPEND_DATA | FILE_WRITE_ATTRIBUTES | FILE_WRITE_EA;
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
// winnt.h: request the entire granted mask from AccessCheck.
const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
const ENTRY_LIMIT: usize = 4096;

#[cfg(any(test, feature = "spawn-test-fixtures"))]
mod acl_fixture;
pub(crate) mod desktop_subject;
#[cfg(feature = "spawn-test-fixtures")]
pub use acl_fixture::InstallFixtureAcl;
pub use desktop_subject::{
    administrators_sid, console_account_facts, ConsoleAccountFacts, DesktopAclToken,
    DesktopTokenFacts, SE_GROUP_ENABLED, SE_GROUP_ENABLED_BY_DEFAULT, SE_GROUP_LOGON_ID,
    SE_GROUP_USE_FOR_DENY_ONLY,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallWritability {
    Writable,
    NotWritable,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageWritability {
    pub executable: InstallWritability,
    pub load_directory: InstallWritability,
}

/// Access observations for one token, without any claim about the console logon.
#[derive(Debug)]
pub struct NamespaceAccessFacts {
    /// Whether the ACL checks found any of the requested namespace write rights.
    /// `None` means no grant was observed but a check was incomplete.
    pub dacl_grants_write: Option<bool>,
    /// Read on the evaluated token after a complete denial. `None` means the
    /// privilege reading was unavailable or not needed for the access check.
    pub evaluated_ownership_privilege: Option<bool>,
}

#[cfg(test)]
impl NamespaceAccessFacts {
    pub(crate) fn measured_writability(self) -> InstallWritability {
        namespace_privilege_floor(namespace_grant_reading(self.dacl_grants_write), || {
            self.evaluated_ownership_privilege
                .ok_or_else(|| io::ErrorKind::InvalidData.into())
        })
    }
}

pub(crate) fn inspect_image(image: &File, directory: Option<&File>) -> ImageWritability {
    let Ok(token) = impersonation_token() else {
        return ImageWritability {
            executable: InstallWritability::Unknown,
            load_directory: InstallWritability::Unknown,
        };
    };
    let executable = reading(access_check(&token, image, IMAGE_FILE_MASK));
    let load_directory = directory.map_or(InstallWritability::Unknown, |directory| {
        let mut probe = Probe { incomplete: false };
        if probe.directory_with_masks(&token, directory, NAMESPACE_DIRECTORY_MASK, IMAGE_FILE_MASK)
        {
            InstallWritability::Writable
        } else if probe.incomplete {
            InstallWritability::Unknown
        } else {
            InstallWritability::NotWritable
        }
    });
    ImageWritability {
        executable,
        load_directory,
    }
}

const CHANGE_SECURITY: u32 = WRITE_DAC | WRITE_OWNER;
const REDIRECT_CHILD: u32 = FILE_DELETE_CHILD | CHANGE_SECURITY;
const REPLACE_COMPONENT: u32 = DELETE | CHANGE_SECURITY;
const LOAD_DIRECTORY_ADDITIONS: u32 = FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY;

#[cfg(test)]
fn inspect_namespace_as_desktop(
    token: &OwnedHandle,
    ancestors: &[File],
    leaf: &File,
    executable: bool,
) -> InstallWritability {
    if desktop_subject::check_account(token).is_err() {
        return InstallWritability::Unknown;
    }
    namespace_access_facts(token, ancestors, leaf, executable).measured_writability()
}

fn namespace_access_facts(
    token: &OwnedHandle,
    ancestors: &[File],
    leaf: &File,
    executable: bool,
) -> NamespaceAccessFacts {
    namespace_access_facts_by_mask(token, ancestors, leaf, |index| {
        namespace_directory_mask(index, ancestors.len(), executable)
    })
}

/// The executable reading, with one more ancestor (a package's install
/// directory) also checked for added files and folders.
pub(crate) fn namespace_access_facts_with_load_directory(
    token: &OwnedHandle,
    ancestors: &[File],
    leaf: &File,
    extra_load_directory: usize,
) -> NamespaceAccessFacts {
    namespace_access_facts_by_mask(token, ancestors, leaf, |index| {
        let mask = namespace_directory_mask(index, ancestors.len(), true);
        if index == extra_load_directory {
            mask | LOAD_DIRECTORY_ADDITIONS
        } else {
            mask
        }
    })
}

fn namespace_access_facts_by_mask(
    token: &OwnedHandle,
    ancestors: &[File],
    leaf: &File,
    mask: impl Fn(usize) -> u32,
) -> NamespaceAccessFacts {
    let dacl_grants_write = inspect_namespace_by_mask(token, ancestors, leaf, mask);
    let evaluated_ownership_privilege = if dacl_grants_write == Some(false) {
        crate::desk_step!(
            "namespace.token_ownership_privilege",
            desktop_subject::has_ownership_privilege(token)
        )
        .ok()
    } else {
        None
    };
    NamespaceAccessFacts {
        dacl_grants_write,
        evaluated_ownership_privilege,
    }
}

#[cfg(test)]
fn namespace_privilege_floor(
    dacl: InstallWritability,
    has_privilege: impl FnOnce() -> io::Result<bool>,
) -> InstallWritability {
    if dacl == InstallWritability::NotWritable && !matches!(has_privilege(), Ok(false)) {
        // The subject may change the owner or DACL even after a normal open is denied.
        InstallWritability::Unknown
    } else {
        dacl
    }
}

#[cfg(test)]
fn inspect_namespace_with(
    token: &OwnedHandle,
    ancestors: &[File],
    leaf: &File,
    executable: bool,
) -> Option<bool> {
    inspect_namespace_by_mask(token, ancestors, leaf, |index| {
        namespace_directory_mask(index, ancestors.len(), executable)
    })
}

fn inspect_namespace_by_mask(
    token: &OwnedHandle,
    ancestors: &[File],
    leaf: &File,
    mask: impl Fn(usize) -> u32,
) -> Option<bool> {
    let mut probe = Probe { incomplete: false };
    for (index, directory) in ancestors.iter().enumerate() {
        let access = crate::desk_step!(
            "namespace.ancestor_access_check",
            namespace_access_check(token, directory, mask(index))
        );
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        if access.is_err() {
            crate::desk_note!(
                "namespace.ancestor_access_check",
                "unreadable ancestor index={index} ancestor_count={}",
                ancestors.len()
            );
        }
        if probe.saw_grant(access) {
            return Some(true);
        }
    }
    if probe.saw_grant(crate::desk_step!(
        "namespace.image_access_check",
        namespace_access_check(token, leaf, IMAGE_FILE_MASK)
    )) {
        return Some(true);
    }
    (!probe.incomplete).then_some(false)
}

#[cfg(test)]
fn namespace_grant_reading(grants_write: Option<bool>) -> InstallWritability {
    match grants_write {
        Some(true) => InstallWritability::Writable,
        Some(false) => InstallWritability::NotWritable,
        None => InstallWritability::Unknown,
    }
}

fn namespace_directory_mask(index: usize, count: usize, executable: bool) -> u32 {
    let mut mask = REDIRECT_CHILD;
    if index > 0 {
        mask |= REPLACE_COMPONENT;
    }
    // Planting a DLL or an EXE-local redirection directory matters only where
    // the loader looks beside the executable, not in an arbitrary ancestor.
    if executable && index + 1 == count {
        mask |= LOAD_DIRECTORY_ADDITIONS;
    }
    mask
}

fn reading(result: io::Result<bool>) -> InstallWritability {
    match result {
        Ok(true) => InstallWritability::Writable,
        Ok(false) => InstallWritability::NotWritable,
        Err(_) => InstallWritability::Unknown,
    }
}

/// Check the install beside the held executable, using the current process
/// token (including its elevated groups, if any), not the future child token.
pub fn inspect_install(executable: &HeldExecutable) -> InstallWritability {
    let Ok(token) = impersonation_token() else {
        return InstallWritability::Unknown;
    };
    let version = read_file_version(|mut offset, mut buf| {
        while !buf.is_empty() {
            let n = executable.image().seek_read(buf, offset)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            offset += n as u64;
            buf = &mut buf[n..];
        }
        Ok(())
    });
    let install = executable.install_directory();
    let mut probe = Probe { incomplete: false };
    if probe.directory(&token, install) {
        return InstallWritability::Writable;
    }
    let version = version.map(|[a, b, c, d]| format!("{a}.{b}.{c}.{d}"));
    if let Some(version_dir) = version.and_then(|name| {
        let dir = open_entry(
            install,
            &name.encode_utf16().collect::<Vec<_>>(),
            FILE_READ_ATTRIBUTES,
        )
        .ok()?;
        ordinary_directory(&dir).ok()?.then_some(dir)
    }) {
        if probe.directory(&token, &version_dir) {
            return InstallWritability::Writable;
        }
    } else {
        probe.incomplete = true;
    }
    if probe.incomplete {
        InstallWritability::Unknown
    } else {
        InstallWritability::NotWritable
    }
}

struct Probe {
    incomplete: bool,
}

impl Probe {
    fn saw_grant(&mut self, check: io::Result<bool>) -> bool {
        match check {
            Ok(granted) => granted,
            Err(_) => {
                self.incomplete = true;
                false
            }
        }
    }

    fn directory(&mut self, token: &OwnedHandle, directory: &File) -> bool {
        self.directory_with_masks(token, directory, DIRECTORY_MASK, FILE_MASK)
    }

    fn directory_with_masks(
        &mut self,
        token: &OwnedHandle,
        directory: &File,
        directory_mask: u32,
        file_mask: u32,
    ) -> bool {
        // READ_CONTROL and list access are independent. A failure to list a
        // directory must not hide a granted right on the directory itself.
        if self.saw_grant(
            reopen(directory, READ_CONTROL)
                .and_then(|file| access_check(token, &file, directory_mask)),
        ) {
            return true;
        }
        let scanned = reopen(directory, FILE_LIST_DIRECTORY).and_then(|listed| {
            scan_entries(&listed, |name| {
                self.saw_grant(
                    open_entry(directory, name, READ_CONTROL)
                        .and_then(|file| access_check(token, &file, file_mask)),
                )
            })
        });
        match scanned {
            Ok(ScanEnd::Grant) => true,
            Ok(ScanEnd::Complete) => false,
            Ok(ScanEnd::Truncated) | Err(_) => {
                self.incomplete = true;
                false
            }
        }
    }
}

fn impersonation_token() -> io::Result<OwnedHandle> {
    duplicate_impersonation_token(&primary_token()?)
}

fn primary_token() -> io::Result<OwnedHandle> {
    let mut primary = null_mut();
    // The current-process pseudo-handle is valid and the output is writable.
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY | TOKEN_DUPLICATE,
            &mut primary,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // OpenProcessToken transferred a real handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(primary) })
}

fn duplicate_impersonation_token(primary: &OwnedHandle) -> io::Result<OwnedHandle> {
    let mut duplicate = null_mut();
    // AccessCheck requires an impersonation token but the thread need not impersonate it.
    if unsafe {
        DuplicateToken(
            primary.as_raw_handle(),
            SecurityImpersonation,
            &mut duplicate,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(duplicate) })
}

struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        // GetSecurityInfo allocates the returned descriptor with LocalAlloc.
        unsafe { LocalFree(self.0) };
    }
}

fn access_check(token: &OwnedHandle, file: &File, mask: u32) -> io::Result<bool> {
    let descriptor = security_descriptor(file)?;
    let (granted, access_status) = maximum_allowed(token, &descriptor)?;
    Ok(access_status && granted & mask != 0)
}

fn namespace_access_check(token: &OwnedHandle, file: &File, mask: u32) -> io::Result<bool> {
    let mut descriptor = crate::desk_step!(
        "namespace.GetSecurityInfo",
        namespace_security_descriptor(file)
    )?;
    crate::desk_step!(
        "namespace.require_no_resource_policy",
        require_no_resource_policy(&descriptor)
    )?;
    namespace_descriptor_access_check(token, &mut descriptor, mask)
}

fn namespace_descriptor_access_check(
    token: &OwnedHandle,
    descriptor: &mut SecurityDescriptor,
    mask: u32,
) -> io::Result<bool> {
    let mut present = 0;
    let mut dacl = null_mut();
    let mut defaulted = 0;
    // The descriptor and its DACL remain live for the ACE type readings.
    if unsafe { GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut dacl, &mut defaulted) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    if present != 0 && !dacl.is_null() {
        // The native descriptor owns a writable ACL allocation sized by its header.
        let (size, count) = unsafe { ((*dacl).AclSize, (*dacl).AceCount) };
        let bytes = unsafe { std::slice::from_raw_parts_mut(dacl.cast(), usize::from(size)) };
        unconditional_namespace_allows(bytes, count)?;
    }
    let (granted, access_status) =
        crate::desk_step!("namespace.AccessCheck", maximum_allowed(token, descriptor))?;
    Ok(access_status && granted & mask != 0)
}

fn unconditional_namespace_allows(acl: &mut [u8], count: u16) -> io::Result<()> {
    const SIZE: usize = offset_of!(ACE_HEADER, AceSize);
    const TYPE: usize = offset_of!(ACE_HEADER, AceType);
    let entries = acl
        .get_mut(size_of::<ACL>()..)
        .ok_or(io::ErrorKind::InvalidData)?;
    let (mut read, mut write) = (0, 0);
    for _index in 0..count {
        let header = entries
            .get(read..read + size_of::<ACE_HEADER>())
            .ok_or(io::ErrorKind::InvalidData)?;
        let size = usize::from(u16::from_ne_bytes([header[SIZE], header[SIZE + 1]]));
        let kind = u32::from(header[TYPE]);
        if size < size_of::<ACE_HEADER>() || !size.is_multiple_of(size_of::<u32>()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let ace = entries
            .get(read..read + size)
            .ok_or(io::ErrorKind::InvalidData)?;
        let ordinary_size = match kind {
            ACCESS_ALLOWED_ACE_TYPE | ACCESS_DENIED_ACE_TYPE => size,
            ACCESS_ALLOWED_CALLBACK_ACE_TYPE => conditional_allow_size(ace)?,
            _ => {
                crate::desk_note!(
                    "namespace.dacl_ace",
                    "unsupported ACE at index={_index} ace_type={kind:#04x}"
                );
                return Err(io::ErrorKind::InvalidData.into());
            }
        };
        if write != read {
            entries.copy_within(read..read + ordinary_size, write);
        }
        if kind == ACCESS_ALLOWED_CALLBACK_ACE_TYPE {
            // Count the full grant regardless of its condition. Preserve order,
            // flags, mask and trustee, dropping only the condition bytes.
            entries[write + TYPE] = ACCESS_ALLOWED_ACE_TYPE as u8;
            entries[write + SIZE..write + SIZE + 2]
                .copy_from_slice(&(ordinary_size as u16).to_ne_bytes());
        }
        read += size;
        write += ordinary_size;
    }
    entries[write..read].fill(0);
    Ok(())
}

fn conditional_allow_size(ace: &[u8]) -> io::Result<usize> {
    const START: usize = offset_of!(ACCESS_ALLOWED_CALLBACK_ACE, SidStart);
    const AUTHORITY_START: usize = offset_of!(SID, SubAuthority);
    const COUNT: usize = offset_of!(SID, SubAuthorityCount);
    let sid = ace
        .get(START..)
        .filter(|sid| sid.len() >= AUTHORITY_START)
        .ok_or(io::ErrorKind::InvalidData)?;
    let needed = AUTHORITY_START + usize::from(sid[COUNT]) * size_of::<u32>();
    if needed > sid.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // Both SID header and subauthorities fit in AceSize. Only then can Windows
    // validate the SID and obtain its exact length, excluding any condition.
    let ptr = sid.as_ptr().cast_mut().cast();
    let length = unsafe { GetLengthSid(ptr) } as usize;
    if length != needed || unsafe { IsValidSid(ptr) } == 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(START + length)
}

fn namespace_security_descriptor(file: &File) -> io::Result<SecurityDescriptor> {
    read_security_descriptor(
        file,
        DACL_SUBJECT_INFORMATION | SCOPE_SECURITY_INFORMATION | ATTRIBUTE_SECURITY_INFORMATION,
    )
}

fn require_no_resource_policy(descriptor: &SecurityDescriptor) -> io::Result<()> {
    let mut present = 0;
    let mut policy = null_mut();
    let mut defaulted = 0;
    // Only policy scope and resource attributes were requested from the SACL.
    if unsafe { GetSecurityDescriptorSacl(descriptor.0, &mut present, &mut policy, &mut defaulted) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    // The ACL pointer, if present, is backed by the live descriptor.
    if present != 0 && !policy.is_null() && unsafe { (*policy).AceCount } != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

const DACL_SUBJECT_INFORMATION: u32 =
    OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;

fn security_descriptor(file: &File) -> io::Result<SecurityDescriptor> {
    read_security_descriptor(file, DACL_SUBJECT_INFORMATION)
}

fn read_security_descriptor(file: &File, information: u32) -> io::Result<SecurityDescriptor> {
    let mut descriptor = null_mut();
    // AccessCheck requires owner and group SIDs as well as the DACL. Request
    // one allocation containing all three; the individual output pointers are optional.
    let result = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            information,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        )
    };
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    Ok(SecurityDescriptor(descriptor))
}

fn maximum_allowed(
    token: &OwnedHandle,
    descriptor: &SecurityDescriptor,
) -> io::Result<(u32, bool)> {
    let mapping = GENERIC_MAPPING {
        GenericRead: FILE_GENERIC_READ,
        GenericWrite: FILE_GENERIC_WRITE,
        GenericExecute: FILE_GENERIC_EXECUTE,
        GenericAll: FILE_ALL_ACCESS,
    };
    let mut privileges = vec![PRIVILEGE_SET::default()];
    loop {
        let mut len = size_of_val(privileges.as_slice()) as u32;
        let mut granted = 0;
        let mut access_status = 0;
        // The descriptor and token remain live. The privilege output is
        // aligned and the length describes its full writable capacity.
        if unsafe {
            AccessCheck(
                descriptor.0,
                token.as_raw_handle(),
                MAXIMUM_ALLOWED,
                &mapping,
                privileges.as_mut_ptr(),
                &mut len,
                &mut granted,
                &mut access_status,
            )
        } != 0
        {
            return Ok((granted, access_status != 0));
        }
        let error = io::Error::last_os_error();
        let required = (len as usize).div_ceil(size_of::<PRIVILEGE_SET>());
        if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32)
            || required <= privileges.len()
        {
            return Err(error);
        }
        privileges.resize(required, PRIVILEGE_SET::default());
    }
}

#[cfg(test)]
pub(crate) mod namespace_diagnostics;

fn reopen(file: &File, access: u32) -> io::Result<File> {
    // An empty relative name reopens the held directory itself. Listing uses
    // a synchronous handle with its own enumeration cursor.
    open_relative(file, &[], access)
}

fn open_entry(directory: &File, name: &[u16], access: u32) -> io::Result<File> {
    // Only accept one literal component; relative opens do not traverse links
    // or interpret an alternate stream or a path separator as part of a name.
    if name.is_empty()
        || name
            .iter()
            .any(|unit| matches!(unit, 0 | 0x2f | 0x3a | 0x5c))
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    open_relative(directory, name, access)
}

fn open_relative(directory: &File, name: &[u16], access: u32) -> io::Result<File> {
    let mut name = name.to_vec();
    let bytes =
        u16::try_from(size_of_val(name.as_slice())).map_err(|_| io::ErrorKind::InvalidData)?;
    let name = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: name.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: directory.as_raw_handle(),
        ObjectName: &name,
        ..Default::default()
    };
    let mut handle = null_mut();
    let mut status = IO_STATUS_BLOCK::default();
    let (access, options) = if access == FILE_LIST_DIRECTORY {
        (
            access | SYNCHRONIZE,
            FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
        )
    } else {
        (access, FILE_OPEN_REPARSE_POINT)
    };
    // The name and status block live through the call. FILE_OPEN_REPARSE_POINT
    // is the native equivalent of FILE_FLAG_OPEN_REPARSE_POINT for this relative open.
    let result = unsafe {
        NtCreateFile(
            &mut handle,
            access,
            &attributes,
            &mut status,
            null(),
            0,
            SHARE_ALL,
            FILE_OPEN,
            options,
            null(),
            0,
        )
    };
    if result < 0 {
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(result) } as i32,
        ));
    }
    Ok(unsafe { File::from_raw_handle(handle) })
}

fn ordinary_directory(file: &File) -> io::Result<bool> {
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    // The information class and the writable output structure match.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileAttributeTagInfo,
            (&mut info as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
            size_of_val(&info) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(
        info.FileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
            == FILE_ATTRIBUTE_DIRECTORY,
    )
}

enum ScanEnd {
    Complete,
    Grant,
    Truncated,
}

fn scan_entries(directory: &File, mut visit: impl FnMut(&[u16]) -> bool) -> io::Result<ScanEnd> {
    // FILE_FULL_DIR_INFO entries are aligned to 8 bytes and linked by offsets.
    const NAME: usize = offset_of!(FILE_FULL_DIR_INFO, FileName);
    let mut buffer = vec![0u64; 4096];
    let mut checked = 0;
    loop {
        buffer.fill(0);
        let size = size_of_val(buffer.as_slice());
        // The handle is dedicated to this scan, so repeated calls continue
        // the same enumeration without sharing its cursor with other uses.
        if unsafe {
            GetFileInformationByHandleEx(
                directory.as_raw_handle(),
                FileFullDirectoryInfo,
                buffer.as_mut_ptr().cast(),
                size as u32,
            )
        } == 0
        {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                Ok(ScanEnd::Complete)
            } else {
                Err(error)
            };
        }
        // The initialized allocation can be viewed as bytes for checked parsing.
        let mut batch = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), size) };
        loop {
            let field = |offset| -> io::Result<usize> {
                let bytes = batch
                    .get(offset..offset + 4)
                    .ok_or(io::ErrorKind::InvalidData)?;
                Ok(u32::from_ne_bytes(bytes.try_into().unwrap()) as usize)
            };
            let next = field(offset_of!(FILE_FULL_DIR_INFO, NextEntryOffset))?;
            let length = field(offset_of!(FILE_FULL_DIR_INFO, FileNameLength))?;
            let name_end = NAME.checked_add(length).ok_or(io::ErrorKind::InvalidData)?;
            if length == 0
                || length % 2 != 0
                || (next != 0 && (next < name_end || next >= batch.len()))
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let bytes = batch
                .get(NAME..name_end)
                .ok_or(io::ErrorKind::InvalidData)?;
            let name: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_ne_bytes)
                .collect();
            if name != [b'.' as u16] && name != [b'.' as u16; 2] {
                // Observe one extra entry to distinguish exactly 4,096 from
                // truncation, but never open or check that extra entry.
                if checked == ENTRY_LIMIT {
                    return Ok(ScanEnd::Truncated);
                }
                checked += 1;
                if visit(&name) {
                    return Ok(ScanEnd::Grant);
                }
            }
            if next == 0 {
                break;
            }
            batch = &batch[next..];
        }
    }
}

#[cfg(test)]
mod tests;
