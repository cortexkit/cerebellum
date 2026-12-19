//! Retain the executable and its ancestors across verification and process creation.

use std::cmp::Ordering;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::{
    ffi::OsStrExt,
    fs::OpenOptionsExt,
    io::{AsRawHandle, BorrowedHandle, FromRawHandle},
};
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Wdk::{
    Foundation::OBJECT_ATTRIBUTES,
    Storage::FileSystem::{
        FileCaseSensitiveInformation, NtCreateFile, NtQueryInformationFile,
        FILE_CASE_SENSITIVE_INFORMATION, FILE_OPEN, FILE_OPEN_REPARSE_POINT,
        FILE_SYNCHRONOUS_IO_NONALERT,
    },
};
use windows_sys::Win32::{
    Foundation::{
        RtlNtStatusToDosError, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, INVALID_HANDLE_VALUE,
        MAX_PATH, OBJ_CASE_INSENSITIVE, UNICODE_STRING,
    },
    Globalization::{CompareStringOrdinal, CSTR_EQUAL},
    Storage::FileSystem::*,
    System::Threading::{
        GetCurrentProcess, IsWow64Process2, QueryFullProcessImageNameW, PROCESS_NAME_NATIVE,
    },
    System::IO::IO_STATUS_BLOCK,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenExecutableError {
    Missing,
    ReparsePoint,
    UnstablePath,
}

impl OpenExecutableError {
    fn from_open(error: io::Error) -> Self {
        match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => Self::Missing,
            _ => OpenExecutableError::UnstablePath,
        }
    }
}

const VERBATIM: &str = "\\\\?\\";
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
const DIRECTORY_ACCESS: u32 = FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
// NtCreateFile requires SYNCHRONIZE for a synchronous handle, which WinTrust reads.
const IMAGE_ACCESS: u32 = FILE_READ_DATA | FILE_EXECUTE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;

#[derive(Debug)]
pub struct PathForms {
    stored: String,
    spawn: String,
}

impl PathForms {
    pub fn stored(&self) -> &str {
        &self.stored
    }

    pub fn spawn(&self) -> &str {
        &self.spawn
    }
}

/// A local DOS path exactly representable with and without the verbatim prefix.
pub fn checked_path_forms(path: &OsStr) -> Result<PathForms, OpenExecutableError> {
    let refuse = OpenExecutableError::UnstablePath;
    let path = path.to_str().ok_or(refuse)?;
    let spawn = path.strip_prefix(VERBATIM).unwrap_or(path);
    let wide: Vec<u16> = spawn.encode_utf16().chain([0]).collect();
    if !matches!(spawn.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic())
        || wide.len() > MAX_PATH as usize
        || (!spawn[3..].is_empty() && spawn[3..].split('\\').any(ambiguous_component))
    {
        return Err(refuse);
    }
    let mut full = [0; MAX_PATH as usize];
    // Absolute, NUL-terminated input and a fixed-size writable output buffer.
    let len = unsafe { GetFullPathNameW(wide.as_ptr(), MAX_PATH, full.as_mut_ptr(), null_mut()) }
        as usize;
    if full.get(..len) != Some(&wide[..wide.len() - 1]) {
        return Err(refuse);
    }
    Ok(PathForms {
        stored: format!("{VERBATIM}{spawn}"),
        spawn: spawn.to_owned(),
    })
}

