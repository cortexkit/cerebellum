use super::*;
use std::fs;
use std::os::windows::fs::{symlink_dir, symlink_file, OpenOptionsExt};
use std::sync::atomic::{AtomicU64, Ordering};
use windows_sys::Win32::Security::{
    Authorization::{ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo},
    DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
};

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "ck-profile-fs-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn open_root(path: &Path, create: bool) -> Result<HeldRoot, OpenError> {
    HeldRoot::open_with_alias_reading(path, create, require_matching_path)
}

fn require_matching_path(reading: RootPathReading<'_>) -> Result<(), OpenError> {
    if same_path(reading.requested(), reading.observed()) {
        return Ok(());
    }
    let ids = reading.read_alias_ids()?;
    if !ids.is_empty() && ids.iter().all(|(held, reopened)| held == reopened) {
        Ok(())
    } else {
        Err(OpenError::Unstable)
    }
}

#[test]
fn windows_profile_inspection_reports_only_a_missing_leaf_as_absent() {
    let scratch = Scratch::new();
    let root = open_root(&scratch.0, false).unwrap();
    let target = Path::new("profiles/profile");
    assert!(root.inspect_profile_if_present(target).is_err());

    let parent = scratch.0.join("profiles");
    fs::create_dir(&parent).unwrap();
    assert!(root.inspect_profile_if_present(target).unwrap().is_none());

    let leaf = scratch.0.join(target);
    symlink_dir(parent.join("absent"), &leaf).unwrap();
    assert!(matches!(
        root.inspect_profile_if_present(target),
        Err(OpenError::ReparsePoint)
    ));
    fs::remove_dir(&leaf).unwrap();
    fs::create_dir(&leaf).unwrap();
    assert!(root.inspect_profile_if_present(target).unwrap().is_some());
}

#[test]
fn windows_bounded_reader_never_follows_file_or_directory_links() {
    let scratch = Scratch::new();
    let root = scratch.0.canonicalize().unwrap();
    let original = root.join("original");
    fs::create_dir(&original).unwrap();
    let file = original.join("file");
    fs::write(&file, b"1234").unwrap();
    assert_eq!(read_bounded_no_follow(&file, 4).unwrap(), b"1234");
    assert_eq!(
        read_bounded_no_follow(&file, 3).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        read_bounded_no_follow(&root.join("absent/file"), 4)
            .unwrap_err()
            .kind(),
        io::ErrorKind::NotFound
    );

    let file_link = root.join("file-link");
    symlink_file(&file, &file_link).unwrap();
    assert!(read_bounded_no_follow(&file_link, 4).is_err());
    let dir_link = root.join("dir-link");
    symlink_dir(&original, &dir_link).unwrap();
    assert!(read_bounded_no_follow(&dir_link.join("file"), 4).is_err());
}

fn security_text(path: &Path) -> String {
    let file = fs::OpenOptions::new()
        .access_mode(READ_CONTROL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .unwrap();
    let flags = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let mut descriptor = null_mut();
    // GetSecurityInfo allocates a descriptor and the converter allocates its text.
    win32_result(unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            flags,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        )
    })
    .unwrap();
    descriptor_text(&Descriptor(descriptor))
}

fn descriptor_text(descriptor: &Descriptor) -> String {
    let flags = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let mut text = null_mut();
    let mut count = 0;
    assert_ne!(
        unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor.0,
                SDDL_REVISION_1,
                flags,
                &mut text,
                &mut count,
            )
        },
        0
    );
    unsafe {
        let units = std::slice::from_raw_parts(text, count as usize);
        let value = String::from_utf16(units.strip_suffix(&[0]).unwrap_or(units)).unwrap();
        LocalFree(text.cast());
        value
    }
}

fn assert_private(path: &Path) {
    let text = security_text(path);
    let (owner, dacl) = text.split_once("D:").unwrap();
    assert!(dacl.starts_with('P'), "{dacl}");
    let aces: Vec<_> = dacl.split('(').skip(1).collect();
    assert_eq!(aces.len(), 2, "{dacl}");
    let sid = current_process_token_user_sid().unwrap();
    let required =
        Descriptor::new(&format!("O:{sid}D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)")).unwrap();
    let required = descriptor_text(&required);
    assert_eq!(owner, required.split_once("D:").unwrap().0);
    assert_eq!(aces, required.split('(').skip(1).collect::<Vec<_>>());
}

