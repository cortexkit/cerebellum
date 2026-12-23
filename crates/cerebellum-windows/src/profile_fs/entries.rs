//! Read a profile directory's entries and replace one file in it, never
//! following a reparse point.

use super::*;
use std::ffi::OsString;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use windows_sys::Wdk::Storage::FileSystem::{
    FileRenameInformation, NtSetInformationFile, FILE_OPEN_IF, FILE_RENAME_INFORMATION,
};
use windows_sys::Win32::Security::Cryptography::{
    BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
};

const ENTRY_ACCESS: u32 = FILE_READ_ATTRIBUTES | SYNCHRONIZE;
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

fn private_file_descriptor() -> io::Result<Descriptor> {
    let user = current_process_token_user_sid()?;
    Descriptor::new(&format!("O:{user}D:P(A;;FA;;;{user})(A;;FA;;;SY)"))
}

/// Render the private file creation descriptor as a Windows security reading.
pub fn private_file_security() -> io::Result<String> {
    private_file_descriptor()?.owner_and_dacl()
}

/// An append handle with security and link-count readings for that same file.
pub struct AppendHandle(File);

impl AppendHandle {
    pub fn file(&self) -> &File {
        &self.0
    }

    pub fn link_count(&self) -> io::Result<u32> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // The output pointer is to a live, correctly sized structure.
        if unsafe { GetFileInformationByHandle(self.0.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info.nNumberOfLinks)
    }

    pub fn owner_sid(&self) -> io::Result<String> {
        owner_sid(&self.0)
    }

    pub fn owner_and_dacl(&self) -> io::Result<String> {
        owner_and_dacl(&self.0)
    }
}

/// A synced file held open in its destination directory until publication.
pub struct StagedFile<'a> {
    file: File,
    directory: &'a File,
    name: &'a OsStr,
    published: bool,
}

impl StagedFile<'_> {
    pub fn owner_sid(&self) -> io::Result<String> {
        owner_sid(&self.file)
    }

    pub fn owner_and_dacl(&self) -> io::Result<String> {
        owner_and_dacl(&self.file)
    }

    pub fn publish(mut self) -> io::Result<()> {
        rename_into(&self.file, self.directory, self.name, true)?;
        self.published = true;
        Ok(())
    }
}

impl Drop for StagedFile<'_> {
    fn drop(&mut self) {
        if !self.published {
            let _ = dispose(&self.file);
        }
    }
}

impl HeldRoot {
    /// Hold a directory and every ancestor without following any reparse point.
    pub fn open_for_entry_access(path: &Path, create_missing: bool) -> Result<Self, OpenError> {
        open_directory(path, create_missing, WALK_ACCESS | FILE_LIST_DIRECTORY)
    }

    pub fn entry_readings(&self) -> io::Result<Vec<DirectoryEntryReading>> {
        directory_entry_readings(self.file())
    }

    /// Read one ordinary file relative to this directory, without following links.
    pub fn read_bounded_file(&self, name: &OsStr, limit: u64) -> io::Result<Vec<u8>> {
        let file = open_relative(
            self.file(),
            name,
            FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            // Let a writer replace the name, but not modify the opened file.
            FILE_SHARE_READ | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE,
            None,
        )?;
        if attributes(&file)? & FILE_ATTRIBUTE_REPARSE_POINT != 0 || file.metadata()?.len() > limit
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut bytes = Vec::new();
        file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(bytes)
    }

    fn open_for_delete(&self, name: &OsStr) -> io::Result<File> {
        open_relative(
            self.file(),
            name,
            DELETE | SYNCHRONIZE,
            SHARE_ALL,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE,
            None,
        )
    }

    /// Remove the named file itself, not the target of a link.
    pub fn remove_file_no_follow(&self, name: &OsStr) -> io::Result<()> {
        dispose(&self.open_for_delete(name)?)
    }

    /// Rename within this directory, moving a link itself rather than its target.
    pub fn rename_file_no_follow(&self, name: &OsStr, target: &OsStr) -> io::Result<()> {
        rename_into(&self.open_for_delete(name)?, self.file(), target, true)
    }

    /// Open an ordinary file for appending without following links. An absent
    /// file is created private; opening an existing file does not change it.
    pub fn append_file_no_follow(&self, name: &OsStr) -> io::Result<AppendHandle> {
        let file = open_relative(
            self.file(),
            name,
            (FILE_GENERIC_WRITE & !FILE_WRITE_DATA) | READ_CONTROL | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ,
            FILE_OPEN_IF,
            FILE_NON_DIRECTORY_FILE,
            Some(&private_file_descriptor()?),
        )?;
        if attributes(&file)? & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(AppendHandle(file))
    }