pub(crate) fn ambiguous_component(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with(['.', ' '])
        || name
            .chars()
            .any(|ch| ch <= '\u{1f}' || matches!(ch, '/' | ':' | '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return true;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    // The Win32 device namespace still recognizes these names with extensions.
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|n| {
            matches!(
                n,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

#[derive(Debug)]
pub struct HeldExecutable {
    image: File,
    paths: PathForms,
    ancestors: Vec<File>,
}

impl HeldExecutable {
    pub fn open(path: &Path) -> Result<Self, OpenExecutableError> {
        Self::walk(path, |_| {})
    }

    pub fn paths(&self) -> &PathForms {
        &self.paths
    }

    pub fn image(&self) -> &File {
        &self.image
    }

    /// Read the NT device path (`\Device\HarddiskVolumeN\...`) of the name
    /// this handle was opened through, in the same form that
    /// [`Self::read_spawned_image`] reports for a created process.
    pub fn read_native_image_path(&self) -> io::Result<String> {
        final_path(&self.image, VOLUME_NAME_NT)
    }

    pub fn read_parent_identity(&self) -> io::Result<crate::FileIdentity> {
        crate::file_identity(self.install_directory())
    }

    /// Read the name and file ID reported for the process, using the retained
    /// volume root so a drive remapping or reparse point cannot redirect the read.
    pub fn read_spawned_image(
        &self,
        process: BorrowedHandle<'_>,
    ) -> io::Result<SpawnedImageReading> {
        self.read_image_on_held_volume(&process_native_path(process)?)
    }

    fn read_image_on_held_volume(&self, native: &str) -> io::Result<SpawnedImageReading> {
        let invalid = || io::Error::from(io::ErrorKind::InvalidData);
        for directory in &self.ancestors {
            check_case_insensitive_directory(directory).map_err(|_| invalid())?;
        }
        let root = self.ancestors.first().expect("the drive root is retained");
        let root_path = final_path(root, VOLUME_NAME_NT)?;
        let root_path = root_path.trim_end_matches('\\');
        let (prefix, rest) = native
            .split_at_checked(root_path.len())
            .ok_or_else(invalid)?;
        let rest = rest.strip_prefix('\\').ok_or_else(invalid)?;
        if !ordinal_eq_ignore_case(prefix.as_ref(), root_path.as_ref())
            || rest
                .split('\\')
                .any(|name| ambiguous_component(name) || name.encode_utf16().count() > 255)
        {
            return Err(invalid());
        }
        let (image, ancestors) = open_below(root, rest, FILE_READ_ATTRIBUTES | SYNCHRONIZE, |_| {})
            .map_err(|_| invalid())?;
        Ok(SpawnedImageReading {
            native_path: final_path(&image, VOLUME_NAME_NT)?,
            identity: crate::file_identity(&image)?,
            parent_identity: crate::file_identity(ancestors.last().unwrap_or(root))?,
        })
    }

    pub(crate) fn install_directory(&self) -> &File {
        self.ancestors.last().expect("the drive root is retained")
    }

    fn walk(
        path: &Path,
        mut after_open_directory: impl FnMut(&str),
    ) -> Result<Self, OpenExecutableError> {
        let refuse = OpenExecutableError::UnstablePath;
        let requested = checked_path_forms(path.as_os_str())?;
        let (drive, rest) = requested.spawn.split_at(3);
        if rest.is_empty() {
            return Err(refuse);
        }
        let root_name: Vec<u16> = VERBATIM
            .encode_utf16()
            .chain(drive.encode_utf16())
            .chain([0])
            .collect();
        // This is only the drive root. No unchecked ancestor is traversed by name.
        let root = unsafe {
            CreateFileW(
                root_name.as_ptr(),
                DIRECTORY_ACCESS,
                SHARE_ALL,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            )
        };
        if root == INVALID_HANDLE_VALUE {
            return Err(OpenExecutableError::from_open(io::Error::last_os_error()));
        }
        // CreateFileW returned an owned handle, not INVALID_HANDLE_VALUE.
        let root = unsafe { File::from_raw_handle(root) };
        check_attributes(&root, true)?;
        check_volume(&root)?;
        check_case_insensitive_directory(&root)?;
        after_open_directory(drive);
        let (image, directories) = open_below(&root, rest, IMAGE_ACCESS, after_open_directory)?;
        let actual = final_path(&image, VOLUME_NAME_DOS).map_err(|_| refuse)?;
        let paths = checked_path_forms(OsStr::new(&actual))?;
        let read_requested = || {
            if ordinal_eq_ignore_case(requested.stored.as_ref(), actual.as_ref()) {
                // The original walk already proved the requested spelling is long.
                return Ok(requested.stored.clone());
            }
            let invalid = || io::Error::from(io::ErrorKind::InvalidData);
            // Only admit aliases under the same DOS drive root, not names through a substituted drive.
            let actual_root = final_path(&root, VOLUME_NAME_DOS)?;
            if !ordinal_eq_ignore_case(requested.stored[..7].as_ref(), actual_root.as_ref())
                || paths.spawn[3..].split('\\').count() != rest.split('\\').count()
            {
                return Err(invalid());
            }
            // Re-read the requested spelling from the retained root, with the
            // same no-follow checks. A renamed or replaced ancestor must not
            // turn a different pathname into an alias of the held image.
            let (named, named_directories) =
                open_below(&root, rest, FILE_READ_ATTRIBUTES | SYNCHRONIZE, |_| {})
                    .map_err(|_| invalid())?;
            if crate::file_identity(&named)? != crate::file_identity(&image)?
                || crate::file_identity(named_directories.last().unwrap_or(&root))?
                    != crate::file_identity(directories.last().unwrap_or(&root))?
            {
                return Err(invalid());
            }
            final_path(&named, VOLUME_NAME_DOS)
        };
        if !matches!(
            crate::read_normalized_path_order(read_requested, || Ok(paths.stored.clone())),
            Ok(Ordering::Equal)
        ) {
            return Err(refuse);
        }
        let mut ancestors = vec![root];
        ancestors.extend(directories);
        Ok(Self {
            image,
            paths,
            ancestors,
        })
    }
}

fn open_below(
    root: &File,
    rest: &str,
    leaf_access: u32,
    mut after_open_directory: impl FnMut(&str),
) -> Result<(File, Vec<File>), OpenExecutableError> {
    let mut ancestors = Vec::new();
    let mut names = rest.split('\\').peekable();
    while let Some(name) = names.next() {
        let is_dir = names.peek().is_some();
        let parent = ancestors.last().unwrap_or(root);
        let (access, share) = if is_dir {
            (DIRECTORY_ACCESS, SHARE_ALL)
        } else {
            (leaf_access, FILE_SHARE_READ)
        };
        let file = open_relative_component(parent, name, access, share)
            .map_err(OpenExecutableError::from_open)?;
        check_attributes(&file, is_dir)?;
        if !is_dir {
            return Ok((file, ancestors));
        }
        check_case_insensitive_directory(&file)?;
        ancestors.push(file);
        after_open_directory(name);
    }
    Err(OpenExecutableError::UnstablePath)
}

fn check_case_insensitive_directory(file: &File) -> Result<(), OpenExecutableError> {
    let mut information = FILE_CASE_SENSITIVE_INFORMATION::default();
    let mut result = IO_STATUS_BLOCK::default();
    // The directory is held; the query fills the case flags and status block.
    let status = unsafe {
        NtQueryInformationFile(
            file.as_raw_handle(),
            &mut result,
            (&mut information as *mut FILE_CASE_SENSITIVE_INFORMATION).cast(),
            size_of::<FILE_CASE_SENSITIVE_INFORMATION>() as u32,
            FileCaseSensitiveInformation,
        )
    };
    // A case-folded reopen cannot prove what was mapped if a directory is
    // case-sensitive or the filesystem does not report its case semantics.
    if status != 0 || information.Flags != 0 {
        return Err(OpenExecutableError::UnstablePath);
    }
    Ok(())
}

pub(crate) fn open_relative_component(
    parent: &File,
    component: &str,
    access: u32,
    share: u32,
) -> io::Result<File> {
    let mut wide: Vec<u16> = component.encode_utf16().collect();
    let bytes = (wide.len() * size_of::<u16>()) as u16; // bounded by MAX_PATH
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
        ..Default::default()
    };
    let mut status = IO_STATUS_BLOCK::default();
    let mut handle = null_mut();
    // The root handle is live and the name is one component. The kernel must
    // return a reparse point itself rather than follow its target.
    let result = unsafe {
        NtCreateFile(
            &mut handle,
            access,
            &attributes,
            &mut status,
            null(),
            0,
            share,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            null(),
            0,
        )
    };
    if result < 0 {
        // Translate an NTSTATUS, not the thread's unrelated Win32 last error.
        return Err(io::Error::from_raw_os_error({
            crate::desk_note!("NtOpenFile(relative component)", "NTSTATUS={result:#010x}");
            unsafe { RtlNtStatusToDosError(result) as i32 }
        }));
    }
    // The successful open transfers this handle to the caller.
    Ok(unsafe { File::from_raw_handle(handle) })
}

fn check_attributes(file: &File, directory: bool) -> Result<(), OpenExecutableError> {
    let tag = attribute_tag(file).map_err(|_| OpenExecutableError::UnstablePath)?;
    check_attribute_kind(tag, directory)
}

pub(crate) fn attribute_tag(file: &File) -> io::Result<FILE_ATTRIBUTE_TAG_INFO> {
    let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
    // FileAttributeTagInfo writes a FILE_ATTRIBUTE_TAG_INFO into the buffer.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileAttributeTagInfo,
            (&mut tag as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(tag)
}

/// Names and IDs observed through no-follow, attribute-only opens.
pub struct DosPathReading {
    /// Absent if the traversal encountered a reparse point.
    pub normalized: Option<String>,
    /// The drive root, each ancestor, and the leaf, in order.
    pub identities: Vec<crate::FileIdentity>,
    pub is_directory: bool,
}

pub fn read_dos_path(path: &str) -> io::Result<DosPathReading> {
    if !matches!(path.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic())
        || path.encode_utf16().count() > 32763
        || (!path[3..].is_empty()
            && path[3..]
                .split('\\')
                .any(|name| ambiguous_component(name) || name.encode_utf16().count() > 255))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    const ACCESS: u32 = FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    // The trace names a failing component by its position (the drive root
    // is 0), never by name: callers pass paths that can hold user names.
    let mut file = OpenOptions::new()
        .access_mode(ACCESS)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(format!("{VERBATIM}{}", &path[..3]))
        .inspect_err(|_error| crate::desk_note!("read_dos_path", "component=0 open: {_error:?}"))?;
    let mut names = path[3..]
        .split('\\')
        .filter(|name| !name.is_empty())
        .peekable();
    let mut identities = Vec::new();
    loop {
        let tag = attribute_tag(&file).inspect_err(|_error| {
            crate::desk_note!(
                "read_dos_path",
                "component={} attributes: {_error:?}",
                identities.len()
            )
        })?;
        let is_directory = tag.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        if tag.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Ok(DosPathReading {
                normalized: None,
                identities,
                is_directory,
            });
        }
        let identity = crate::file_identity(&file).inspect_err(|_error| {
            crate::desk_note!(
                "read_dos_path",
                "component={} file ID: {_error:?}",
                identities.len()
            )
        })?;
        identities.push(identity);
        let Some(name) = names.next() else {
            return Ok(DosPathReading {
                normalized: Some(final_path(&file, VOLUME_NAME_DOS)?),
                identities,
                is_directory,
            });
        };
        if !is_directory {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        file = open_relative_component(&file, name, ACCESS, SHARE_ALL).inspect_err(|_error| {
            crate::desk_note!(
                "read_dos_path",
                "component={} open: {_error:?}",
                identities.len()
            )
        })?;
    }
}

pub(crate) fn check_attribute_kind(
    tag: FILE_ATTRIBUTE_TAG_INFO,
    directory: bool,
) -> Result<(), OpenExecutableError> {
    if tag.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(OpenExecutableError::ReparsePoint);
    }
    if (tag.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory {
        return Err(OpenExecutableError::UnstablePath);
    }
    Ok(())
}

fn check_volume(root: &File) -> Result<(), OpenExecutableError> {
    let refuse = OpenExecutableError::UnstablePath;
    // Remote shares have no mount-manager volume GUID. Check the held object,
    // not the drive letter, which can be remapped between two by-name queries.
    if !final_path(root, VOLUME_NAME_GUID)
        .map_err(|_| refuse)?
        .starts_with("\\\\?\\Volume{")
    {
        return Err(refuse);
    }
    let mut fs = [0; 32];
    // Only the filesystem name is requested; all optional outputs are null.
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
    let len = fs.iter().position(|&ch| ch == 0).ok_or(refuse)?;
    if ok == 0
        || !matches!(
            String::from_utf16(&fs[..len]).as_deref(),
            Ok("NTFS" | "ReFS")
        )
    {
        return Err(refuse);
    }
    Ok(())
}

pub(crate) fn final_path(file: &File, volume_mode: u32) -> io::Result<String> {
    let mut wide = [0; 32768];
    // The file is held and Windows gets a writable UTF-16 buffer.
    let len = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            wide.as_mut_ptr(),
            wide.len() as u32,
            volume_mode,
        )
    } as usize;
    match len {
        0 => Err(io::Error::last_os_error()),
        len if len >= wide.len() => Err(io::ErrorKind::InvalidData.into()),
        len => String::from_utf16(&wide[..len]).map_err(io::Error::other),
    }
}

/// Read Windows' ordinal case-insensitive equality without a lossy path conversion.
pub fn ordinal_eq_ignore_case(a: &OsStr, b: &OsStr) -> bool {
    let a: Vec<u16> = a.encode_wide().collect();
    let b: Vec<u16> = b.encode_wide().collect();
    // Both buffers are read only for their supplied lengths.
    unsafe {
        CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1)
            == CSTR_EQUAL
    }
}

pub fn native_pe_machine() -> io::Result<u16> {
    let mut process = 0;
    let mut native = 0;
    // The current-process pseudohandle is valid for this query and both outputs are writable.
    if unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, &mut native) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(native)
}

/// Read the file identity at the native image path reported for a held process.
/// Launch callers hold the original image independently so its path is stable.
pub fn read_process_image_identity(process: BorrowedHandle<'_>) -> io::Result<crate::FileIdentity> {
    read_process_image(process).map(|reading| reading.identity)
}

/// Read the process's reported NT image spelling and the file identity at it.
/// Callers comparing it to a held executable use [`HeldExecutable::read_spawned_image`]
/// to get a long spelling through the retained namespace instead.
pub fn read_process_image(process: BorrowedHandle<'_>) -> io::Result<ProcessImageReading> {
    let native = process_native_path(process)?;
    // Open the native device path without interpreting a DOS drive mapping.
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(format!("\\\\?\\GLOBALROOT{native}"))?;
    check_attributes(&file, false).map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(ProcessImageReading {
        native_path: native,
        identity: crate::file_identity(&file)?,
    })
}

/// The image a process was created from, as reported on that process's handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessImageReading {
    /// NT device path (`\Device\HarddiskVolumeN\...`) of the reported image.
    pub native_path: String,
    pub identity: crate::FileIdentity,
}

