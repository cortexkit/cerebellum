use std::ffi::{c_char, c_int, CStr, CString, OsStr};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;

extern "C" {
    fn sandbox_init_with_parameters(
        profile: *const c_char,
        flags: u64,
        parameters: *const *const c_char,
        error: *mut *mut c_char,
    ) -> c_int;
    fn sandbox_free_error(error: *mut c_char);
}

/// Which reader helper a Seatbelt profile is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelperSandbox {
    /// Messages and Mail: read-only SQLite and `.emlx` files. It writes nothing.
    Fda,
    /// Calendar, Reminders and Contacts through EventKit and Contacts.
    Pim,
    /// The PIM profile without Contacts write exceptions, for manually testing reads.
    PimNoWrites,
}

// Applies to both helpers. Network, new programs and forks are refused
// outright: a child would run with the helper's privacy grants. File writes
// are refused except to /dev/null, where the launcher points stdio.
const COMMON: &str = r##"(version 1)
(allow default)
(deny network*)
(deny process-exec*)
(deny process-fork)
(deny file-write*)
(allow file-write-data (literal "/dev/null"))
(deny mach-lookup)
(allow mach-lookup (global-name
    "com.apple.cfprefsd.agent"
    "com.apple.cfprefsd.daemon"
    "com.apple.diagnosticd"
    "com.apple.logd"
    "com.apple.logd.events"
    "com.apple.system.logger"
    "com.apple.system.notification_center"
    "com.apple.system.opendirectoryd.libinfo"
    "com.apple.system.opendirectoryd.membership"
    "com.apple.system.DirectoryService.libinfo_v1"
    "com.apple.bsd.dirhelper"
    "com.apple.lsd.mapdb"
    "com.apple.SecurityServer"
    "com.apple.securityd.xpc"
    "com.apple.trustd"
    "com.apple.trustd.agent"
    "com.apple.tccd"
    "com.apple.tccd.system"))
"##;

// Services from the macOS calendar and address-book app sandbox entitlements
// (appsandbox-common.sb, contacts.sb), plus the Reminders daemon.
const PIM: &str = r##"(allow mach-lookup (global-name
    "com.apple.CalendarAgent"
    "com.apple.remindd"
    "com.apple.contactsd.contact-provider"
    "com.apple.contactsd.support.contact-provider"
    "com.apple.AddressBook.abd"
    "com.apple.AddressBook.AddressBookApplicationFrameworkIPC"
    "com.apple.AddressBook.AssistantService"
    "com.apple.AddressBook.ContactsAccountsService"
    "com.apple.AddressBook.SourceSync"
    "com.apple.contacts.account-caching"
    "com.apple.contacts.poster.api"
    "com.apple.ContactsAgent.addressbook"
    "com.apple.contactsd.bookkeeping"
    "com.apple.contactsd.persistence"
    "com.apple.contactsd.support"))
"##;

// Keep the app sandbox's Contacts cache and lock exceptions until a manual
// test with a Contacts privacy grant shows whether reads need them. Never
// search Contacts directories at launch; the helper may not have a grant yet.
const CONTACTS_WRITES: &str = r##"
(allow file-write*
    (literal (param "CONTACTS_INFO"))
    (require-all
        (subpath (param "CONTACTS_SOURCES"))
        (regex (string-append "^" (param "CONTACTS_SOURCES_REGEX") "/[A-Fa-f0-9-]+/Metadata/\\.info$")))
    (subpath (param "CONTACTS_PEOPLE")))
"##;

// Added only when the per-user temporary directory passes
// `verified_user_temp_root`.
const CONTACTS_LOCK_WRITES: &str = r##"
(allow file-write* (subpath (param "CONTACTS_LOCKS")))
"##;

