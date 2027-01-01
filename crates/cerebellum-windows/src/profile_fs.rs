//! Handle-relative primitives for a browser profile on a local Windows volume.

use crate::identity::checked_path_forms;
use crate::{current_process_token_user_sid, file_identity, token_facts::sid_text, FileIdentity};
use std::cmp::Ordering;
use std::ffi::{c_void, OsStr};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::{
    ffi::OsStrExt,
    fs::MetadataExt,
    io::{AsRawHandle, FromRawHandle},
};
use std::path::{Component, Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Wdk::{
    Foundation::OBJECT_ATTRIBUTES,
    Storage::FileSystem::{
        NtCreateFile, NtQueryVolumeInformationFile, FILE_CREATE, FILE_DIRECTORY_FILE,
        FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
    },
};
use windows_sys::Win32::{
    Foundation::{
        LocalFree, RtlNtStatusToDosError, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND,
        ERROR_NO_MORE_FILES, ERROR_SHARING_VIOLATION, INVALID_HANDLE_VALUE, OBJ_CASE_INSENSITIVE,
        UNICODE_STRING,
    },
    Globalization::{CompareStringOrdinal, CSTR_EQUAL, CSTR_GREATER_THAN, CSTR_LESS_THAN},
    Security::{
        Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW,
            ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SetSecurityInfo,
            SDDL_REVISION_1, SE_FILE_OBJECT,
        },
        GetAce, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, ACL,
        DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, PSID,
    },
    Storage::FileSystem::*,
    System::IO::IO_STATUS_BLOCK,
};

const SHARE_HELD: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;
const WALK_ACCESS: u32 = FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
// Attribute reads supply the reparse tag and creation time on the held handle.
const HELD_ACCESS: u32 = FILE_LIST_DIRECTORY
    | FILE_TRAVERSE
    | FILE_READ_ATTRIBUTES
    | READ_CONTROL
    | WRITE_DAC
    | SYNCHRONIZE;
const REMOVE_ACCESS: u32 = DELETE | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE;

#[derive(Debug)]
pub enum OpenError {
    Io(io::Error),
    UnsupportedVolume,
    ReparsePoint,
    Unstable,
}

impl From<io::Error> for OpenError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Read an existing file without following a reparse point in any component.
pub fn read_bounded_no_follow(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidData);
    let requested = checked_path_forms(path.as_os_str()).map_err(|_| invalid())?;
    let path = Path::new(requested.stored());
    let root = HeldRoot::open(
        path.parent().ok_or_else(invalid)?,
        false,
        |expected, actual| {
            same_path(expected, actual)
                .then_some(())
                .ok_or(OpenError::Unstable)
        },
    )
    .map_err(|error| match error {
        OpenError::Io(error) => error,
        _ => invalid(),
    })?;
    root.read_bounded_file(path.file_name().ok_or_else(invalid)?, limit)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectoryIdentity {
    pub file: FileIdentity,
    pub creation_time: u64,
}

pub fn directory_identity(file: &File) -> Result<DirectoryIdentity, OpenError> {
    ordinary_directory(file)?;
    Ok(DirectoryIdentity {
        file: file_identity(file)?,
        creation_time: file.metadata()?.creation_time(),
    })
}

#[derive(Debug)]
pub struct HeldRoot {
    path: PathBuf,
    // Keep all ancestors non-renamable even while there are no open profiles.
    chain: Vec<File>,
}

/// A requested prefix and the final path read from its held directory handle.
pub struct RootPathReading<'a> {
    requested: &'a str,
    observed: &'a str,
    chain: &'a [File],
}

impl RootPathReading<'_> {
    pub fn requested(&self) -> &str {
        self.requested
    }

    pub fn observed(&self) -> &str {
        self.observed
    }

    /// Read (held, reopened) IDs for each requested component below the held
    /// drive root, without following reparses or walking beneath a replacement.
    pub fn read_alias_ids(&self) -> Result<Vec<(FileIdentity, FileIdentity)>, OpenError> {
        let names = self.requested[7..]
            .split('\\')
            .filter(|name| !name.is_empty());
        if names.clone().count() + 1 != self.chain.len() {
            return Err(OpenError::Unstable);
        }
        let mut ids = Vec::new();
        ordinary_directory(&self.chain[0])?;
        for (name, pair) in names.zip(self.chain.windows(2)) {
            let [parent, held] = pair else {
                unreachable!("two adjacent handles")
            };
            let reopened = open_relative(
                parent,
                OsStr::new(name),
                WALK_ACCESS,
                SHARE_HELD,
                FILE_OPEN,
                FILE_DIRECTORY_FILE,
                None,
            )?;
            ordinary_directory(&reopened)?;
            ordinary_directory(held)?;
            ids.push((file_identity(held)?, file_identity(&reopened)?));
        }
        Ok(ids)
    }
}

