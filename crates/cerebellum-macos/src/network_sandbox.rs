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
    (subpath (param "CONTACTS_PEOPLE"))
    (subpath (param "CONTACTS_LOCKS")))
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
        return apply_pim_with_contacts_paths(profile, &home, &user_temp_directory()?);
    }
    apply_profile(&CString::new(profile)?, &[])
}

fn apply_pim_with_contacts_paths(mut profile: String, home: &Path, temp: &Path) -> io::Result<()> {
    let address_book = home.join("Library/Application Support/AddressBook");
    let sources = address_book.join("Sources");
    let mut sources_regex = Vec::new();
    for &byte in sources.as_os_str().as_bytes() {
        if b"\\.^$|?*+()[]{}".contains(&byte) {
            sources_regex.push(b'\\');
        }
        sources_regex.push(byte);
    }
    let parameters = [
        c"CONTACTS_INFO".to_owned(),
        path_parameter(&address_book.join("Metadata/.info"))?,
        c"CONTACTS_SOURCES".to_owned(),
        path_parameter(&sources)?,
        c"CONTACTS_SOURCES_REGEX".to_owned(),
        CString::new(sources_regex)?,
        c"CONTACTS_PEOPLE".to_owned(),
        path_parameter(&home.join("Library/Images/People"))?,
        c"CONTACTS_LOCKS".to_owned(),
        path_parameter(&temp.join(".AddressBookLocks"))?,
    ];
    profile.push_str(CONTACTS_WRITES);
    apply_profile(&CString::new(profile)?, &parameters)
}

fn path_parameter(path: &Path) -> io::Result<CString> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}

fn user_temp_directory() -> io::Result<PathBuf> {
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
    directory.canonicalize()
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
    apply_pim_with_contacts_paths(format!("{COMMON}{PIM}"), home, home)
}