/// Apply a helper's process-wide Seatbelt profile. It denies direct networking,
/// exec, fork, file writes outside explicit paths, and Mach lookups outside an
/// allowlist. That is not a confidentiality guarantee: the inherited socket,
/// allowed services and any allowed writes can still carry data. Callers must
/// stop if the irreversible restriction cannot be installed.
pub fn apply_helper_sandbox(kind: HelperSandbox) -> io::Result<()> {
    let mut profile = COMMON.to_owned();
    if kind != HelperSandbox::Fda {
        profile.push_str(PIM);
    }
    if kind == HelperSandbox::Pim {
        // SAFETY: geteuid has no arguments or borrowed memory.
        let uid = unsafe { libc::geteuid() };
        let home = crate::passwd::home(uid)?.canonicalize()?;
        let temp = user_temp_directory(uid);
        return apply_pim_with_contacts_paths(profile, &home, temp.as_deref());
    }
    apply_profile(&CString::new(profile)?, &[])
}

fn apply_pim_with_contacts_paths(
    mut profile: String,
    home: &Path,
    temp: Option<&Path>,
) -> io::Result<()> {
    let address_book = home.join("Library/Application Support/AddressBook");
    let sources = address_book.join("Sources");
    let mut sources_regex = Vec::new();
    for &byte in sources.as_os_str().as_bytes() {
        if b"\\.^$|?*+()[]{}".contains(&byte) {
            sources_regex.push(b'\\');
        }
        sources_regex.push(byte);
    }
    let mut parameters = vec![
        c"CONTACTS_INFO".to_owned(),
        path_parameter(&address_book.join("Metadata/.info"))?,
        c"CONTACTS_SOURCES".to_owned(),
        path_parameter(&sources)?,
        c"CONTACTS_SOURCES_REGEX".to_owned(),
        CString::new(sources_regex)?,
        c"CONTACTS_PEOPLE".to_owned(),
        path_parameter(&home.join("Library/Images/People"))?,
    ];
    profile.push_str(CONTACTS_WRITES);
    if let Some(temp) = temp {
        parameters.push(c"CONTACTS_LOCKS".to_owned());
        parameters.push(path_parameter(&temp.join(".AddressBookLocks"))?);
        profile.push_str(CONTACTS_LOCK_WRITES);
    }
    apply_profile(&CString::new(profile)?, &parameters)
}

fn path_parameter(path: &Path) -> io::Result<CString> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}

/// The per-user Darwin temporary directory, or `None` when the lookup returned
/// anything else. Apple's libc falls back to a writable `TMPDIR` and then to
/// `/var/tmp/` when the per-user lookup fails, and other users can share
/// those directories, so the lock exception is left out rather than granted
/// there.
fn user_temp_directory(uid: libc::uid_t) -> Option<PathBuf> {
    let reported = darwin_user_temp_dir().ok()?;
    verified_user_temp_root(&reported, uid, Path::new("/private/var/folders"))
}

/// `path` resolved, if it is `<folders>/<bucket>/<user>/T`, a real directory
/// owned by `uid` with mode 0700, which is the shape of the per-user
/// directory macOS creates.
fn verified_user_temp_root(path: &Path, uid: libc::uid_t, folders: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    use std::path::Component;
    let path = path.canonicalize().ok()?;
    let relative = path.strip_prefix(folders).ok()?;
    let components: Vec<_> = relative.components().collect();
    match components.as_slice() {
        [Component::Normal(_), Component::Normal(_), Component::Normal(last)] if *last == "T" => {}
        _ => return None,
    }
    // The resolved path is not a symlink, so this describes the directory.
    let metadata = std::fs::symlink_metadata(&path).ok()?;
    (metadata.is_dir() && metadata.uid() == uid && metadata.mode() & 0o7777 == 0o700)
        .then_some(path)
}

fn darwin_user_temp_dir() -> io::Result<PathBuf> {
    let mut path = [0u8; libc::MAXPATHLEN as usize];
    // SAFETY: path is a writable buffer of the size passed. confstr returns
    // the required length, including the terminating NUL.
    let size = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            path.as_mut_ptr().cast(),
            path.len(),
        )
    };
    if size == 0 {
        return Err(io::Error::last_os_error());
    }
    if size > path.len() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let directory = Path::new(OsStr::from_bytes(&path[..size - 1]));
    if !directory.is_absolute() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    Ok(directory.to_owned())
}