impl HeldRoot {
    /// Report the requested and handle paths to `require_path` while each component is held.
    /// A refusal stops the walk before opening or creating any descendants.
    pub fn open(
        path: &Path,
        create_missing: bool,
        require_path: impl Fn(&str, &str) -> Result<(), OpenError>,
    ) -> Result<Self, OpenError> {
        Self::open_with_leaf_access(path, create_missing, require_path, WALK_ACCESS)
    }

    /// Acquire READ_CONTROL on the last component during the no-follow walk.
    /// Missing directories, if allowed, are created with the private descriptor.
    pub fn open_for_security_read(
        path: &Path,
        create_missing: bool,
        require_path: impl Fn(&str, &str) -> Result<(), OpenError>,
    ) -> Result<Self, OpenError> {
        Self::open_with_leaf_access(
            path,
            create_missing,
            require_path,
            WALK_ACCESS | READ_CONTROL,
        )
    }

    /// Open a root whose caller may need handle-relative evidence for an alias.
    pub fn open_with_alias_reading(
        path: &Path,
        create_missing: bool,
        require_path: impl Fn(RootPathReading<'_>) -> Result<(), OpenError>,
    ) -> Result<Self, OpenError> {
        Self::open_reading_with_leaf_access(path, create_missing, require_path, WALK_ACCESS)
    }

    /// Open with alias evidence available and acquire READ_CONTROL on the leaf.
    pub fn open_for_security_read_with_alias_reading(
        path: &Path,
        create_missing: bool,
        require_path: impl Fn(RootPathReading<'_>) -> Result<(), OpenError>,
    ) -> Result<Self, OpenError> {
        Self::open_reading_with_leaf_access(
            path,
            create_missing,
            require_path,
            WALK_ACCESS | READ_CONTROL,
        )
    }

    fn open_with_leaf_access(
        path: &Path,
        create_missing: bool,
        require_path: impl Fn(&str, &str) -> Result<(), OpenError>,
        leaf_access: u32,
    ) -> Result<Self, OpenError> {
        Self::open_reading_with_leaf_access(
            path,
            create_missing,
            |reading| require_path(reading.requested(), reading.observed()),
            leaf_access,
        )
    }

    fn open_reading_with_leaf_access(
        path: &Path,
        create_missing: bool,
        require_path: impl Fn(RootPathReading<'_>) -> Result<(), OpenError>,
        leaf_access: u32,
    ) -> Result<Self, OpenError> {
        let input = path.to_str().ok_or(OpenError::Unstable)?;
        if input.starts_with("\\\\") && !input.starts_with("\\\\?\\")
            || input
                .get(..8)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("\\\\?\\UNC\\"))
        {
            return Err(OpenError::UnsupportedVolume);
        }
        let paths = checked_path_forms(path.as_os_str()).map_err(|_| OpenError::Unstable)?;
        let root_name = wide_z(OsStr::new(&paths.stored()[..7]))?;
        let mut names = paths.spawn()[3..]
            .split('\\')
            .filter(|name| !name.is_empty())
            .peekable();
        let drive_access = if names.peek().is_none() {
            leaf_access
        } else {
            WALK_ACCESS
        };
        // The only path opened by name is the drive root, never an ancestor below it.
        let handle = unsafe {
            CreateFileW(
                root_name.as_ptr(),
                drive_access,
                SHARE_HELD,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error().into());
        }
        let drive = unsafe { File::from_raw_handle(handle) };
        ordinary_directory(&drive)?;
        check_volume(&drive)?;
        let mut expected = paths.stored()[..7].to_owned();
        let mut chain = vec![drive];
        let read_path = |requested: &str, chain: &[File]| -> Result<String, OpenError> {
            let observed = final_path(chain.last().expect("drive root is held"))?;
            require_path(RootPathReading {
                requested,
                observed: &observed,
                chain,
            })?;
            Ok(observed)
        };
        read_path(&expected, &chain)?;
        while let Some(name) = names.next() {
            let parent = chain.last().expect("drive root is held");
            let access = if names.peek().is_none() {
                leaf_access
            } else {
                WALK_ACCESS
            };
            let directory = open_or_create_dir(parent, OsStr::new(name), access, create_missing)?;
            if !expected.ends_with('\\') {
                expected.push('\\');
            }
            expected.push_str(name);
            chain.push(directory);
            read_path(&expected, &chain)?;
        }
        let actual = read_path(paths.stored(), &chain)?;
        Ok(Self {
            path: PathBuf::from(actual),
            chain,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn file(&self) -> &File {
        self.chain.last().expect("drive root is held")
    }

    pub fn read_identity(&self) -> Result<FileIdentity, OpenError> {
        Ok(file_identity(self.file())?)
    }

    /// Read the owner and DACL on a root opened with `open_for_security_read`.
    pub fn owner_and_dacl(&self) -> io::Result<String> {
        owner_and_dacl(self.file())
    }

    /// Read the owner SID on a root opened with `open_for_security_read`.
    pub fn owner_sid(&self) -> io::Result<String> {
        owner_sid(self.file())
    }

    /// Open an existing directory read-only to enumerate entries and read owner and DACL.
    pub fn inspect_profile_for_security_read(
        &self,
        relative: &Path,
    ) -> Result<Option<HeldProfile>, OpenError> {
        self.profile_entry(
            relative,
            false,
            WALK_ACCESS | FILE_LIST_DIRECTORY | READ_CONTROL,
            || {},
        )
    }

    fn profile_parent<'a>(
        &self,
        relative: &'a Path,
        create: bool,
    ) -> Result<(Vec<File>, &'a OsStr), OpenError> {
        let mut components = relative.components().peekable();
        let mut parents = Vec::new();
        while let Some(Component::Normal(name)) = components.next() {
            if components.peek().is_none() {
                return Ok((parents, name));
            }
            let parent = parents.last().unwrap_or_else(|| self.file());
            parents.push(open_or_create_dir(parent, name, WALK_ACCESS, create)?);
        }
        Err(OpenError::Unstable)
    }

    pub fn open_profile(&self, relative: &Path) -> Result<HeldProfile, OpenError> {
        self.profile(relative, false, HELD_ACCESS, || {})
    }

    pub fn inspect_profile(&self, relative: &Path) -> Result<HeldProfile, OpenError> {
        self.profile(relative, false, WALK_ACCESS, || {})
    }

    /// Read the directory or report a missing entry under a successfully opened parent.
    pub fn inspect_profile_if_present(
        &self,
        relative: &Path,
    ) -> Result<Option<HeldProfile>, OpenError> {
        self.profile_entry(relative, false, WALK_ACCESS, || {})
    }

    pub fn create_profile(&self, relative: &Path) -> Result<HeldProfile, OpenError> {
        self.profile(relative, true, HELD_ACCESS, || {})
    }

    fn profile(
        &self,
        relative: &Path,
        create: bool,
        access: u32,
        after_open: impl FnOnce(),
    ) -> Result<HeldProfile, OpenError> {
        self.profile_entry(relative, create, access, after_open)?
            .ok_or_else(|| io::Error::from_raw_os_error(ERROR_FILE_NOT_FOUND as i32).into())
    }

    fn profile_entry(
        &self,
        relative: &Path,
        create: bool,
        access: u32,
        after_open: impl FnOnce(),
    ) -> Result<Option<HeldProfile>, OpenError> {
        let mut requested = self.path.clone();
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err(OpenError::Unstable);
            };
            requested.push(name);
        }
        let requested =
            checked_path_forms(requested.as_os_str()).map_err(|_| OpenError::Unstable)?;
        let (parents, name) = self.profile_parent(relative, create)?;
        let parent = parents.last().unwrap_or_else(|| self.file());
        let file = if create {
            create_dir(parent, name, access)?
        } else {
            match open_relative(
                parent,
                name,
                access,
                SHARE_HELD,
                FILE_OPEN,
                FILE_DIRECTORY_FILE,
                None,
            ) {
                Err(error) if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) => {
                    return Ok(None);
                }
                result => result?,
            }
        };
        after_open();
        let identity = directory_identity(&file)?;
        let actual = final_path(&file)?;
        if !same_path(requested.stored(), &actual) {
            return Err(OpenError::Unstable);
        }
        Ok(Some(HeldProfile {
            file,
            path: PathBuf::from(actual),
            parents,
            name: name.to_owned(),
            identity,
        }))
    }
}

#[derive(Debug)]
pub struct HeldProfile {
    file: File,
    path: PathBuf,
    parents: Vec<File>,
    name: std::ffi::OsString,
    identity: DirectoryIdentity,
}

impl HeldProfile {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn identity(&self) -> DirectoryIdentity {
        self.identity
    }