/// File and parent readings opened relative to the retained volume root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnedImageReading {
    pub native_path: String,
    pub identity: crate::FileIdentity,
    pub parent_identity: crate::FileIdentity,
}

fn process_native_path(process: BorrowedHandle<'_>) -> io::Result<String> {
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    // The caller retains the live process object and the buffer is writable.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process.as_raw_handle(),
            PROCESS_NAME_NATIVE,
            path.as_mut_ptr(),
            &mut len,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let native = String::from_utf16(path.get(..len as usize).ok_or(io::ErrorKind::InvalidData)?)
        .map_err(io::Error::other)?;
    if !native.starts_with("\\Device\\") || native.contains('\0') {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(native)
}

use std::ffi::CStr;
use std::marker::PhantomData;
use windows_sys::Win32::Security::{Cryptography::*, WinTrust::*};

pub use windows_sys::Win32::{
    Foundation::{CERT_E_REVOKED, CRYPT_E_REVOCATION_OFFLINE, CRYPT_E_REVOKED, TRUST_E_BAD_DIGEST},
    Security::Cryptography::{
        CERT_TRUST_IS_OFFLINE_REVOCATION, CERT_TRUST_IS_REVOKED,
        CERT_TRUST_REVOCATION_STATUS_UNKNOWN,
    },
};

#[derive(Debug)]
pub struct SignatureStatus {
    pub provider_status: i32,
    pub chain_errors: Option<u32>,
    pub signer: Option<SignatureSigner>,
}

#[derive(Debug)]
pub struct SignatureSigner {
    pub common_name: Option<String>,
    pub organization: Option<String>,
    pub code_signing_eku: bool,
    pub root_sha256: Option<[u8; 32]>,
}

impl HeldExecutable {
    /// Read the provider status, the selected chain's status, and signer facts.
    /// The provider state closes before this owned snapshot leaves the call.
    pub fn read_signature_status(&self) -> SignatureStatus {
        self.with_signature_state(|state, provider_status| {
            let chain = state.chain();
            let signer = chain.and_then(chain_certificates).and_then(|certificates| {
                let leaf = certificates.first()?;
                Some(SignatureSigner {
                    common_name: cert_name(leaf, c"2.5.4.3"),
                    organization: cert_name(leaf, c"2.5.4.10"),
                    code_signing_eku: code_signing_eku(leaf),
                    root_sha256: certificates.last().and_then(|root| cert_hash(root)),
                })
            });
            SignatureStatus {
                provider_status,
                chain_errors: chain.map(|c| c.TrustStatus.dwErrorStatus),
                signer,
            }
        })
    }

    fn with_signature_state<T>(&self, read: impl FnOnce(&TrustState<'_>, i32) -> T) -> T {
        let path: Vec<u16> = self.paths.stored.encode_utf16().chain([0]).collect();
        let mut target = WINTRUST_FILE_INFO {
            cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: path.as_ptr(),
            hFile: self.image.as_raw_handle(),
            pgKnownSubject: null_mut(),
        };
        let (state, provider) = TrustState::verify(&mut target);
        read(&state, provider)
    }
}

struct TrustState<'a>(WINTRUST_DATA, PhantomData<&'a mut WINTRUST_FILE_INFO>);

impl<'a> TrustState<'a> {
    fn verify(target: &'a mut WINTRUST_FILE_INFO) -> (Self, i32) {
        let mut state = Self(
            WINTRUST_DATA {
                cbStruct: size_of::<WINTRUST_DATA>() as u32,
                dwUIChoice: WTD_UI_NONE,
                fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
                dwUnionChoice: WTD_CHOICE_FILE,
                Anonymous: WINTRUST_DATA_0 { pFile: target },
                dwStateAction: WTD_STATEACTION_VERIFY,
                dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
                ..Default::default()
            },
            PhantomData,
        );
        let result = state.call();
        (state, result)
    }

    fn call(&mut self) -> i32 {
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        // The data's FILE union member remains valid for both VERIFY and CLOSE.
        unsafe {
            WinVerifyTrust(
                null_mut(),
                &mut action,
                (&mut self.0 as *mut WINTRUST_DATA).cast(),
            )
        }
    }

    fn chain(&self) -> Option<&CERT_CHAIN_CONTEXT> {
        if self.0.hWVTStateData.is_null() {
            return None;
        }
        // Provider state owns the chain; select the primary signer, not a timestamp.
        unsafe {
            let data = WTHelperProvDataFromStateData(self.0.hWVTStateData);
            if data.is_null() {
                return None;
            }
            WTHelperGetProvSignerFromChain(data, 0, 0, 0)
                .as_ref()?
                .pChainContext
                .as_ref()
        }
    }
}

impl Drop for TrustState<'_> {
    fn drop(&mut self) {
        self.0.dwStateAction = WTD_STATEACTION_CLOSE;
        self.call();
    }
}