#[test]
fn windows_profile_creation_returns_the_held_private_directory() {
    let scratch = Scratch::new();
    let root_path = scratch.0.join("new").join("browser");
    let root = open_root(&root_path, true).unwrap();
    assert_private(&scratch.0.join("new"));
    assert_private(&root_path);
    let broad = Descriptor::new("D:P(A;OICI;FA;;;WD)").unwrap();
    let root_security = fs::OpenOptions::new()
        .access_mode(HELD_ACCESS)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(&root_path)
        .unwrap();
    broad.apply_dacl(&root_security).unwrap();
    let name = Path::new("profiles").join("profile");
    let by_name = root_path.join(&name);
    let moved = root_path.join("replacement");
    let profile = root
        .profile(&name, true, HELD_ACCESS, || {
            assert!(
                fs::rename(&by_name, &moved).is_err(),
                "the creation handle must prevent a swap before the pin is read"
            );
            assert_private(by_name.parent().unwrap());
            assert_private(&by_name);
        })
        .unwrap();
    let without_delete_share = fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE_HELD)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(profile.path())
        .unwrap();
    drop(without_delete_share);
    let path = profile.path().to_owned();
    drop(profile);
    fs::rename(&path, &moved).unwrap();
}

#[test]
fn windows_profile_adopts_modify_only_inheritance_and_sets_owner() {
    let scratch = Scratch::new();
    let root = open_root(&scratch.0, false).unwrap();
    let sid = current_process_token_user_sid().unwrap();
    let parent = fs::OpenOptions::new()
        .access_mode(HELD_ACCESS)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(&scratch.0)
        .unwrap();
    let modify = Descriptor::new(&format!("D:P(A;OICI;0x1301bf;;;{sid})(A;OICI;FA;;;SY)")).unwrap();
    modify.apply_dacl(&parent).unwrap();
    let path = scratch.0.join("inherited");
    fs::create_dir(&path).unwrap();
    assert!(
        security_text(&path).contains("ID;"),
        "fixture must use inherited ACEs"
    );
    if sid != "S-1-5-18" {
        assert!(fs::OpenOptions::new()
            .access_mode(WRITE_OWNER)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&path)
            .is_err());
    }
    let profile = root.open_profile(Path::new("inherited")).unwrap();
    let expected = profile.identity();
    assert_eq!(profile.read_identity().unwrap(), expected);
    assert_eq!(
        path_order(
            profile.path().to_str().unwrap(),
            &profile.read_final_path().unwrap()
        ),
        Some(std::cmp::Ordering::Equal)
    );
    let owner = profile.apply_private_dacl(&root).unwrap();
    assert_eq!(owner.read_identity().unwrap(), expected);
    owner.set_private_owner().unwrap();
    assert_private(&path);
}

#[test]
fn windows_profile_opens_the_environment_temp_root() {
    let scratch = Scratch::new();
    let requested = &scratch.0;
    let error = match open_root(requested, false) {
        Ok(held) => {
            drop(held);
            return;
        }
        Err(error) => error,
    };
    let long = read_long_path(requested.to_str().unwrap());
    let final_name = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(requested)
        .and_then(|file| final_path(&file));
    panic!(
        "temp root refused: {error:?}; requested: {requested:?}; \
         GetLongPathNameW: {long:?}; GetFinalPathNameByHandleW: {final_name:?}"
    );
}

#[test]
fn windows_profile_alias_reading_does_not_follow_a_junction_to_the_held_root() {
    let scratch = Scratch::new();
    let directory = scratch.0.join("long profile root");
    fs::create_dir(&directory).unwrap();
    let held = open_root(&directory, false).unwrap();
    let alias = directory.with_file_name("junction");
    crate::junction_fixture::create_test_junction(&alias, &directory).unwrap();
    let requested = checked_path_forms(alias.as_os_str()).unwrap();
    let reading = RootPathReading {
        requested: requested.stored(),
        observed: held.path().to_str().unwrap(),
        chain: &held.chain,
    };
    assert!(matches!(
        reading.read_alias_ids(),
        Err(OpenError::ReparsePoint)
    ));
}