    pub fn read_identity(&self) -> Result<DirectoryIdentity, OpenError> {
        directory_identity(&self.file)
    }

    pub fn read_final_path(&self) -> Result<String, OpenError> {
        Ok(final_path(&self.file)?)
    }

    /// Read the owner SID on a profile opened for security inspection.
    pub fn owner_sid(&self) -> io::Result<String> {
        owner_sid(&self.file)
    }

    /// Read the owner and DACL on a profile opened for security inspection.
    pub fn owner_and_dacl(&self) -> io::Result<String> {
        owner_and_dacl(&self.file)
    }

    /// Read the names and attributes reported by the held directory's enumeration.
    pub fn read_entries(&self) -> io::Result<Vec<DirectoryEntryReading>> {
        directory_entry_readings(&self.file)
    }

    /// Apply a private access-control list to the held directory, then open a
    /// handle that can set its owner.
    pub fn apply_private_dacl<'a>(
        &'a self,
        root: &'a HeldRoot,
    ) -> Result<ProfileOwner<'a>, OpenError> {
        let security = private_descriptor()?;
        security.apply_dacl(&self.file)?;
        // The original handle keeps the name pinned while the new DACL makes
        // WRITE_OWNER available. An owner's implicit rights don't include it.
        let file = open_relative(
            self.parents.last().unwrap_or_else(|| root.file()),
            &self.name,
            WRITE_OWNER | READ_CONTROL | FILE_READ_ATTRIBUTES,
            SHARE_HELD,
            FILE_OPEN,
            FILE_DIRECTORY_FILE,
            None,
        )?;
        Ok(ProfileOwner {
            _profile: self,
            file,
            security,
        })
    }

    /// Move the directory to a free `name` in `root`, through the handle whose
    /// identity the caller was given. Windows refuses while anything inside the
    /// directory is open.
    pub fn rename_into_root(
        self,
        root: &HeldRoot,
        name: &OsStr,
        on_reopened_identity: impl FnOnce(DirectoryIdentity) -> Result<(), OpenError>,
    ) -> Result<(), OpenError> {
        // This handle doesn't share deletion, which a rename needs.
        drop(self.file);
        let target = open_relative(
            self.parents.last().unwrap_or_else(|| root.file()),
            &self.name,
            REMOVE_ACCESS,
            SHARE_HELD,
            FILE_OPEN,
            FILE_DIRECTORY_FILE,
            None,
        )?;
        ordinary_directory(&target)?;
        on_reopened_identity(directory_identity(&target)?)?;
        entries::rename_into(&target, root.file(), name, false)?;
        Ok(())
    }

    /// Pass the reopened directory's identity to the caller while keeping its handle pinned.
    pub fn remove_tree(
        self,
        root: &HeldRoot,
        on_reopened_identity: impl FnOnce(DirectoryIdentity) -> Result<(), OpenError>,
    ) -> Result<(), OpenError> {
        self.remove_tree_with_hooks(root, || {}, || {}, on_reopened_identity)
    }

    fn remove_tree_with_hooks(
        self,
        root: &HeldRoot,
        after_listing: impl FnOnce(),
        handoff: impl FnOnce(),
        on_reopened_identity: impl FnOnce(DirectoryIdentity) -> Result<(), OpenError>,
    ) -> Result<(), OpenError> {
        remove_children(&self.file, after_listing)?;
        let Self {
            file,
            parents,
            name,
            ..
        } = self;
        drop(file);
        handoff();
        let target = open_relative(
            parents.last().unwrap_or_else(|| root.file()),
            &name,
            REMOVE_ACCESS,
            SHARE_HELD,
            FILE_OPEN,
            FILE_DIRECTORY_FILE,
            None,
        )?;
        ordinary_directory(&target)?;
        on_reopened_identity(directory_identity(&target)?)?;
        dispose(&target)?;
        Ok(())
    }
}

