//! Read a profile directory's entries and replace one file in it, never
//! following a reparse point.

use super::*;
use std::ffi::OsString;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use windows_sys::Wdk::Storage::FileSystem::{
    FileRenameInformation, NtSetInformationFile, FILE_RENAME_INFORMATION,
};

const ENTRY_ACCESS: u32 = FILE_READ_ATTRIBUTES | SYNCHRONIZE;
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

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
        .and_then(|()| rename_into(&file, held.file(), name));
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

fn rename_into(file: &File, directory: &File, name: &OsStr) -> io::Result<()> {
    // Call the NT service, not SetFileInformationByHandle(FileRenameInfo):
    // that Win32 wrapper accepts only a full destination path and fails with
    // ERROR_INVALID_PARAMETER when RootDirectory is set. The kernel's
    // FileRenameInformation resolves a relative name inside RootDirectory,
    // which is what keeps the rename inside the held directory.
    let wide: Vec<u16> = name.encode_wide().collect();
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
        (*info).Anonymous.ReplaceIfExists = true;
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