fn chain_certificates(chain: &CERT_CHAIN_CONTEXT) -> Option<Vec<&CERT_CONTEXT>> {
    // A single simple chain directly ties the signing leaf to the pinned root.
    // Do not pin the root of a second simple chain belonging to a trust list.
    if chain.cChain != 1 || chain.rgpChain.is_null() {
        return None;
    }
    // WinTrust still owns these arrays and the certificate contexts they point to.
    unsafe {
        let path = (*chain.rgpChain).as_ref()?;
        if path.cElement < 2 || path.rgpElement.is_null() {
            return None;
        }
        std::slice::from_raw_parts(path.rgpElement, path.cElement as usize)
            .iter()
            .map(|node| (*node).as_ref()?.pCertContext.as_ref())
            .collect()
    }
}

fn cert_name(cert: &CERT_CONTEXT, oid: &CStr) -> Option<String> {
    let attr = oid.as_ptr().cast_mut().cast();
    // CERT_NAME_ATTR_TYPE takes a NUL-terminated ANSI object identifier in pvTypePara.
    let len = unsafe { CertGetNameStringW(cert, CERT_NAME_ATTR_TYPE, 0, attr, null_mut(), 0) };
    if len == 0 {
        return None;
    }
    let mut name = vec![0; len as usize];
    // The buffer has the length (including NUL) just returned by Crypt32.
    let written =
        unsafe { CertGetNameStringW(cert, CERT_NAME_ATTR_TYPE, 0, attr, name.as_mut_ptr(), len) };
    read_wide_string(name, written, len)
}

fn read_wide_string(mut wide: Vec<u16>, written: u32, expected: u32) -> Option<String> {
    if written != expected || wide.pop() != Some(0) || wide.contains(&0) {
        return None;
    }
    String::from_utf16(&wide).ok()
}