/// A WRITE_OWNER handle borrowed from the original held directory and its root.
pub struct ProfileOwner<'a> {
    _profile: &'a HeldProfile,
    file: File,
    security: Descriptor,
}

impl ProfileOwner<'_> {
    pub fn read_identity(&self) -> Result<DirectoryIdentity, OpenError> {
        directory_identity(&self.file)
    }

    pub fn set_private_owner(self) -> Result<(), OpenError> {
        Ok(self.security.apply_owner(&self.file)?)
    }
}

fn same_path(a: &str, b: &str) -> bool {
    path_order(a, b) == Some(Ordering::Equal)
}

/// Read Windows' case-insensitive ordinal ordering for two paths.
pub fn path_order(a: &str, b: &str) -> Option<Ordering> {
    let a: Vec<_> = a.encode_utf16().collect();
    let b: Vec<_> = b.encode_utf16().collect();
    // Both buffers are read only for their supplied lengths.
    match unsafe { CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1) }
    {
        CSTR_LESS_THAN => Some(Ordering::Less),
        CSTR_EQUAL => Some(Ordering::Equal),
        CSTR_GREATER_THAN => Some(Ordering::Greater),
        _ => None,
    }
}

fn wide_z(name: &OsStr) -> io::Result<Vec<u16>> {
    let mut wide: Vec<_> = name.encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    wide.push(0);
    Ok(wide)
}

