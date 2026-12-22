//! Owner-only filesystem primitives for durable private state.
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;

pub mod permission_file;

/// Flush changes to the directory's entries, including a same-directory rename.
#[cfg(not(windows))]
pub fn sync_directory(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

/// Establish a private directory before the first durable write into it.
///
/// Only directories this call finds missing are flushed: each new directory
/// and the existing parent that received the first new entry. When the whole
/// path already exists nothing is synced, so routine opens at startup pay no
/// directory flush (on macOS each one is a full drive-cache flush, tens of
/// milliseconds). The residual risk: if a process crashed after creating a
/// directory but before flushing its parent, a later call finds the directory
/// present and does not flush it, so a power loss before any other write
/// flushes that parent could still lose the entry.
#[cfg(not(windows))]
pub fn create_dir_all_durable(path: &Path) -> io::Result<()> {
    create_dir_all_and_sync(path, |directory| {
        #[cfg(any(test, feature = "test-support"))]
        if durable_directory_test::sync_fails(directory) {
            return Err(io::Error::other("injected directory sync failure"));
        }
        sync_directory(directory)
    })
}

#[cfg(all(not(windows), any(test, feature = "test-support")))]
pub mod durable_directory_test {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    thread_local! {
        static FAIL_SYNC: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    pub(super) fn sync_fails(path: &Path) -> bool {
        FAIL_SYNC.with(|failure| failure.borrow().as_deref() == Some(path))
    }

    /// Fail directory creation's sync of `path` on this thread while `run` executes.
    pub fn with_failed_sync<T>(path: &Path, run: impl FnOnce() -> T) -> T {
        struct Restore(Option<PathBuf>);
        impl Drop for Restore {
            fn drop(&mut self) {
                FAIL_SYNC.with(|failure| failure.replace(self.0.take()));
            }
        }
        let _restore = Restore(FAIL_SYNC.with(|failure| failure.replace(Some(path.into()))));
        run()
    }
}

#[cfg(not(windows))]
fn create_dir_all_and_sync(
    path: &Path,
    mut sync: impl FnMut(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let mut missing = Vec::new();
    let mut ancestor = path;
    let existing = loop {
        if ancestor.as_os_str().is_empty() {
            ancestor = Path::new(".");
        }
        match fs::metadata(ancestor) {
            Ok(metadata) if metadata.is_dir() => break ancestor,
            Ok(_) => return Err(io::Error::from(io::ErrorKind::NotADirectory)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                missing.push(ancestor);
                ancestor = ancestor.parent().ok_or(error)?;
            }
            Err(error) => return Err(error),
        }
    };
    if missing.is_empty() {
        return Ok(());
    }

    let mut created = Vec::new();
    let result = (|| {
        for &directory in missing.iter().rev() {
            match create_private_directory(directory) {
                Ok(()) => created.push(directory),
                Err(error)
                    if error.kind() == io::ErrorKind::AlreadyExists && directory.is_dir() => {}
                Err(error) => return Err(error),
            }
        }
        // Flush the new entries bottom-up, including the first existing
        // parent. Higher ancestors have no entries changed by this creation.
        for directory in missing.into_iter().chain([existing]) {
            sync(directory)?;
        }
        Ok(())
    })();
    if result.is_err() {
        // A retry must not mistake an unsynced directory for an existing
        // parent. Remove only empty directories created by this attempt.
        for directory in created.into_iter().rev() {
            let _ = fs::remove_dir(directory);
        }
    }
    result
}

#[cfg(not(windows))]
fn create_private_directory(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

#[cfg(unix)]
pub fn create_dir_all(path: &Path) -> io::Result<()> {
    let mut current = std::path::PathBuf::new();
    for component in path.components() {
        current.push(component);
        if current.exists() {
            if current.is_dir() {
                continue;
            }
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "an existing path component is not a directory",
            ));
        }
        match create_private_directory(&current) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && current.is_dir() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Create missing directories with access for the current user only. An existing
/// `path` loses every grant to another account, stops inheriting from its
/// parent and belongs to the user, but keeps its deny entries and the user's own
/// grants, so its access list need not equal that of a new directory. An
/// existing `path` that can't be made private is an error: another account may
/// be able to read what is written there.
#[cfg(windows)]
pub fn create_dir_all(path: &Path) -> io::Result<()> {
    reject_reparse_components(path)?;
    tighten_directory(path)
}

/// [`create_dir_all`] for a directory that will hold nothing private, such as a
/// lock file: an existing Windows directory is made private if that is possible,
/// and used as it is if not.
#[cfg(windows)]
pub fn create_dir_all_unverified(path: &Path) -> io::Result<()> {
    reject_reparse_components(path)?;
    cortexkit_lease::create_private_dir(path)
}

#[cfg(not(windows))]
pub use create_dir_all as create_dir_all_unverified;

/// Establish a private directory. On Windows this does not flush directory entries.
#[cfg(windows)]
pub use create_dir_all as create_dir_all_durable;

#[cfg(not(any(unix, windows)))]
pub fn create_dir_all(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)
}

#[cfg(not(windows))]
pub fn create_new_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(not(windows))]
pub fn open_append(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(not(windows))]
pub fn open_lock(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(unix)]
pub fn create_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(windows)]
pub fn create_dir(path: &Path) -> io::Result<()> {
    // Unlike the recursive commons helper, this primitive requires a missing
    // leaf and an existing parent, matching std::fs::create_dir.
    match fs::symlink_metadata(path) {
        Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !fs::symlink_metadata(parent)?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    reject_reparse_components(path)?;
    cortexkit_lease::create_private_dir(path)
}

#[cfg(not(any(unix, windows)))]
pub fn create_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().create(path)
}

/// Whether any entry the startup sweep protects is group- or other-readable.
#[cfg(unix)]
pub fn data_tree_permissions_open(root: &Path) -> bool {
    inspect_data_tree(root, false).0
}

#[cfg(unix)]
pub fn tighten_data_tree(root: &Path) -> usize {
    inspect_data_tree(root, true).1
}

/// Share one traversal between diagnosis and repair so the quick check names
/// exactly what startup would tighten. Inspection never calls `set_permissions`.
#[cfg(unix)]
fn inspect_data_tree(root: &Path, repair: bool) -> (bool, usize) {
    use std::os::unix::fs::PermissionsExt;
    let mut open = false;
    let mut failures = 0;
    match fs::symlink_metadata(root) {
        Ok(metadata) if metadata.file_type().is_symlink() => return (false, 0),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return (false, 0),
        Err(_) => return (false, 1),
        Ok(metadata) if !metadata.is_dir() => return (false, 0),
        Ok(_) => {}
    }
    let mut directories = vec![root.to_path_buf()];
    for relative in ["journal", "browser", "browser/profiles"] {
        directories.push(root.join(relative));
    }
    for directory in directories {
        let mut ancestor = directory.parent();
        let mut unsafe_parent = false;
        while let Some(parent) = ancestor {
            if parent == root.parent().unwrap_or(root) {
                break;
            }
            if fs::symlink_metadata(parent)
                .map(|metadata| metadata.file_type().is_symlink())
                .unwrap_or(false)
            {
                unsafe_parent = true;
                break;
            }
            ancestor = parent.parent();
        }
        if unsafe_parent {
            continue;
        }
        match fs::symlink_metadata(&directory) {
            Ok(meta) if meta.file_type().is_symlink() => continue,
            Ok(meta) if meta.is_dir() => {
                open |= meta.permissions().mode() & 0o044 != 0;
                if repair
                    && meta.permissions().mode() & 0o777 != 0o700
                    && fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).is_err()
                {
                    failures += 1;
                }
            }
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                failures += 1;
                continue;
            }
        }
        if directory == root.join("journal") || directory == root.join("browser") {
            match fs::read_dir(&directory) {
                Ok(entries) => {
                    for entry in entries {
                        let Ok(entry) = entry else {
                            failures += 1;
                            continue;
                        };
                        let path = entry.path();
                        match fs::symlink_metadata(&path) {
                            Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {}
                            Ok(meta) => {
                                open |= meta.permissions().mode() & 0o044 != 0;
                                if repair
                                    && meta.permissions().mode() & 0o777 != 0o600
                                    && fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                                        .is_err()
                                {
                                    failures += 1;
                                }
                            }
                            Err(_) => failures += 1,
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => failures += 1,
            }
        }
    }
    (open, failures)
}

#[cfg(not(any(unix, windows)))]
pub fn tighten_data_tree(_root: &Path) -> usize {
    0
}

#[cfg(not(windows))]
pub fn create_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(windows)]
fn open_private(path: &Path, mut options: OpenOptions) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    // Refuse existing reparse points before opening or truncating. Opening the
    // leaf itself also prevents a raced-in reparse point from being followed.
    reject_reparse_components(path)?;
    cortexkit_lease::protect_file(path)?;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let file = options.open(path)?;
    cortexkit_lease::protect_file(path)?;
    Ok(file)
}