fn code_signing_eku(cert: &CERT_CONTEXT) -> bool {
    let flags = CERT_FIND_EXT_ONLY_ENHKEY_USAGE_FLAG;
    let mut len = 0;
    // Read the signed certificate extension, not usage overrides on the store entry.
    if unsafe { CertGetEnhancedKeyUsage(cert, flags, null_mut(), &mut len) } == 0
        || (len as usize) < size_of::<CTL_USAGE>()
    {
        return false;
    }
    let mut buffer = vec![0usize; (len as usize).div_ceil(size_of::<usize>())];
    let usage = buffer.as_mut_ptr().cast::<CTL_USAGE>();
    // Crypt32 initializes the aligned buffer and its array of terminated OIDs.
    unsafe {
        if CertGetEnhancedKeyUsage(cert, flags, usage, &mut len) == 0 {
            return false;
        }
        let usage = &*usage;
        if usage.cUsageIdentifier == 0 || usage.rgpszUsageIdentifier.is_null() {
            return false;
        }
        std::slice::from_raw_parts(usage.rgpszUsageIdentifier, usage.cUsageIdentifier as usize)
            .iter()
            .any(|&oid| !oid.is_null() && CStr::from_ptr(oid.cast()) == c"1.3.6.1.5.5.7.3.3")
    }
}

fn cert_hash(cert: &CERT_CONTEXT) -> Option<[u8; 32]> {
    if cert.pbCertEncoded.is_null() || cert.cbCertEncoded == 0 {
        return None;
    }
    // The context keeps its complete encoded certificate alive for this call.
    hash_der(unsafe { std::slice::from_raw_parts(cert.pbCertEncoded, cert.cbCertEncoded as usize) })
}