#[cfg(test)]
fn read_long_path(path: &str) -> io::Result<String> {
    let input = wide_z(OsStr::new(path))?;
    // MAX_PATH plus the verbatim prefix.
    let mut wide = [0; 264];
    // The input is NUL-terminated and the output buffer has the supplied capacity.
    let len =
        unsafe { GetLongPathNameW(input.as_ptr(), wide.as_mut_ptr(), wide.len() as u32) } as usize;
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    if len >= wide.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    String::from_utf16(&wide[..len]).map_err(io::Error::other)
}

fn final_path(file: &File) -> io::Result<String> {
    let mut wide = [0; 264]; // MAX_PATH plus the verbatim prefix.
                             // The handle is held and the buffer is writable for the supplied capacity.
    let len = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            wide.as_mut_ptr(),
            wide.len() as u32,
            VOLUME_NAME_DOS,
        )
    } as usize;
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    if len >= wide.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    String::from_utf16(&wide[..len]).map_err(io::Error::other)
}

fn check_volume(root: &File) -> Result<(), OpenError> {
    // FILE_FS_DEVICE_INFORMATION contains two ULONGs: DeviceType and Characteristics.
    const FILE_FS_DEVICE_INFORMATION_CLASS: i32 = 4;
    let mut device = [0_u32; 2];
    let mut status = IO_STATUS_BLOCK::default();
    // Query the volume of the held handle rather than trusting a drive letter.
    let result = unsafe {
        NtQueryVolumeInformationFile(
            root.as_raw_handle(),
            &mut status,
            device.as_mut_ptr().cast(),
            size_of_val(&device) as u32,
            FILE_FS_DEVICE_INFORMATION_CLASS,
        )
    };
    if result != 0 {
        return Err(OpenError::UnsupportedVolume);
    }
    let mut fs = [0; 16];
    // Only the optional filesystem-name buffer is supplied.
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            root.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            fs.as_mut_ptr(),
            fs.len() as u32,
        )
    };
    let len = fs.iter().position(|&unit| unit == 0).unwrap_or(fs.len());
    if ok == 0 || !supported_volume(device[1], &fs[..len]) {
        return Err(OpenError::UnsupportedVolume);
    }
    Ok(())
}

fn supported_volume(characteristics: u32, fs: &[u16]) -> bool {
    const FILE_REMOTE_DEVICE: u32 = 0x10;
    characteristics & FILE_REMOTE_DEVICE == 0
        && matches!(String::from_utf16(fs).as_deref(), Ok("NTFS" | "ReFS"))
}

fn ordinary_directory(file: &File) -> Result<(), OpenError> {
    let flags = attributes(file)?;
    if flags & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(OpenError::ReparsePoint);
    }
    if flags & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Err(OpenError::Unstable);
    }
    Ok(())
}