#[cfg(windows)]
pub fn create_new_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    open_private(path, options)
}

#[cfg(windows)]
pub fn open_append(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    open_private(path, options)
}

#[cfg(windows)]
pub fn open_lock(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    open_private(path, options)
}

/// [`open_lock`] for a lock file that holds nothing private and whose loss of
/// privacy must not stop the caller. A missing file is created private. An
/// existing one is made private if that is possible, and used as it is if not.
/// Anything other than a regular file, a link included, is still refused.
///
/// Another account with access to such a file can hold the lock itself, or, if
/// it may delete the file, put a new one in its place that a second process can
/// lock. Use [`open_lock`] for a lock that guards what is written to a store.
#[cfg(windows)]
pub fn open_lock_unverified(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    reject_reparse_components(path)?;
    // Name the user as the owner while creating the file. Windows makes the
    // Administrators group the owner of a file that an elevated program creates
    // without saying so. Changing that later needs a right that a folder which
    // the user may only modify doesn't pass on.
    match cortexkit_lease::create_private_file(path) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        created => return created,
    }
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = file.metadata()?;
    if is_reparse_point(&metadata) || !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the lock file is not a regular file",
        ));
    }
    // `tighten_data_tree` tries again and counts the failure for health.
    let _ = cortexkit_lease::protect_file(path);
    Ok(file)
}