pub(crate) fn hash_der(der: &[u8]) -> Option<[u8; 32]> {
    let mut hash = [0; 32];
    let mut len = hash.len() as u32;
    // The input is live and the writable output can accommodate a SHA-256 digest.
    let ok = unsafe {
        CryptHashCertificate2(
            BCRYPT_SHA256_ALGORITHM,
            0,
            null(),
            der.as_ptr(),
            der.len().try_into().ok()?,
            hash.as_mut_ptr(),
            &mut len,
        )
    };
    (ok != 0 && len as usize == hash.len()).then_some(hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::fs;
    use std::io::Write;
    use std::os::windows::{
        ffi::OsStringExt,
        fs::{symlink_dir, symlink_file},
        io::AsHandle,
    };
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use windows_sys::Wdk::Storage::FileSystem::{
        FileAccessInformation, NtQueryInformationFile, FILE_ACCESS_INFORMATION,
    };

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "ck-held-image-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).expect("create test-owned directory");
            Self(fs::canonicalize(path).expect("resolve fixture directory"))
        }

        fn image(&self, parent: &str) -> PathBuf {
            let path = self.0.join(parent).join("chrome.exe");
            fs::create_dir_all(path.parent().unwrap()).expect("create fixture directory");
            fs::write(&path, b"test fixture, not a runnable image")
                .expect("write fixture executable");
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn windows_held_image_blocks_renaming_leaf_and_mutable_ancestors() {
        let fixture = Scratch::new();
        let image = fixture.image(r"install\Application");
        let try_rename = |source: &Path| {
            let renamed = source.with_extension("rename-control");
            fs::rename(source, &renamed).map(|()| {
                fs::rename(&renamed, source).expect("restore test-only rename");
            })
        };
        let application = image.parent().unwrap();
        let install = application.parent().unwrap();
        for path in [&image, application, install, &fixture.0] {
            try_rename(path).expect("unlocked control is renamable");
        }
        let held = HeldExecutable::open(&image).expect("hold image and ancestors");
        for path in [&image, application, install, &fixture.0] {
            assert!(
                try_rename(path).is_err(),
                "renamed while image held: {path:?}"
            );
        }
        drop(held);
        for path in [&image, application, install, &fixture.0] {
            try_rename(path).expect("can rename once the last image handle closes");
        }
    }

    #[test]
    fn windows_walk_refuses_an_open_directory_swapped_before_the_leaf_open() {
        let fixture = Scratch::new();
        let original = fixture.image("checked-parent");
        let replacement = fixture.image("replacement");
        let elsewhere = fixture.0.join("moved-parent");
        let mut swaps = 0;
        let opened = HeldExecutable::walk(&original, |name| {
            if name == "checked-parent" {
                fs::rename(original.parent().unwrap(), &elsewhere)
                    .expect("move still-renamable checked directory");
                fs::rename(replacement.parent().unwrap(), original.parent().unwrap())
                    .expect("replace directory before opening the leaf");
                swaps += 1;
            }
        });
        assert_eq!(swaps, 1);
        assert_eq!(opened.unwrap_err(), OpenExecutableError::UnstablePath);
    }

    #[test]
    fn windows_walk_refuses_an_open_directory_replaced_by_a_junction() {
        let fixture = Scratch::new();
        let original = fixture.image("checked-parent");
        let parent = original.parent().unwrap();
        let elsewhere = fixture.0.join("moved-parent");
        let mut swaps = 0;
        let opened = HeldExecutable::walk(&original, |name| {
            if name == "checked-parent" {
                fs::rename(parent, &elsewhere).expect("move the checked directory");
                crate::junction_fixture::create_test_junction(parent, &elsewhere)
                    .expect("replace the original name with a junction to the same image");
                swaps += 1;
            }
        });
        assert_eq!(swaps, 1);
        assert_eq!(opened.unwrap_err(), OpenExecutableError::UnstablePath);

        let held = HeldExecutable::open(&elsewhere.join("chrome.exe")).unwrap();
        let native_long = held.read_native_image_path().unwrap();
        let native_parent = native_long.rsplitn(3, '\\').nth(2).unwrap();
        let native_junction = format!(r"{native_parent}\checked-parent\chrome.exe");
        assert_eq!(
            held.read_image_on_held_volume(&native_junction)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData,
            "the process-image reader must not follow the junction either"
        );
    }

    fn short_image_alias(image: &Path) -> Option<PathBuf> {
        let dir = image.parent().unwrap();
        let input: Vec<_> = dir.as_os_str().encode_wide().chain([0]).collect();
        let mut wide = [0; 264];
        // The input is NUL-terminated and the output has the specified capacity.
        let len = unsafe { GetShortPathNameW(input.as_ptr(), wide.as_mut_ptr(), wide.len() as u32) }
            as usize;
        assert_ne!(len, 0, "GetShortPathNameW: {}", io::Error::last_os_error());
        assert!(len < wide.len());
        let short = PathBuf::from(OsString::from_wide(&wide[..len]));
        let short_name = short.file_name().unwrap();
        if ordinal_eq_ignore_case(short_name, dir.file_name().unwrap()) {
            crate::path_names::skip_path_fixture(
                "8.3 alias",
                "the temp volume did not assign a short name",
            );
            return None;
        }
        Some(
            dir.parent()
                .unwrap()
                .join(short_name)
                .join(image.file_name().unwrap()),
        )
    }

    #[test]
    fn windows_walk_opens_a_real_short_name() {
        let fixture = Scratch::new();
        let long = fixture.image("Long Chrome Installation Directory");
        let Some(alias) = short_image_alias(&long) else {
            return;
        };
        let held = HeldExecutable::open(&alias).expect("open the image through a real 8.3 alias");
        assert_eq!(Path::new(held.paths().stored()), long);
        assert_eq!(
            crate::file_identity(held.image()).unwrap(),
            crate::file_identity(&File::open(&long).unwrap()).unwrap()
        );

        // A child can report the same alias as an NT path, without a drive letter.
        let native_long = held.read_native_image_path().unwrap();
        let native_parent = native_long.rsplitn(3, '\\').nth(2).unwrap();
        let short_name = alias
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap();
        let native_alias = format!(r"{native_parent}\{short_name}\chrome.exe");
        assert_eq!(
            held.read_image_on_held_volume(&native_alias).unwrap(),
            SpawnedImageReading {
                native_path: native_long,
                identity: crate::file_identity(held.image()).unwrap(),
                parent_identity: held.read_parent_identity().unwrap(),
            }
        );
    }

    #[test]
    fn windows_suspended_child_opened_by_short_name_reports_held_image() {
        use crate::spawn::{LaunchEnvironment, PreparedSpawn};
        use std::num::NonZeroUsize;

        let fixture = Scratch::new();
        let directory = fixture.0.join("Long Child Installation Directory");
        fs::create_dir(&directory).unwrap();
        let long = directory.join("alias-child.exe");
        fs::copy(std::env::current_exe().unwrap(), &long).unwrap();
        let Some(alias) = short_image_alias(&long) else {
            return;
        };
        let held = HeldExecutable::open(&long).unwrap();
        let alias = checked_path_forms(alias.as_os_str()).unwrap();
        let directory = Path::new(held.paths().spawn()).parent().unwrap();
        let pipe = crate::PreparedDevToolsPipe::new().unwrap();
        let environment = LaunchEnvironment::from_source(
            std::env::var_os("SystemRoot").map(|value| ("SystemRoot".into(), value)),
        )
        .unwrap();
        let spawn = PreparedSpawn::new(
            Path::new(alias.spawn()),
            &["--remote-debugging-pipe".into(), pipe.handle_argument()],
            directory,
            environment,
        )
        .unwrap();
        // The copied test executable never runs: the child remains suspended.
        let (child, _write, _read) = spawn
            .spawn(pipe, NonZeroUsize::MIN)
            .expect("start suspended child through its 8.3 alias");
        let process = child.process();
        let reported = process_native_path(process.as_handle());
        let reading = held.read_spawned_image(process.as_handle());
        child.terminate(1).unwrap();
        assert!(child.wait(10_000).unwrap().is_some());

        let canonical = held.read_native_image_path().unwrap();
        let reported = reported.unwrap();
        if ordinal_eq_ignore_case(reported.as_ref(), canonical.as_ref()) {
            eprintln!(
                "Windows reported the long name even though the child was opened by its 8.3 alias"
            );
        } else {
            let reported_parent = reported.rsplit('\\').nth(1).unwrap();
            let alias_parent = Path::new(alias.spawn())
                .parent()
                .unwrap()
                .file_name()
                .unwrap();
            assert!(ordinal_eq_ignore_case(
                reported_parent.as_ref(),
                alias_parent
            ));
        }
        assert_eq!(
            reading.unwrap(),
            SpawnedImageReading {
                native_path: canonical,
                identity: crate::file_identity(held.image()).unwrap(),
                parent_identity: held.read_parent_identity().unwrap(),
            }
        );
    }

    #[test]
    fn windows_walk_refuses_case_sensitive_ancestry_with_hard_linked_image() {
        use windows_sys::Win32::Foundation::{
            ERROR_ACCESS_DENIED, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER,
            ERROR_NOT_SUPPORTED,
        };

        let fixture = Scratch::new();
        let handle = OpenOptions::new()
            .access_mode(FILE_GENERIC_WRITE | FILE_DELETE_CHILD)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&fixture.0)
            .unwrap();
        let flags = FILE_CASE_SENSITIVE_INFO { Flags: 1 }; // FILE_CS_FLAG_CASE_SENSITIVE_DIR
                                                           // Only the empty test directory is changed. The input is a single flags field.
        let ok = unsafe {
            SetFileInformationByHandle(
                handle.as_raw_handle(),
                FileCaseSensitiveInfo,
                (&flags as *const FILE_CASE_SENSITIVE_INFO).cast(),
                size_of::<FILE_CASE_SENSITIVE_INFO>() as u32,
            )
        };
        if ok == 0 {
            let error = io::Error::last_os_error();
            if matches!(
                error.raw_os_error().map(|value| value as u32),
                Some(
                    ERROR_ACCESS_DENIED
                        | ERROR_INVALID_FUNCTION
                        | ERROR_INVALID_PARAMETER
                        | ERROR_NOT_SUPPORTED
                )
            ) {
                crate::path_names::skip_path_fixture(
                    "case-sensitive",
                    &format!("test volume or runner refused the directory flag: {error}"),
                );
                return;
            }
            panic!("setting case-sensitive fixture flag failed: {error}");
        }
        drop(handle);

        let upper = fixture.image("Application");
        let lower = fixture.0.join(r"application\chrome.exe");
        fs::create_dir(lower.parent().unwrap()).expect("create a distinct case-sensitive parent");
        fs::hard_link(&upper, &lower).unwrap();
        let parent_id = |path: &Path| {
            let directory = OpenOptions::new()
                .access_mode(FILE_READ_ATTRIBUTES)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path.parent().unwrap())
                .unwrap();
            crate::file_identity(&directory).unwrap()
        };
        assert_ne!(parent_id(&upper), parent_id(&lower));
        assert_eq!(
            crate::file_identity(&File::open(&upper).unwrap()).unwrap(),
            crate::file_identity(&File::open(&lower).unwrap()).unwrap(),
        );
        for path in [upper, lower] {
            assert_eq!(
                HeldExecutable::open(&path).unwrap_err(),
                OpenExecutableError::UnstablePath
            );
        }
    }

    #[test]
    fn windows_walker_reports_sharing_violation_as_unstable() {
        let fixture = Scratch::new();
        let image = fixture.image("Application");
        let writer = OpenOptions::new()
            .write(true)
            .share_mode(SHARE_ALL)
            .open(&image)
            .unwrap();
        assert_eq!(
            HeldExecutable::open(&image).unwrap_err(),
            OpenExecutableError::UnstablePath
        );
        drop(writer);
        HeldExecutable::open(&image).expect("the same path is stable after the writer closes");
    }

    #[test]
    fn windows_walker_never_follows_directory_or_leaf_reparse_points() {
        let fixture = Scratch::new();
        let image = fixture.image(r"real\Application");
        let real = image.parent().unwrap().parent().unwrap();
        let alias = fixture.0.join("dir-alias");
        let leaf = fixture.0.join("file-alias.exe");
        symlink_dir(real, &alias).expect("create test directory reparse point");
        symlink_file(&image, &leaf).expect("create test file reparse point");
        for path in [alias.join(r"Application\chrome.exe"), leaf] {
            assert_eq!(
                HeldExecutable::open(&path).unwrap_err(),
                OpenExecutableError::ReparsePoint
            );
        }
        let junction = fixture.0.join("junction-alias");
        crate::junction_fixture::create_test_junction(&junction, real)
            .expect("create test directory junction");
        assert_eq!(
            fs::read_dir(junction.join("Application")).unwrap().count(),
            1,
            "the junction resolves by name to the real directory"
        );
        assert_eq!(
            HeldExecutable::open(&junction.join(r"Application\chrome.exe")).unwrap_err(),
            OpenExecutableError::ReparsePoint
        );
        HeldExecutable::open(&image).expect("the actual file is not a reparse point");
    }

    #[test]
    fn windows_held_image_refuses_a_writer_with_a_sharing_violation() {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        let fixture = Scratch::new();
        let image = fixture.image("Application");
        let open_writer = || {
            OpenOptions::new()
                .access_mode(FILE_WRITE_DATA)
                .share_mode(SHARE_ALL)
                .open(&image)
        };
        drop(open_writer().expect("an unheld image can be opened for writing"));
        let held = HeldExecutable::open(&image).expect("hold the image");
        assert_eq!(
            open_writer().unwrap_err().raw_os_error(),
            Some(ERROR_SHARING_VIOLATION),
            "the held image must not share write access"
        );
        drop(held);
        drop(open_writer().expect("writable again once the hold ends"));
    }

    #[test]
    fn windows_path_forms_preserve_exact_unicode() {
        let path = r"C:\Signé\chrome.exe";
        let stored = r"\\?\C:\Signé\chrome.exe";
        for input in [path, stored] {
            let forms = checked_path_forms(OsStr::new(input)).unwrap();
            assert_eq!(forms.stored(), stored);
            assert_eq!(forms.spawn(), path);
        }
    }

    #[test]
    fn windows_path_forms_reject_unc() {
        for input in [
            r"\\remote\share\chrome.exe",
            r"\\?\UNC\remote\share\chrome.exe",
        ] {
            assert_eq!(
                checked_path_forms(OsStr::new(input)).unwrap_err(),
                OpenExecutableError::UnstablePath
            );
        }
    }

    #[test]
    fn windows_path_forms_reject_max_path() {
        let at_limit = format!("C:\\{}", "x".repeat(257));
        assert_eq!(
            checked_path_forms(OsStr::new(&at_limit)).unwrap_err(),
            OpenExecutableError::UnstablePath
        );
    }

    #[test]
    fn windows_path_forms_reject_normalization() {
        for input in [
            r"\\?\C:\dir.\chrome.exe",
            r"\\?\C:\dir\chrome.exe ",
            r"C:\dir\NUL.txt",
            r"C:\dir\..\chrome.exe",
            "C:\\dir\\interior\0nul",
        ] {
            assert_eq!(
                checked_path_forms(OsStr::new(input)).unwrap_err(),
                OpenExecutableError::UnstablePath,
                "{input:?}"
            );
        }
    }

    #[test]
    fn windows_path_forms_reject_invalid_unicode() {
        let invalid = OsString::from_wide(&[b'C'.into(), b':'.into(), b'\\'.into(), 0xd800]);
        assert_eq!(
            checked_path_forms(&invalid).unwrap_err(),
            OpenExecutableError::UnstablePath
        );
    }

    #[test]
    fn windows_process_image_reader_reads_file_id_from_a_retained_handle() {
        // The current-process pseudohandle remains live for the entire test.
        let process = unsafe { BorrowedHandle::borrow_raw(GetCurrentProcess()) };
        let image = std::env::current_exe().unwrap();
        let file = File::open(image).unwrap();
        let reading = read_process_image(process).unwrap();
        assert_eq!(reading.identity, crate::file_identity(&file).unwrap());
        let held_path = final_path(&file, VOLUME_NAME_NT).unwrap();
        assert!(
            ordinal_eq_ignore_case(reading.native_path.as_ref(), held_path.as_ref()),
            "{:?} != {held_path:?}",
            reading.native_path
        );
    }

    #[test]
    #[ignore = "requires CK_WINDOWS_BROWSER_CHROME naming installed native Chrome"]
    fn windows_browser_real_installed_chrome_chain() {
        let path = std::env::var_os("CK_WINDOWS_BROWSER_CHROME")
            .expect("the real-browser phase must name installed Chrome");
        let held = HeldExecutable::open(Path::new(&path)).expect("open installed Chrome");
        held.with_signature_state(|state, provider| {
            let chain = state.chain().expect("provider did not supply its chain");
            let certs =
                chain_certificates(chain).expect("provider did not supply its certificates");
            let mut log = io::stderr().lock();
            writeln!(
                log,
                "Chrome Authenticode: {:?}; provider={provider:#010x}; chain={:#010x}",
                held.paths().stored(),
                chain.TrustStatus.dwErrorStatus
            )
            .unwrap();
            for (index, cert) in certs.iter().enumerate() {
                let info = certificate_info(cert).expect("certificate info");
                let subject = distinguished_name(cert, &info.Subject).expect("subject");
                let issuer = distinguished_name(cert, &info.Issuer).expect("issuer");
                let thumbprint = cert_hash(cert).expect("certificate SHA-256");
                writeln!(
                    log,
                    "Chrome certificate {index}: subject={subject:?}; issuer={issuer:?}; SHA256={}",
                    hex(&thumbprint)
                )
                .unwrap();
            }
            let spki = spki_hash(certs.last().unwrap()).expect("root SPKI SHA-256");
            writeln!(log, "Chrome root SPKI SHA256={}", hex(&spki)).unwrap();
        });
    }

    #[test]
    #[ignore = "requires CK_WINDOWS_BROWSER_CHROME naming installed native Chrome"]
    fn windows_browser_real_machine_root_store_reports_self_signed_g4() {
        assert!(
            std::env::var_os("CK_WINDOWS_BROWSER_CHROME").is_some(),
            "the real-browser phase must name installed Chrome"
        );
        let root: Vec<u16> = "Root".encode_utf16().chain([0]).collect();
        // Open the machine's existing Root store read-only, with no user store or network lookup.
        let handle = unsafe {
            CertOpenStore(
                CERT_STORE_PROV_SYSTEM_W,
                0,
                0,
                CERT_SYSTEM_STORE_LOCAL_MACHINE
                    | CERT_STORE_OPEN_EXISTING_FLAG
                    | CERT_STORE_READONLY_FLAG,
                root.as_ptr().cast(),
            )
        };
        assert!(
            !handle.is_null(),
            "open LocalMachine\\Root: {}",
            io::Error::last_os_error()
        );
        struct Store(HCERTSTORE);
        impl Drop for Store {
            fn drop(&mut self) {
                // This guard owns the open store.
                unsafe { CertCloseStore(self.0, 0) };
            }
        }
        let store = Store(handle);
        let mut last = null_mut();
        let mut roots = Vec::new();
        loop {
            // The store is open. Each enumeration call releases its preceding context.
            last = unsafe { CertEnumCertificatesInStore(store.0, last) };
            // Copy the matching facts inside this iteration, before advancing.
            let Some(cert) = (unsafe { last.as_ref() }) else {
                break;
            };
            if cert_name(cert, c"2.5.4.3").as_deref() != Some("DigiCert Trusted Root G4") {
                continue;
            }
            let info = certificate_info(cert).expect("certificate info");
            let subject = distinguished_name(cert, &info.Subject).expect("subject");
            let issuer = distinguished_name(cert, &info.Issuer).expect("issuer");
            if subject != issuer {
                continue;
            }
            // A self-issued name alone does not establish a self-signed certificate.
            let self_signed = unsafe {
                CryptVerifyCertificateSignatureEx(
                    0,
                    X509_ASN_ENCODING,
                    CRYPT_VERIFY_CERT_SIGN_SUBJECT_CERT,
                    last.cast(),
                    CRYPT_VERIFY_CERT_SIGN_ISSUER_CERT,
                    last.cast(),
                    0,
                    null_mut(),
                )
            } != 0;
            if self_signed {
                roots.push((
                    subject,
                    cert_hash(cert).expect("certificate SHA-256"),
                    spki_hash(cert).expect("root SPKI SHA-256"),
                ));
            }
        }
        assert_eq!(
            roots.len(),
            1,
            "unique self-signed Trusted Root G4: {roots:?}"
        );
        let (subject, der, spki) = &roots[0];
        writeln!(io::stderr().lock(), "LocalMachine\\Root self-signed certificate: subject={subject:?}; DER SHA256={}; SPKI SHA256={}", hex(der), hex(spki)).unwrap();
    }

    #[test]
    fn windows_chrome_handle_has_exact_access() {
        let fixture = Scratch::new();
        let held = HeldExecutable::open(&fixture.image("Application")).expect("open fixture image");
        let mut io = IO_STATUS_BLOCK::default();
        let mut info = FILE_ACCESS_INFORMATION::default();
        // The held file stays open and the buffer matches FileAccessInformation.
        let status = unsafe {
            NtQueryInformationFile(
                held.image().as_raw_handle(),
                &mut io,
                (&mut info as *mut FILE_ACCESS_INFORMATION).cast(),
                size_of::<FILE_ACCESS_INFORMATION>() as u32,
                FileAccessInformation,
            )
        };
        assert_eq!(status, 0);
        assert_eq!(
            info.AccessFlags,
            FILE_READ_DATA | FILE_EXECUTE | FILE_READ_ATTRIBUTES | SYNCHRONIZE
        );
    }

    fn certificate_info(cert: &CERT_CONTEXT) -> Option<&CERT_INFO> {
        // The decoded certificate information belongs to the live context.
        unsafe { cert.pCertInfo.as_ref() }
    }

    fn distinguished_name(cert: &CERT_CONTEXT, blob: &CRYPT_INTEGER_BLOB) -> Option<String> {
        // Query length before providing a buffer for the decoded X.500 name.
        let len = unsafe {
            CertNameToStrW(
                cert.dwCertEncodingType,
                blob,
                CERT_X500_NAME_STR,
                null_mut(),
                0,
            )
        };
        if len <= 1 {
            return None;
        }
        let mut text = vec![0; len as usize];
        // The buffer has the reported size including the terminating NUL.
        let written = unsafe {
            CertNameToStrW(
                cert.dwCertEncodingType,
                blob,
                CERT_X500_NAME_STR,
                text.as_mut_ptr(),
                len,
            )
        };
        read_wide_string(text, written, len)
    }

    fn spki_hash(cert: &CERT_CONTEXT) -> Option<[u8; 32]> {
        let key = &certificate_info(cert)?.SubjectPublicKeyInfo;
        let key = (key as *const CERT_PUBLIC_KEY_INFO).cast();
        let mut len = 0;
        // Encode the key algorithm and key bits together as a DER SubjectPublicKeyInfo.
        let ok = unsafe {
            CryptEncodeObjectEx(
                X509_ASN_ENCODING,
                X509_PUBLIC_KEY_INFO,
                key,
                0,
                null(),
                null_mut(),
                &mut len,
            )
        };
        if ok == 0 || len == 0 {
            return None;
        }
        let mut der = vec![0; len as usize];
        // The key is still live; the buffer has the requested number of bytes.
        let ok = unsafe {
            CryptEncodeObjectEx(
                X509_ASN_ENCODING,
                X509_PUBLIC_KEY_INFO,
                key,
                0,
                null(),
                der.as_mut_ptr().cast(),
                &mut len,
            )
        };
        (ok != 0)
            .then(|| der.get(..len as usize))
            .flatten()
            .and_then(hash_der)
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}