fn attributes(file: &File) -> io::Result<u32> {
    let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
    // This request writes exactly FILE_ATTRIBUTE_TAG_INFO.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileAttributeTagInfo,
            (&mut tag as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
            size_of_val(&tag) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(tag.FileAttributes)
}

fn open_or_create_dir(
    parent: &File,
    name: &OsStr,
    access: u32,
    create: bool,
) -> Result<File, OpenError> {
    let open = || {
        open_relative(
            parent,
            name,
            access,
            SHARE_HELD,
            FILE_OPEN,
            FILE_DIRECTORY_FILE,
            None,
        )
    };
    let file = match open() {
        Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
            match create_dir(parent, name, access) {
                Err(OpenError::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists => {
                    open()?
                }
                result => result?,
            }
        }
        result => result?,
    };
    ordinary_directory(&file)?;
    Ok(file)
}

fn create_dir(parent: &File, name: &OsStr, access: u32) -> Result<File, OpenError> {
    let security = private_descriptor()?;
    // Creation returns the first handle with the requested sharing and DACL.
    // There is no by-name reopen between creating and pinning the directory.
    Ok(open_relative(
        parent,
        name,
        access,
        SHARE_HELD,
        FILE_CREATE,
        FILE_DIRECTORY_FILE,
        Some(&security),
    )?)
}

fn open_relative(
    parent: &File,
    name: &OsStr,
    access: u32,
    share: u32,
    disposition: u32,
    options: u32,
    security: Option<&Descriptor>,
) -> io::Result<File> {
    let mut wide: Vec<_> = name.encode_wide().collect();
    if wide.is_empty()
        || name == "."
        || name == ".."
        || wide
            .iter()
            .any(|unit| matches!(unit, 0 | 0x2f | 0x3a | 0x5c))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let bytes =
        u16::try_from(size_of_val(wide.as_slice())).map_err(|_| io::ErrorKind::InvalidInput)?;
    let name = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: wide.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: security.map_or(null(), |security| security.0.cast()),
        ..Default::default()
    };
    let mut status = IO_STATUS_BLOCK::default();
    let mut handle = null_mut();
    let options = options
        | FILE_OPEN_REPARSE_POINT
        | if access & SYNCHRONIZE != 0 {
            FILE_SYNCHRONOUS_IO_NONALERT
        } else {
            0
        };
    // The single-component name, parent, and optional security descriptor stay live.
    let result = unsafe {
        NtCreateFile(
            &mut handle,
            access,
            &attributes,
            &mut status,
            null(),
            0,
            share,
            disposition,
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

struct Descriptor(PSECURITY_DESCRIPTOR);

fn owner_and_dacl(file: &File) -> io::Result<String> {
    security_descriptor(file, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION)?
        .owner_and_dacl()
}

/// A discretionary access entry read from a filesystem handle.
pub struct FileAccessEntry {
    pub kind: u8,
    pub flags: u8,
    pub mask: u32,
    /// SID of a basic allow entry, or None for other entry types.
    pub allow_sid: Option<String>,
}

pub struct FileAccessList {
    pub owner: String,
    /// A missing or null DACL does not restrict access. An empty DACL does.
    pub entries: Option<Vec<FileAccessEntry>>,
}

/// Read the owner and discretionary access list from the open object.
pub fn file_access_list(file: &File) -> io::Result<FileAccessList> {
    let descriptor =
        security_descriptor(file, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION)?;
    // SAFETY: the owner SID and ACL are borrowed from the live descriptor.
    let owner = unsafe { sid_text(descriptor.owner()?)? };
    let mut present = 0;
    let mut defaulted = 0;
    let mut acl: *mut ACL = null_mut();
    if unsafe { GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut acl, &mut defaulted) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    if present == 0 || acl.is_null() {
        return Ok(FileAccessList {
            owner,
            entries: None,
        });
    }
    let mut entries = Vec::new();
    for index in 0..u32::from(unsafe { (*acl).AceCount }) {
        let mut ace = null_mut();
        if unsafe { GetAce(acl, index, &mut ace) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: GetAce returns the bytes of a complete ACE from the descriptor.
        // Windows defines the first four bytes as the header and the next four
        // as the access mask. A basic allow ACE then carries its SID inline.
        let entry = unsafe {
            let bytes = ace.cast::<u8>();
            let kind = *bytes;
            let size = bytes.add(2).cast::<u16>().read_unaligned();
            if size < 8 || (kind == 0 && size < 16) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            FileAccessEntry {
                kind,
                flags: *bytes.add(1),
                mask: bytes.add(4).cast::<u32>().read_unaligned(),
                allow_sid: if kind == 0 {
                    Some(sid_text(bytes.add(8).cast())?)
                } else {
                    None
                },
            }
        };
        entries.push(entry);
    }
    Ok(FileAccessList {
        owner,
        entries: Some(entries),
    })
}

/// Read the owner and DACL of an existing directory, following links in the path.
pub fn directory_owner_and_dacl(path: &Path) -> io::Result<String> {
    use std::os::windows::fs::OpenOptionsExt;
    let directory = std::fs::OpenOptions::new()
        .access_mode(READ_CONTROL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    owner_and_dacl(&directory)
}

fn owner_sid(file: &File) -> io::Result<String> {
    let descriptor = security_descriptor(file, OWNER_SECURITY_INFORMATION)?;
    // The returned SID points into `descriptor`, which stays live here.
    unsafe { sid_text(descriptor.owner()?) }
}

fn security_descriptor(file: &File, information: u32) -> io::Result<Descriptor> {
    let mut descriptor = null_mut();
    // The returned descriptor owns the requested security fields.
    win32_result(unsafe {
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
    })?;
    Ok(Descriptor(descriptor))
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // GetSecurityInfo and the SDDL converter allocate with LocalAlloc.
        unsafe { LocalFree(self.0) };
    }
}

fn private_descriptor() -> io::Result<Descriptor> {
    let user = current_process_token_user_sid()?;
    Descriptor::new(&format!("O:{user}D:P(A;OICI;FA;;;{user})(A;OICI;FA;;;SY)"))
}

/// Render the profile creation descriptor in the same form as the Windows owner and DACL reading.
pub fn private_directory_descriptor() -> io::Result<String> {
    private_descriptor()?.owner_and_dacl()
}

impl Descriptor {
    fn owner_and_dacl(&self) -> io::Result<String> {
        let mut text = null_mut();
        let mut length = 0;
        if unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                self.0,
                SDDL_REVISION_1,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut text,
                &mut length,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if text.is_null() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // Copy the returned buffer before freeing the allocation.
        let units = unsafe { std::slice::from_raw_parts(text, length as usize) };
        let end = units
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(units.len());
        let rendered = String::from_utf16(&units[..end]);
        unsafe { LocalFree(text.cast()) };
        rendered.map_err(|_| io::ErrorKind::InvalidData.into())
    }

    fn new(sddl: &str) -> io::Result<Self> {
        let wide = wide_z(OsStr::new(sddl))?;
        let mut descriptor = null_mut();
        // The NUL-terminated SDDL is read only; the converter initializes descriptor.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(descriptor))
    }

    fn apply_dacl(&self, file: &File) -> io::Result<()> {
        let mut present = 0;
        let mut dacl = null_mut();
        let mut defaulted = 0;
        // The returned DACL points into the live descriptor. Never apply a null DACL.
        if unsafe { GetSecurityDescriptorDacl(self.0, &mut present, &mut dacl, &mut defaulted) }
            == 0
            || present == 0
            || dacl.is_null()
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        win32_result(unsafe {
            SetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                dacl,
                null(),
            )
        })
    }

    fn owner(&self) -> io::Result<PSID> {
        let mut owner = null_mut();
        let mut defaulted = 0;
        // The returned owner SID points into the live descriptor.
        if unsafe { GetSecurityDescriptorOwner(self.0, &mut owner, &mut defaulted) } == 0
            || owner.is_null()
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(owner)
    }

    fn apply_owner(&self, file: &File) -> io::Result<()> {
        let owner = self.owner()?;
        win32_result(unsafe {
            SetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                owner,
                null_mut(),
                null(),
                null(),
            )
        })
    }
}

fn win32_result(code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

/// Empty `directory`. An entry that can't be removed stays and the others go all
/// the same, because the cookies may come after it. The first error is returned
/// at the end.
fn remove_children(directory: &File, after_listing: impl FnOnce()) -> Result<(), OpenError> {
    // Keep each directory open without share-delete until its own children
    // are gone. Use an explicit stack: browser-created nesting is unbounded.
    let mut stack = Vec::<(File, std::vec::IntoIter<std::ffi::OsString>)>::new();
    let mut entries = directory_entries(directory)?.into_iter();
    after_listing();
    let mut first_error = None;
    loop {
        let (parent, next) = match stack.last_mut() {
            Some((parent, entries)) => (&*parent, entries.next()),
            None => (directory, entries.next()),
        };
        let removed = if let Some(name) = next {
            match open_for_removal(parent, &name) {
                Ok((entry, Some(children))) => {
                    stack.push((entry, children.into_iter()));
                    Ok(())
                }
                Ok((entry, None)) => dispose(&entry).map_err(OpenError::from),
                Err(error) => Err(error),
            }
        } else if let Some((parent, _)) = stack.pop() {
            // A folder that kept something isn't empty and stays too.
            dispose(&parent).map_err(OpenError::from)
        } else {
            return first_error.map_or(Ok(()), Err);
        };
        if let Err(error) = removed {
            first_error.get_or_insert(error);
        }
    }
}

/// The entry `name`, with the names in it when it is a folder. A link counts as
/// a file: it is removed itself and never followed.
fn open_for_removal(
    parent: &File,
    name: &std::ffi::OsStr,
) -> Result<(File, Option<Vec<std::ffi::OsString>>), OpenError> {
    let entry = open_relative(parent, name, REMOVE_ACCESS, SHARE_HELD, FILE_OPEN, 0, None)?;
    let folder = attributes(&entry)? & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
        == FILE_ATTRIBUTE_DIRECTORY;
    let children = folder.then(|| directory_entries(&entry)).transpose()?;
    Ok((entry, children))
}

fn directory_entries(file: &File) -> io::Result<Vec<std::ffi::OsString>> {
    Ok(directory_entry_readings(file)?
        .into_iter()
        .map(|entry| entry.name)
        .collect())
}

fn directory_entry_readings(file: &File) -> io::Result<Vec<DirectoryEntryReading>> {
    use std::os::windows::ffi::OsStringExt;
    const NAME_OFFSET: usize = std::mem::offset_of!(FILE_FULL_DIR_INFO, FileName);
    // A fixed, aligned buffer is reused for each batch. Each batch is copied
    // out before the next call invalidates its offsets and filename slices.
    let mut buffer = vec![0_u64; 8192];
    let capacity = size_of_val(buffer.as_slice());
    let mut entries = Vec::new();
    let mut class = FileFullDirectoryRestartInfo;
    loop {
        let base = buffer.as_mut_ptr().cast::<u8>();
        // The directory handle has FILE_LIST_DIRECTORY; the whole buffer is writable.
        if unsafe {
            GetFileInformationByHandleEx(file.as_raw_handle(), class, base.cast(), capacity as u32)
        } == 0
        {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                Ok(entries)
            } else {
                Err(error)
            };
        }
        class = FileFullDirectoryInfo;
        let mut offset = 0;
        loop {
            if offset + size_of::<FILE_FULL_DIR_INFO>() > capacity {
                return Err(io::ErrorKind::InvalidData.into());
            }
            // The names are variable-length; read only the fixed header and
            // bounds-check both the name and the offset of the next record.
            let info = unsafe {
                base.add(offset)
                    .cast::<FILE_FULL_DIR_INFO>()
                    .read_unaligned()
            };
            let start = offset + NAME_OFFSET;
            let len = info.FileNameLength as usize;
            let next = info.NextEntryOffset as usize;
            if !len.is_multiple_of(2)
                || start + len > capacity
                || next != 0 && (next < NAME_OFFSET + len || offset + next >= capacity)
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            // Windows placed a UTF-16 filename in the aligned record.
            if !start.is_multiple_of(2) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let name =
                unsafe { std::slice::from_raw_parts(base.add(start).cast::<u16>(), len / 2) };
            if name != [0x2e] && name != [0x2e, 0x2e] {
                entries.push(DirectoryEntryReading {
                    name: std::ffi::OsString::from_wide(name),
                    attributes: info.FileAttributes,
                });
            }
            if next == 0 {
                break;
            }
            offset += next;
        }
    }
}

fn dispose(file: &File) -> io::Result<()> {
    let disposition = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    };
    // Dispose exactly the held entry, including when the entry is a reparse point.
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfoEx,
            (&disposition as *const FILE_DISPOSITION_INFO_EX).cast::<c_void>(),
            size_of_val(&disposition) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Write a new temporary file and flush it before the same-volume rename.
/// The caller must reconcile the destination if publication reports an error.
pub fn publish_record(
    temporary: &Path,
    destination: &Path,
    bytes: &[u8],
    replace: bool,
) -> io::Result<()> {
    let source = wide_z(temporary.as_os_str())?;
    let target = wide_z(destination.as_os_str())?;
    let mut file = File::create_new(temporary)?;
    let result = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = result.and_then(|()| move_write_through(&source, &target, replace));
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

/// Rename a synced file or directory on the same volume without a copy fallback.
pub fn rename_write_through(source: &Path, destination: &Path, replace: bool) -> io::Result<()> {
    let source = wide_z(source.as_os_str())?;
    let target = wide_z(destination.as_os_str())?;
    move_write_through(&source, &target, replace)
}

fn move_write_through(source: &[u16], target: &[u16], replace: bool) -> io::Result<()> {
    let flags = MOVEFILE_WRITE_THROUGH
        | if replace {
            MOVEFILE_REPLACE_EXISTING
        } else {
            0
        };
    retry_while_held(|| move_file(source, target, flags))
}

fn move_file(source: &[u16], target: &[u16], flags: u32) -> io::Result<()> {
    // Both names come from wide_z. No copy fallback is permitted.
    if unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), flags) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Waits between tries of a rename that another program is in the way of, 310 ms in all.
const HELD_WAITS_MS: [u64; 5] = [10, 20, 40, 80, 160];

/// Repeat a rename that Windows refuses because another program has one of the two files open.
/// A virus scanner does that for a moment to every file that was just written. Windows then
/// says "sharing violation" or "access denied". A lasting refusal comes back after the last try.
fn retry_while_held(mut rename: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    for wait in HELD_WAITS_MS {
        match rename() {
            Err(error)
                if error.raw_os_error().is_some_and(|code| {
                    [ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION].contains(&(code as u32))
                }) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(wait));
            }
            done => return done,
        }
    }
    rename()
}

#[cfg(test)]
mod tests;

mod entries;
pub use entries::{private_file_security, AppendHandle, StagedFile};
pub use entries::{read_directory_entries, replace_file_no_follow, DirectoryEntryReading};

#[cfg(feature = "spawn-test-fixtures")]
#[doc(hidden)]
pub mod rebind_test_fixture;