#[test]
fn windows_profile_opens_a_short_name_root() {
    let scratch = Scratch::new();
    let path = scratch.0.join("long browser profile root");
    fs::create_dir(&path).unwrap();
    let input = wide_z(path.as_os_str()).unwrap();
    let mut wide = [0; 264];
    let len =
        unsafe { GetShortPathNameW(input.as_ptr(), wide.as_mut_ptr(), wide.len() as u32) } as usize;
    assert_ne!(len, 0, "GetShortPathNameW: {}", io::Error::last_os_error());
    assert!(len < wide.len());
    let short = PathBuf::from(String::from_utf16(&wide[..len]).unwrap());
    if same_path(
        short.file_name().unwrap().to_str().unwrap(),
        path.file_name().unwrap().to_str().unwrap(),
    ) {
        crate::path_names::skip_path_fixture(
            "8.3 alias",
            "the temp volume did not assign a short name",
        );
        return;
    }
    let held = open_root(&short, false).expect("open the existing directory by its short name");
    assert_eq!(held.path(), fs::canonicalize(&path).unwrap());
    let security_root =
        HeldRoot::open_for_security_read_with_alias_reading(&short, false, require_matching_path)
            .expect("open the short-name directory with READ_CONTROL");
    assert_eq!(security_root.path(), held.path());
    assert_eq!(
        security_root.owner_and_dacl().unwrap(),
        security_text(&path).trim_end_matches('\0')
    );
    let held = open_root(&short.join("new").join("browser"), true)
        .expect("create a directory below a short-name ancestor");
    assert_eq!(
        held.path(),
        fs::canonicalize(path.join("new").join("browser")).unwrap()
    );
}

#[test]
fn windows_profile_rejects_a_reparse_ancestor_before_creating_anything() {
    let scratch = Scratch::new();
    let actual = scratch.0.join("actual");
    fs::create_dir(&actual).unwrap();
    let before = security_text(&actual);
    let alias = scratch.0.join("alias");
    symlink_dir(&actual, &alias).unwrap();
    assert!(matches!(
        open_root(&alias.join("new").join("browser"), true),
        Err(OpenError::ReparsePoint)
    ));
    assert_eq!(fs::read_dir(&actual).unwrap().count(), 0);
    assert_eq!(security_text(&actual), before);
    assert!(matches!(
        open_root(Path::new(r"\\server\share\profile"), true),
        Err(OpenError::UnsupportedVolume)
    ));
}

#[test]
fn windows_profile_handoff_does_not_dispose_a_replacement() {
    let scratch = Scratch::new();
    let root = open_root(&scratch.0, false).unwrap();
    let profile = root.create_profile(Path::new("live")).unwrap();
    let path = profile.path().to_owned();
    let original = scratch.0.join("original");
    assert!(fs::rename(&path, &original).is_err());
    let expected = profile.identity();
    assert_eq!(profile.read_identity().unwrap(), expected);
    let result = profile.remove_tree_with_hooks(
        &root,
        || {},
        || {
            fs::rename(&path, &original).unwrap();
            fs::create_dir(&path).unwrap();
        },
        |observed| {
            if observed != expected {
                return Err(OpenError::Unstable);
            }
            Ok(())
        },
    );
    assert!(matches!(result, Err(OpenError::Unstable)));
    assert!(
        path.is_dir() && original.is_dir(),
        "both objects must survive the mismatch"
    );
}

#[test]
fn windows_profile_cleanup_unlinks_a_junction_without_following_it() {
    let scratch = Scratch::new();
    let root = open_root(&scratch.0, false).unwrap();
    let outside = scratch.0.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("marker"), b"external").unwrap();
    let profile = root.create_profile(Path::new("profile")).unwrap();
    let path = profile.path().to_owned();
    fs::create_dir(path.join("nested")).unwrap();
    fs::write(path.join("nested").join("ordinary"), b"inside").unwrap();
    let link = path.join("link");
    fs::create_dir(&link).unwrap();
    let expected = profile.identity();
    assert_eq!(profile.read_identity().unwrap(), expected);
    profile
        .remove_tree_with_hooks(
            &root,
            || {
                fs::remove_dir(&link).unwrap();
                fs::create_dir(&link).unwrap();
                set_junction(&link, &outside);
            },
            || {},
            |observed| {
                assert_eq!(observed, expected);
                Ok(())
            },
        )
        .unwrap();
    assert!(!path.exists());
    assert_eq!(fs::read(outside.join("marker")).unwrap(), b"external");
}