#[cfg(not(windows))]
pub use open_lock as open_lock_unverified;

#[cfg(windows)]
pub fn create_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    open_private(path, options)
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(windows)]
fn reject_reparse_components(path: &Path) -> io::Result<()> {
    // Commons opens the leaf without following it; check existing ancestors
    // too so a directory junction does not redirect private state elsewhere.
    let mut current = std::path::PathBuf::new();
    for component in path.components() {
        current.push(component);
        if matches!(component, std::path::Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) if is_reparse_point(&metadata) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "a private path component is a reparse point",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(windows)]
pub fn tighten_data_tree(root: &Path) -> usize {
    let mut failures = 0;
    match fs::symlink_metadata(root) {
        Ok(metadata) if is_reparse_point(&metadata) || !metadata.is_dir() => return 0,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return 0,
        Err(_) => return 1,
        Ok(_) => {}
    }
    if reject_reparse_components(root).is_err() {
        return 1;
    }
    // Visit only module-owned directories and immediate journal/browser files.
    // Chrome files are not visited; Windows can still propagate directory ACLs
    // to unprotected descendants, while protected child ACLs remain unchanged.
    for directory in [
        root.to_path_buf(),
        root.join("journal"),
        root.join("browser"),
        root.join("browser").join("profiles"),
    ] {
        let mut ancestor = directory.parent();
        let mut unsafe_parent = false;
        while let Some(parent) = ancestor {
            if parent == root.parent().unwrap_or(root) {
                break;
            }
            if fs::symlink_metadata(parent)
                .map(|metadata| is_reparse_point(&metadata))
                .unwrap_or(false)
            {
                unsafe_parent = true;
                break;
            }
            ancestor = parent.parent();
        }
        if unsafe_parent {
            continue;
        }
        match fs::symlink_metadata(&directory) {
            Ok(meta) if is_reparse_point(&meta) || !meta.is_dir() => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                failures += 1;
                continue;
            }
            Ok(_) => {}
        }
        if tighten_directory(&directory).is_err() {
            failures += 1;
        }
        if directory == root.join("journal") || directory == root.join("browser") {
            match fs::read_dir(&directory) {
                Ok(entries) => {
                    for entry in entries {
                        let Ok(entry) = entry else {
                            failures += 1;
                            continue;
                        };
                        let path = entry.path();
                        match fs::symlink_metadata(&path) {
                            Ok(meta) if is_reparse_point(&meta) || !meta.is_file() => {}
                            Ok(_) => {
                                if cortexkit_lease::protect_file(&path).is_err() {
                                    failures += 1;
                                }
                            }
                            Err(_) => failures += 1,
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => failures += 1,
            }
        }
    }
    failures
}

/// Tighten one directory, creating it if it is missing, and check that it ended
/// up private. The caller has checked that neither it nor its parents are links.
#[cfg(windows)]
fn tighten_directory(directory: &Path) -> io::Result<()> {
    use cortexkit_lease::{create_private_dir, protect_dir_only, verify_private, NotPrivate};
    let refused = |reason| match reason {
        NotPrivate::Io(error) => error,
        reason => io::Error::new(io::ErrorKind::PermissionDenied, reason),
    };
    // For an existing directory this succeeds even if the access list couldn't
    // be changed, so look at the result.
    create_private_dir(directory)?;
    match verify_private(directory) {
        // Older releases let Windows choose the owner of new directories. For an
        // elevated user that is often the Administrators group. Make the user the
        // owner, and leave what is inside the directory alone.
        Err(NotPrivate::Owner { .. }) => {
            protect_dir_only(directory)?;
            verify_private(directory).map_err(refused)
        }
        result => result.map_err(refused),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn private_creation_uses_owner_only_modes() {
        let scratch = std::env::temp_dir().join(format!("private-fs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&scratch);
        let nested = scratch.join("journal");
        create_dir_all_durable(&nested).unwrap();
        assert_eq!(
            fs::metadata(&scratch).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&nested).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let file_path = nested.join("state.json");
        drop(create_new_file(&file_path).unwrap());
        assert_eq!(
            fs::metadata(file_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::remove_dir_all(scratch).unwrap();
    }

    #[test]
    fn durable_creation_does_not_open_an_execute_only_ancestor_above_the_data_home() {
        let scratch =
            std::env::temp_dir().join(format!("private-fs-traverse-{}", std::process::id()));
        let _ = fs::remove_dir_all(&scratch);
        let home = scratch.join("data-home");
        let journal = home.join("journal");
        let nested = journal.join("nested");
        create_dir_all(&home).unwrap();
        fs::set_permissions(&scratch, fs::Permissions::from_mode(0o100)).unwrap();

        let mut synced = Vec::new();
        let result = create_dir_all_and_sync(&nested, |path| {
            synced.push(path.to_path_buf());
            let result = sync_directory(path);
            // Privileged runners can open an execute-only directory; exercise
            // the same permission failure there if the barrier reaches it.
            if path == scratch && result.is_ok() {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            } else {
                result
            }
        });
        fs::set_permissions(&scratch, fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_dir_all(&scratch).unwrap();
        result.unwrap();
        assert_eq!(synced, [nested, journal, home]);
    }

    #[test]
    fn durable_creation_retries_all_new_directory_barriers_after_failure() {
        let scratch =
            std::env::temp_dir().join(format!("private-fs-durable-{}", std::process::id()));
        let _ = fs::remove_dir_all(&scratch);
        fs::create_dir(&scratch).unwrap();
        let journal = scratch.join("journal");
        let nested = journal.join("nested");
        let mut synced = Vec::new();
        let error = create_dir_all_and_sync(&nested, |path| {
            assert!(path.is_dir());
            synced.push(path.to_path_buf());
            if path == journal {
                Err(io::Error::other("injected ancestor sync failure"))
            } else {
                sync_directory(path)
            }
        });
        assert!(error.is_err());
        assert_eq!(synced, [nested.clone(), journal.clone()]);
        assert!(!journal.exists());

        synced.clear();
        create_dir_all_and_sync(&nested, |path| {
            synced.push(path.to_path_buf());
            sync_directory(path)
        })
        .unwrap();
        assert_eq!(synced, [nested, journal, scratch.clone()]);
        fs::remove_dir_all(scratch).unwrap();
    }

    #[test]
    fn durable_creation_flushes_only_the_levels_it_creates() {
        let scratch =
            std::env::temp_dir().join(format!("private-fs-existing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&scratch);
        let journal = scratch.join("journal");
        let nested = journal.join("nested");
        create_dir_all(&journal).unwrap();
        let synced = std::cell::RefCell::new(Vec::new());
        let record = |path: &Path| {
            synced.borrow_mut().push(path.to_path_buf());
            sync_directory(path)
        };

        // One new level: flush it and the existing parent that gained its entry.
        create_dir_all_and_sync(&nested, record).unwrap();
        assert_eq!(*synced.borrow(), [nested.clone(), journal.clone()]);

        // Every component exists, so nothing changed and nothing is flushed.
        synced.borrow_mut().clear();
        create_dir_all_and_sync(&nested, record).unwrap();
        create_dir_all_and_sync(&journal, record).unwrap();
        assert_eq!(*synced.borrow(), Vec::<std::path::PathBuf>::new());
        fs::remove_dir_all(scratch).unwrap();
    }

    #[test]
    fn tightening_skips_symlinks_and_chrome_profile_contents() {
        let scratch = std::env::temp_dir().join(format!("private-tighten-{}", std::process::id()));
        let _ = fs::remove_dir_all(&scratch);
        let journal = scratch.join("journal");
        let browser = scratch.join("browser");
        let profiles = browser.join("profiles");
        fs::create_dir_all(&profiles).unwrap();
        fs::create_dir_all(&journal).unwrap();
        let owned = journal.join("state.json");
        let chrome = profiles.join("Cookies");
        fs::write(&owned, b"owned").unwrap();
        fs::write(&chrome, b"chrome").unwrap();
        for path in [&scratch, &journal, &browser, &profiles] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::set_permissions(&owned, fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(&chrome, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(tighten_data_tree(&scratch), 0);
        for path in [&scratch, &journal, &browser, &profiles] {
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        assert_eq!(
            fs::metadata(&owned).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(chrome).unwrap().permissions().mode() & 0o777,
            0o644
        );
        fs::remove_dir_all(scratch).unwrap();
    }

    #[test]
    fn tightening_does_not_follow_directory_symlinks() {
        use std::os::unix::fs::symlink;
        let scratch = std::env::temp_dir().join(format!("private-symlink-{}", std::process::id()));
        let target =
            std::env::temp_dir().join(format!("private-symlink-target-{}", std::process::id()));
        let _ = fs::remove_dir_all(&scratch);
        let _ = fs::remove_dir_all(&target);
        fs::create_dir_all(&scratch).unwrap();
        fs::create_dir_all(target.join("profiles")).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(target.join("profiles"), fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&target, scratch.join("browser")).unwrap();
        assert_eq!(tighten_data_tree(&scratch), 0);
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(
            fs::metadata(target.join("profiles"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        fs::remove_dir_all(scratch).unwrap();
        fs::remove_dir_all(target).unwrap();
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use cortexkit_lease::test_support::{
        assert_broad_inherited, assert_owner_only, current_user_sid, grant_everyone, read_acl,
    };
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Scratch(PathBuf);

    impl Scratch {
        fn broad(label: &str) -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir()
                .join(format!("private-fs-{label}-{}-{nonce}", std::process::id()));
            fs::create_dir(&path).unwrap();
            // Set a known broad parent ACL independently of the writer under test.
            // A private temp directory must not make a missing hardening step pass.
            grant_everyone(&path);
            let control = path.join("inherited-control");
            fs::write(&control, b"control").unwrap();
            assert_broad_inherited(&control);
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn assert_protected_owner_only(path: &Path, directory: bool) {
        assert_owner_only(path, directory, true);
        let acl = read_acl(path);
        const INHERITED_ACE: u8 = 0x10;
        for ace in &acl.aces {
            assert_eq!(
                ace.flags & INHERITED_ACE,
                0,
                "no inherited entries: {path:?}"
            );
        }
        if !directory {
            assert_eq!(acl.aces[0].flags, 0, "file ACE has no inheritance flags");
        }
    }

    /// Tightening an existing directory keeps the user's own grants and any deny
    /// entries, so only a new directory has one exact list of entries.
    fn assert_tightened_directory(path: &Path) {
        const INHERITED_ACE: u8 = 0x10;
        let acl = read_acl(path);
        assert!(
            acl.protected,
            "the parent's permissions still apply: {path:?}"
        );
        assert!(acl.aces.iter().all(|ace| ace.flags & INHERITED_ACE == 0));
        let user = current_user_sid();
        let mut grants = acl.aces.iter().filter(|ace| ace.kind == ACCESS_ALLOWED);
        assert!(
            grants.clone().any(|ace| ace.sid == user),
            "{path:?}: {acl:?}"
        );
        assert!(grants.all(|ace| ace.sid == user), "{path:?}: {acl:?}");
        fs::read_dir(path).expect("the user keeps access");
    }

    #[test]
    fn windows_files_have_protected_owner_only_dacls() {
        let scratch = Scratch::broad("files");
        let openers = [
            ("new", create_new_file as fn(&Path) -> io::Result<File>),
            ("append", open_append),
            ("lock", open_lock),
            ("truncate", create_file),
        ];
        for (label, open) in openers {
            let path = scratch.0.join(label);
            drop(open(&path).unwrap());
            assert_protected_owner_only(&path, false);
        }
        for (label, open) in &openers[1..] {
            let path = scratch.0.join(format!("existing-{label}"));
            fs::write(&path, b"old state").unwrap();
            assert_broad_inherited(&path);
            drop(open(&path).unwrap());
            assert_protected_owner_only(&path, false);
        }
    }

    #[test]
    fn windows_directories_have_protected_owner_only_dacls() {
        let scratch = Scratch::broad("directories");
        let parent = scratch.0.join("journal");
        let nested = parent.join("nested");
        create_dir_all(&nested).unwrap();
        for path in [&parent, &nested] {
            assert_protected_owner_only(path, true);
        }
        let single = scratch.0.join("single");
        create_dir(&single).unwrap();
        assert_protected_owner_only(&single, true);
        assert_eq!(
            create_dir(&single).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            create_dir(&scratch.0.join("missing/leaf"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        let existing = scratch.0.join("existing");
        fs::create_dir(&existing).unwrap();
        assert_broad_inherited(&existing);
        create_dir_all(&existing).unwrap();
        assert_tightened_directory(&existing);
    }

    const ACCESS_ALLOWED: u8 = 0;
    const ADMINISTRATORS: &str = "*S-1-5-32-544";
    const OWNER_RIGHTS: &str = "*S-1-3-4";

    fn icacls(path: &Path, args: &[&str]) -> bool {
        use std::process::{Command, Stdio};
        let program = cerebellum_windows::windows_system_directory()
            .unwrap()
            .join("icacls.exe");
        let mut command = Command::new(program);
        command
            .arg(path)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = cerebellum_windows::spawn::spawn_command(&mut command).unwrap();
        child.wait().unwrap().success()
    }

    /// Give a directory to Administrators, as a release run by an elevated user
    /// did. Only an elevated token may do that; the hosted CI runners have one.
    fn give_to_administrators(path: &Path) -> bool {
        let given = icacls(path, &["/setowner", ADMINISTRATORS]);
        assert!(
            given || std::env::var_os("GITHUB_ACTIONS").is_none(),
            "the hosted runner must be able to change the owner"
        );
        if !given {
            eprintln!("NOT VERIFIED: changing a folder's owner needs an elevated token");
        }
        given
    }

    fn user_grant(rights: &str) -> String {
        let user = cerebellum_windows::current_process_token_user_sid().unwrap();
        format!("*{user}:{rights}")
    }

    /// The accounts other than the user that an access list grants something.
    fn others_with_access(path: &Path) -> Vec<Vec<u8>> {
        let user = current_user_sid();
        read_acl(path)
            .aces
            .into_iter()
            .filter(|ace| ace.kind == ACCESS_ALLOWED && ace.mask != 0 && ace.sid != user)
            .map(|ace| ace.sid)
            .collect()
    }

    #[test]
    fn windows_tightening_takes_our_directories_back_from_administrators() {
        let scratch = Scratch::broad("owner");
        let journal = scratch.0.join("journal");
        let profiles = scratch.0.join("browser").join("profiles");
        fs::create_dir_all(&profiles).unwrap();
        fs::create_dir(&journal).unwrap();
        let own = user_grant("(OI)(CI)F");
        for path in [&journal, &profiles] {
            assert!(icacls(path, &["/inheritance:r", "/grant:r", &own]));
            if !give_to_administrators(path) {
                return;
            }
        }
        // The lease crate leaves this list alone while another account owns the
        // directory, because the entry limits what that owner may do.
        let owner = format!("{OWNER_RIGHTS}:(OI)(CI)F");
        assert!(icacls(&journal, &["/grant", &owner]));
        // Tightening doesn't visit files in this directory, so only the
        // directory's repair could change this one.
        let file = profiles.join("Cookies");
        fs::write(&file, b"before").unwrap();
        let before = others_with_access(&file);

        assert_eq!(tighten_data_tree(&scratch.0), 0);
        for path in [&scratch.0, &journal, &scratch.0.join("browser"), &profiles] {
            cortexkit_lease::verify_private(path).unwrap();
            assert_tightened_directory(path);
        }
        assert_eq!(fs::read(&file).unwrap(), b"before");
        fs::write(&file, b"after").unwrap();
        let after = others_with_access(&file);
        assert!(after.iter().all(|sid| before.contains(sid)), "{after:?}");
        assert_eq!(tighten_data_tree(&scratch.0), 0, "the second start");
    }

    #[test]
    fn windows_directory_creation_reports_a_directory_it_cannot_make_private() {
        let scratch = Scratch::broad("unwritable");
        let grants = scratch.0.join("grants");
        fs::create_dir(&grants).unwrap();
        // Everyone may read this directory. Its owner may not change its access
        // list: an entry for the owner replaces the right to do so.
        let read_only = user_grant("(OI)(CI)RX");
        let owner = format!("{OWNER_RIGHTS}:(OI)(CI)RX");
        let everyone = "*S-1-1-0:(OI)(CI)RX";
        let access = ["/inheritance:r", "/grant:r", &read_only, &owner, everyone];
        assert!(icacls(&grants, &access));
        for create in [create_dir_all, create_dir_all_durable] {
            let error = create(&grants).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        }
        create_dir_all_unverified(&grants).unwrap();

        let taken = scratch.0.join("taken");
        fs::create_dir(&taken).unwrap();
        if give_to_administrators(&taken) {
            create_dir_all(&taken).unwrap();
            cortexkit_lease::verify_private(&taken).unwrap();
        }
    }

    /// Let the user write to a file but not change its access list or its owner,
    /// while everyone can read it. With an elevated token the file also belongs
    /// to Administrators, as one made by an elevated program does.
    fn keep_file_from_being_made_private(path: &Path) {
        let given = give_to_administrators(path);
        let user = user_grant("M");
        let grants = ["/inheritance:r", "/grant:r", &user, "*S-1-1-0:RX"];
        assert!(icacls(path, &grants));
        if !given {
            // The user is still the owner, whose own right to change the list
            // this entry takes away.
            assert!(icacls(path, &["/grant", &format!("{OWNER_RIGHTS}:RX")]));
        }
    }

    #[test]
    fn windows_unverified_lock_is_private_when_new_and_usable_when_it_cannot_be() {
        let scratch = Scratch::broad("startup-lock");
        let new = scratch.0.join("new");
        let file = open_lock_unverified(&new).unwrap();
        file.try_lock().unwrap();
        assert_protected_owner_only(&new, false);
        let second = open_lock_unverified(&new).unwrap();
        assert!(second.try_lock().is_err(), "the lock must exclude");

        let broad = scratch.0.join("broad");
        fs::write(&broad, b"").unwrap();
        assert_broad_inherited(&broad);
        drop(open_lock_unverified(&broad).unwrap());
        assert_protected_owner_only(&broad, false);

        let browser = scratch.0.join("browser");
        fs::create_dir(&browser).unwrap();
        let kept = browser.join("kept");
        fs::write(&kept, b"").unwrap();
        keep_file_from_being_made_private(&kept);
        // Locks that guard a store go through this one, which still refuses.
        assert_eq!(
            open_lock(&kept).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        let first = open_lock_unverified(&kept).unwrap();
        first.try_lock().unwrap();
        let second = open_lock_unverified(&kept).unwrap();
        assert!(second.try_lock().is_err(), "the lock must exclude");
        assert_eq!(tighten_data_tree(&scratch.0), 1, "health counts the file");
    }

    #[test]
    fn windows_unverified_lock_refuses_links_and_directories() {
        let scratch = Scratch::broad("startup-lock-link");
        let outside = scratch.0.join("outside");
        fs::create_dir(&outside).unwrap();
        assert!(open_lock_unverified(&outside).is_err(), "a directory");

        let junction = scratch.0.join("junction");
        cerebellum_windows::create_test_junction(&junction, &outside).unwrap();
        for path in [junction.clone(), junction.join("lock")] {
            let error = open_lock_unverified(&path).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{path:?}");
        }
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

        let target = outside.join("target");
        fs::write(&target, b"").unwrap();
        let link = scratch.0.join("link");
        match std::os::windows::fs::symlink_file(&target, &link) {
            Ok(()) => {
                let error = open_lock_unverified(&link).unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            }
            Err(error) => {
                // Making a file link needs an elevated token or developer mode.
                assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "{error}");
                eprintln!("NOT VERIFIED: this account can't create a file link");
            }
        }
    }

    #[test]
    fn windows_tightening_counts_a_directory_it_cannot_make_private() {
        let scratch = Scratch::broad("refused");
        let journal = scratch.0.join("journal");
        let browser = scratch.0.join("browser");
        for path in [&journal, &browser] {
            fs::create_dir(path).unwrap();
        }
        assert_broad_inherited(&browser);
        // Everyone may read this directory, and neither the user nor the owner
        // may change its access list or owner.
        let read_only = user_grant("(OI)(CI)RX");
        let owner = format!("{OWNER_RIGHTS}:(OI)(CI)RX");
        let everyone = "*S-1-1-0:(OI)(CI)RX";
        if !give_to_administrators(&journal) {
            return;
        }
        let grants = ["/inheritance:r", "/grant:r", &read_only, &owner, everyone];
        assert!(icacls(&journal, &grants));

        assert_eq!(tighten_data_tree(&scratch.0), 1);
        assert_tightened_directory(&browser);
    }

    #[test]
    fn windows_tightening_preserves_protected_chrome_file_dacls() {
        let scratch = Scratch::broad("tighten");
        let journal = scratch.0.join("journal");
        let browser = scratch.0.join("browser");
        let profiles = browser.join("profiles");
        fs::create_dir_all(&profiles).unwrap();
        fs::create_dir(&journal).unwrap();
        let state = journal.join("state.json");
        let catalog = browser.join("catalog.json");
        let chrome = profiles.join("Cookies");
        for path in [&state, &catalog, &chrome] {
            fs::write(path, b"fixture").unwrap();
            assert_broad_inherited(path);
        }
        // A protected Chrome ACL is outside module ownership. Windows may
        // propagate directory ACLs to unprotected children, but not this file.
        grant_everyone(&chrome);
        let chrome_before = read_acl(&chrome);
        assert_eq!(tighten_data_tree(&scratch.0), 0);
        for path in [&scratch.0, &journal, &browser, &profiles] {
            assert_tightened_directory(path);
        }
        for path in [&state, &catalog] {
            assert_protected_owner_only(path, false);
        }
        assert_eq!(read_acl(&chrome), chrome_before);
    }

    #[test]
    fn permission_file_windows_checks_write_access_on_the_folder_and_file() {
        use super::permission_file::{read, untrusted_entry};

        let scratch = Scratch::broad("permission-file");
        let root = scratch.0.join("module");
        let directory = root.join("journal");
        create_dir_all(&directory).unwrap();
        let path = directory.join("ability-grants.json");
        drop(create_new_file(&path).unwrap());

        assert!(icacls(&directory, &["/grant:r", "*S-1-1-0:(OI)(CI)RX"]));
        // A normal file can inherit read access from the directory and still
        // be trusted. Inheritance is not itself a grant to another account.
        let inherited = directory.join("inherited");
        fs::write(&inherited, b"permissions").unwrap();
        assert_eq!(read(&root, &inherited).unwrap(), b"permissions");

        assert!(icacls(&directory, &["/grant:r", "*S-1-1-0:W"]));
        let error = read(&root, &path).unwrap_err();
        assert_eq!(untrusted_entry(&error), Some(directory.as_path()));
        assert_eq!(tighten_data_tree(&root), 0);
        assert_eq!(read(&root, &path).unwrap(), b"");

        assert!(icacls(&path, &["/grant:r", "*S-1-1-0:W"]));
        let error = read(&root, &path).unwrap_err();
        assert_eq!(untrusted_entry(&error), Some(path.as_path()));
        assert_eq!(fs::read(&path).unwrap(), b"");
    }
}