fn apply_profile(profile: &CStr, parameters: &[CString]) -> io::Result<()> {
    let parameters: Vec<_> = parameters
        .iter()
        .map(|parameter| parameter.as_ptr())
        .chain(std::iter::once(ptr::null()))
        .collect();
    let mut error = ptr::null_mut();
    // SAFETY: the profile and parameter strings are NUL-terminated and live
    // across the call; the key/value array ends in a null pointer. Zero flags
    // select profile source, and error receives any owned diagnostic.
    let status = unsafe {
        sandbox_init_with_parameters(profile.as_ptr(), 0, parameters.as_ptr(), &mut error)
    };
    let message = if error.is_null() {
        None
    } else {
        // SAFETY: Seatbelt returned a NUL-terminated diagnostic. Copy it before
        // freeing it with the matching Seatbelt function.
        unsafe {
            let message = CStr::from_ptr(error).to_string_lossy().into_owned();
            sandbox_free_error(error);
            Some(message)
        }
    };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::other(message.unwrap_or_else(|| {
            format!("sandbox_init failed ({status})")
        })))
    }
}

#[cfg(test)]
pub(crate) fn apply_uncompilable_test_profile() -> io::Result<()> {
    apply_profile(c"(version 1) (", &[])
}

#[cfg(test)]
pub(crate) fn apply_pim_fixture_home(home: &Path) -> io::Result<()> {
    apply_pim_with_contacts_paths(format!("{COMMON}{PIM}"), home, Some(home))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn private_dir(path: &Path) {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .unwrap();
    }

    /// The live lookup on this Mac yields a verified per-user directory, so
    /// the Calendar, Reminders and Contacts helper keeps its lock exception here.
    #[test]
    fn this_macs_user_temp_directory_is_verified() {
        // SAFETY: geteuid has no arguments or borrowed memory.
        let uid = unsafe { libc::geteuid() };
        let verified = user_temp_directory(uid).expect("verified per-user temp root");
        assert!(verified.starts_with("/private/var/folders"), "{verified:?}");
    }

    /// Every shape other than an owner-only `<folders>/<bucket>/<user>/T`
    /// directory owned by the expected user is refused.
    #[test]
    fn only_an_owner_only_per_user_temp_root_is_accepted() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let root =
            Path::new("/tmp").join(format!("ck-temp-root-{}-{nanos:09}", std::process::id()));
        private_dir(&root);
        let scratch = Scratch(root.clone());
        let root = root.canonicalize().unwrap();
        let folders = root.join("folders");
        // SAFETY: geteuid has no arguments or borrowed memory.
        let uid = unsafe { libc::geteuid() };
        let accept = |path: &Path| verified_user_temp_root(path, uid, &folders);

        let good = folders.join("ab/user/T");
        private_dir(&good);
        assert_eq!(accept(&good), Some(good.clone()));

        // Owned by someone else.
        assert_eq!(verified_user_temp_root(&good, uid + 1, &folders), None);
        // Group or world access, or a sticky shared directory.
        for mode in [0o755, 0o770, 0o1700, 0o1777] {
            fs::set_permissions(&good, fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(accept(&good), None, "mode {mode:o}");
        }
        fs::set_permissions(&good, fs::Permissions::from_mode(0o700)).unwrap();
        // The fallbacks: a TMPDIR elsewhere and the shared /var/tmp.
        let elsewhere = root.join("tmpdir/ab/user/T");
        private_dir(&elsewhere);
        assert_eq!(accept(&elsewhere), None);
        assert_eq!(accept(Path::new("/var/tmp")), None);
        // Wrong depth or a last component other than T.
        for wrong in ["ab/T", "ab/user/extra/T", "ab/user/C", "ab/user"] {
            let wrong = folders.join(wrong);
            private_dir(&wrong);
            assert_eq!(accept(&wrong), None, "{wrong:?}");
        }
        // A file in the right place.
        let file_root = folders.join("cd/user");
        private_dir(&file_root);
        fs::write(file_root.join("T"), b"").unwrap();
        assert_eq!(accept(&file_root.join("T")), None);
        // A symlink is judged by what it resolves to.
        let link = folders.join("ef/user");
        private_dir(&link);
        symlink(&elsewhere, link.join("T")).unwrap();
        assert_eq!(accept(&link.join("T")), None);
        // A missing directory.
        assert_eq!(accept(&folders.join("gh/user/T")), None);
        drop(scratch);
    }
}