    /// Exclusively create and sync a private file for later handle-relative
    /// publication. A stale temporary name cannot supply the file or its DACL.
    pub fn stage_private_file<'a>(
        &'a self,
        name: &'a OsStr,
        bytes: &[u8],
    ) -> io::Result<StagedFile<'a>> {
        let directory = self.file();
        let descriptor = private_file_descriptor()?;
        let create = || {
            open_relative(
                directory,
                &private_temporary_name(name)?,
                FILE_GENERIC_WRITE | DELETE | READ_CONTROL,
                0,
                FILE_CREATE,
                FILE_NON_DIRECTORY_FILE,
                Some(&descriptor),
            )
        };
        let mut result = create();
        for _ in 0..3 {
            if !matches!(&result, Err(error) if error.kind() == io::ErrorKind::AlreadyExists) {
                break;
            }
            result = create();
        }
        let mut staged = StagedFile {
            file: result?,
            directory,
            name,
            published: false,
        };
        staged.file.write_all(bytes)?;
        staged.file.sync_all()?;
        Ok(staged)
    }
}

/// One entry directly inside a directory, with the attributes of the entry
/// itself rather than any target of a symbolic link or junction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryEntryReading {
    pub name: OsString,
    pub attributes: u32,
}

impl DirectoryEntryReading {
    pub fn is_directory(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_DIRECTORY != 0
    }

    pub fn is_reparse_point(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
}

/// Walk to `directory` without following a reparse point in any component,
/// then read the attributes of every entry directly inside it.
pub fn read_directory_entries(directory: &Path) -> Result<Vec<DirectoryEntryReading>, OpenError> {
    let held = open_directory(directory, false, WALK_ACCESS | FILE_LIST_DIRECTORY)?;
    let mut readings = Vec::new();
    for name in directory_entries(held.file())? {
        let entry = open_relative(
            held.file(),
            &name,
            ENTRY_ACCESS,
            SHARE_ALL,
            FILE_OPEN,
            0,
            None,
        )?;
        readings.push(DirectoryEntryReading {
            attributes: attributes(&entry)?,
            name,
        });
    }
    Ok(readings)
}

/// Replace the file `name` inside `directory` with `bytes`.
///
/// The bytes go to a new temporary file in the same directory, which is
/// flushed and then renamed over `name` through the held directory handle, so
/// a reader sees either the old file or the complete new one. The rename
/// replaces a link at `name` rather than writing through it. With
/// `create_missing`, missing directories on the way are created with the
/// private profile access-control list.
pub fn replace_file_no_follow(
    directory: &Path,
    name: &OsStr,
    bytes: &[u8],
    create_missing: bool,
) -> Result<(), OpenError> {
    let held = open_directory(directory, create_missing, WALK_ACCESS)?;
    let temporary = temporary_name(name);
    let mut file = open_relative(
        held.file(),
        &temporary,
        FILE_GENERIC_WRITE | DELETE,
        0,
        FILE_CREATE,
        FILE_NON_DIRECTORY_FILE,
        None,
    )?;
    let result = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| rename_into(&file, held.file(), name, true));
    if result.is_err() {
        let _ = dispose(&file);
    }
    Ok(result?)
}

fn open_directory(path: &Path, create_missing: bool, access: u32) -> Result<HeldRoot, OpenError> {
    HeldRoot::open_with_leaf_access(
        path,
        create_missing,
        |expected, actual| {
            same_path(expected, actual)
                .then_some(())
                .ok_or(OpenError::Unstable)
        },
        access,
    )
}

fn temporary_name(name: &OsStr) -> OsString {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut temporary = OsString::from(".");
    temporary.push(name);
    temporary.push(format!(
        ".ck-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, AtomicOrdering::Relaxed)
    ));
    temporary
}

fn private_temporary_name(name: &OsStr) -> io::Result<OsString> {
    let mut nonce = [0; 16];
    // The system RNG needs no provider handle and writes 16 bytes to the buffer.
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            nonce.as_mut_ptr(),
            16,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(io::Error::other(format!(
            "temporary file name RNG: {status:#x}"
        )));
    }
    let mut temporary = OsString::from(".");
    temporary.push(name);
    temporary.push(format!(".ck-{:032x}.tmp", u128::from_ne_bytes(nonce)));
    Ok(temporary)
}