fn set_junction(link: &Path, target: &Path) {
    use windows_sys::Win32::System::IO::DeviceIoControl;
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00a4;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xa000_0003;
    let target = fs::canonicalize(target).unwrap();
    let paths = checked_path_forms(target.as_os_str()).unwrap();
    let substitute: Vec<_> = format!(r"\??\{}", paths.spawn()).encode_utf16().collect();
    let print: Vec<_> = paths.spawn().encode_utf16().collect();
    let mut packet = Vec::new();
    packet.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    let fields = [
        (8 + 2 * (substitute.len() + 1 + print.len() + 1)) as u16,
        0,
        0,
        (2 * substitute.len()) as u16,
        (2 * (substitute.len() + 1)) as u16,
        (2 * print.len()) as u16,
    ];
    for field in fields
        .into_iter()
        .chain(substitute)
        .chain([0])
        .chain(print)
        .chain([0])
    {
        packet.extend_from_slice(&field.to_le_bytes());
    }
    let handle = fs::OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(link)
        .unwrap();
    let mut returned = 0;
    // The test owns this empty directory, and the packet contains both paths.
    let ok = unsafe {
        DeviceIoControl(
            handle.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            packet.as_ptr().cast(),
            packet.len() as u32,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        )
    };
    assert_ne!(ok, 0, "{}", io::Error::last_os_error());
}

#[test]
fn windows_profile_volume_policy_rejects_fat_and_remote_ntfs() {
    let supported =
        |flags, name: &str| supported_volume(flags, &name.encode_utf16().collect::<Vec<_>>());
    assert!(supported(0, "NTFS"));
    assert!(supported(0, "ReFS"));
    assert!(!supported(0, "FAT32"));
    assert!(!supported(0x10, "NTFS")); // FILE_REMOTE_DEVICE
}

#[test]
fn windows_profile_handle_has_exact_access() {
    use windows_sys::Wdk::Storage::FileSystem::{
        FileAccessInformation, NtQueryInformationFile, FILE_ACCESS_INFORMATION,
    };
    let scratch = Scratch::new();
    let root = open_root(&scratch.0, false).unwrap();
    let profile = root.create_profile(Path::new("profile")).unwrap();
    let mut io = IO_STATUS_BLOCK::default();
    let mut info = FILE_ACCESS_INFORMATION::default();
    // The held directory and the FileAccessInformation output are live.
    let status = unsafe {
        NtQueryInformationFile(
            profile.file.as_raw_handle(),
            &mut io,
            (&mut info as *mut FILE_ACCESS_INFORMATION).cast(),
            size_of_val(&info) as u32,
            FileAccessInformation,
        )
    };
    assert_eq!(status, 0);
    assert_eq!(
        info.AccessFlags,
        FILE_LIST_DIRECTORY
            | FILE_TRAVERSE
            | FILE_READ_ATTRIBUTES
            | READ_CONTROL
            | WRITE_DAC
            | SYNCHRONIZE
    );
    assert_eq!(
        info.AccessFlags & (DELETE | FILE_WRITE_DATA | FILE_ADD_FILE | FILE_WRITE_ATTRIBUTES),
        0
    );
}

/// A virus scanner opens a file that was just written and lets go of it a moment later.
#[test]
fn a_rename_waits_for_a_program_that_holds_the_file_for_a_moment() {
    let scratch = Scratch::new();
    let (new, saved) = (scratch.0.join("new"), scratch.0.join("saved"));
    let hold = |path: &Path| {
        fs::OpenOptions::new()
            .read(true)
            .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ)
            .open(path)
            .unwrap()
    };
    for held in [&new, &saved] {
        fs::write(&new, b"new").unwrap();
        fs::write(&saved, b"old").unwrap();
        let scanner = hold(held);
        // Held for good: refused, and nothing replaced.
        assert!(rename_write_through(&new, &saved, true).is_err());
        assert_eq!(fs::read(&saved).unwrap(), b"old");

        // The first try is refused as above; the scanner lets go while the rename waits.
        let mut scanner = Some(scanner);
        let mut tries = 0;
        retry_while_held(|| {
            tries += 1;
            let result = move_once(&new, &saved);
            drop(scanner.take());
            result
        })
        .unwrap();
        assert_eq!(tries, 2);
        assert_eq!(fs::read(&saved).unwrap(), b"new");
    }

    // Any other refusal comes back at once.
    let mut tries = 0;
    let missing = retry_while_held(|| {
        tries += 1;
        move_once(&new, &saved)
    });
    assert_eq!(
        (missing.unwrap_err().kind(), tries),
        (io::ErrorKind::NotFound, 1)
    );
}

fn move_once(source: &Path, target: &Path) -> io::Result<()> {
    let [source, target] = [source, target].map(|path| wide_z(path.as_os_str()).unwrap());
    move_file(
        &source,
        &target,
        MOVEFILE_WRITE_THROUGH | MOVEFILE_REPLACE_EXISTING,
    )
}