pub(super) fn rename_into(
    file: &File,
    directory: &File,
    name: &OsStr,
    replace: bool,
) -> io::Result<()> {
    // Call the NT service, not SetFileInformationByHandle(FileRenameInfo):
    // that Win32 wrapper accepts only a full destination path and fails with
    // ERROR_INVALID_PARAMETER when RootDirectory is set. The kernel's
    // FileRenameInformation resolves a relative name inside RootDirectory,
    // which is what keeps the rename inside the held directory.
    let wide: Vec<u16> = name.encode_wide().collect();
    if wide.is_empty()
        || name == "."
        || name == ".."
        || wide
            .iter()
            .any(|unit| matches!(unit, 0 | 0x2f | 0x3a | 0x5c))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let name_bytes = size_of_val(wide.as_slice());
    // The I/O manager refuses a length below the fixed structure size, even
    // for a name short enough to fit in its padding.
    let size = (std::mem::offset_of!(FILE_RENAME_INFORMATION, FileName) + name_bytes)
        .max(size_of::<FILE_RENAME_INFORMATION>());
    // The structure ends in a variable-length name; a zeroed u64 buffer gives
    // it the structure's alignment and room for the whole name.
    let mut buffer = vec![0_u64; size.div_ceil(size_of::<u64>())];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
    // The buffer is large enough for the header and the name copied after it.
    unsafe {
        (*info).Anonymous.ReplaceIfExists = replace;
        (*info).RootDirectory = directory.as_raw_handle();
        (*info).FileNameLength =
            u32::try_from(name_bytes).map_err(|_| io::ErrorKind::InvalidInput)?;
        std::ptr::copy_nonoverlapping(
            wide.as_ptr(),
            std::ptr::addr_of_mut!((*info).FileName).cast::<u16>(),
            wide.len(),
        );
    }
    let mut status = IO_STATUS_BLOCK::default();
    // The file handle has DELETE access, and the directory handle stays open
    // for the call, so the new name is resolved inside that exact directory.
    let result = unsafe {
        NtSetInformationFile(
            file.as_raw_handle(),
            &mut status,
            info.cast::<c_void>(),
            u32::try_from(size).map_err(|_| io::ErrorKind::InvalidInput)?,
            FileRenameInformation,
        )
    };
    if result < 0 {
        // Translate the NTSTATUS, not the thread's unrelated Win32 last error.
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(result) } as i32,
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::windows::fs::{symlink_dir, symlink_file};

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "ck-profile-entries-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, AtomicOrdering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            // The no-follow walk compares long final names, so use one here.
            Self(fs::canonicalize(path).unwrap())
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn windows_profile_entry_readings_report_symbolic_links_and_junctions_themselves() {
        let scratch = Scratch::new();
        let profile = scratch.0.join("profile");
        let elsewhere = scratch.0.join("elsewhere");
        fs::create_dir_all(profile.join("Default")).unwrap();
        fs::create_dir(&elsewhere).unwrap();
        fs::write(profile.join("Local State"), b"{}").unwrap();
        fs::write(elsewhere.join("Cookies"), b"").unwrap();
        symlink_dir(&elsewhere, profile.join("dir-link")).unwrap();
        symlink_file(elsewhere.join("Cookies"), profile.join("file-link")).unwrap();
        crate::junction_fixture::create_test_junction(&profile.join("junction"), &elsewhere)
            .unwrap();
        let mut readings: Vec<_> = read_directory_entries(&profile)
            .unwrap()
            .into_iter()
            .map(|entry| {
                let reparse = entry.is_reparse_point();
                (entry.name.into_string().unwrap(), reparse)
            })
            .collect();
        readings.sort();
        assert_eq!(
            readings,
            [
                ("Default".to_owned(), false),
                ("Local State".to_owned(), false),
                ("dir-link".to_owned(), true),
                ("file-link".to_owned(), true),
                ("junction".to_owned(), true),
            ]
        );
    }

    #[test]
    fn windows_profile_entry_reader_never_walks_through_a_junction() {
        let scratch = Scratch::new();
        let real = scratch.0.join("real");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("Preferences"), b"{}").unwrap();
        let junction = scratch.0.join("Default");
        crate::junction_fixture::create_test_junction(&junction, &real).unwrap();
        assert!(matches!(
            read_directory_entries(&junction),
            Err(OpenError::ReparsePoint)
        ));
        assert!(matches!(
            replace_file_no_follow(&junction, OsStr::new("Preferences"), b"[]", false),
            Err(OpenError::ReparsePoint)
        ));
        assert_eq!(fs::read(real.join("Preferences")).unwrap(), b"{}");
    }

    #[test]
    fn windows_profile_file_replacement_replaces_a_link_not_its_target() {
        let scratch = Scratch::new();
        let directory = scratch.0.join("Default");
        let target = scratch.0.join("target");
        fs::create_dir(&directory).unwrap();
        fs::write(&target, b"original").unwrap();
        symlink_file(&target, directory.join("Preferences")).unwrap();
        replace_file_no_follow(&directory, OsStr::new("Preferences"), b"replaced", false).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"original");
        let written = directory.join("Preferences");
        assert!(!fs::symlink_metadata(&written).unwrap().is_symlink());
        assert_eq!(fs::read(&written).unwrap(), b"replaced");
        assert_eq!(
            fs::read_dir(&directory).unwrap().count(),
            1,
            "no temporary file is left"
        );
    }

    #[test]
    fn windows_profile_file_replacement_creates_a_missing_directory_only_when_asked() {
        let scratch = Scratch::new();
        let directory = scratch.0.join("Default");
        assert!(matches!(
            replace_file_no_follow(&directory, OsStr::new("Preferences"), b"{}", false),
            Err(OpenError::Io(error)) if error.kind() == io::ErrorKind::NotFound
        ));
        replace_file_no_follow(&directory, OsStr::new("Preferences"), b"{}", true).unwrap();
        assert_eq!(fs::read(directory.join("Preferences")).unwrap(), b"{}");
    }
}
