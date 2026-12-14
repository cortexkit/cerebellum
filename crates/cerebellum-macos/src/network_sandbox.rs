use std::ffi::{c_char, c_int, CStr, CString};
use std::io;
use std::ptr;

extern "C" {
    fn sandbox_init(profile: *const c_char, flags: u64, error: *mut *mut c_char) -> c_int;
    fn sandbox_free_error(error: *mut c_char);
}

/// Which reader helper a Seatbelt profile is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelperSandbox {
    /// Messages and Mail: read-only SQLite and `.emlx` files. It writes nothing.
    Fda,
    /// Calendar, Reminders and Contacts through EventKit and Contacts.
    Pim,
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

// What EventKit and Contacts reach beyond the common services. The Mach names
// and the writable paths are those macOS's own app sandbox grants for the
// calendars and address-book entitlements (appsandbox-common.sb, contacts.sb),
// plus Reminders' daemon. Contacts keeps metadata, picture caches and lock
// files at these paths even when it only reads.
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
(allow file-write*
    (regex #"/Library/Application Support/AddressBook/Metadata/\.info$")
    (regex #"/Library/Application Support/AddressBook/Sources/[A-Fa-f0-9-]*/Metadata/\.info$")
    (regex #"/Library/Images/People(/|$)")
    (regex #"^/private/var/folders/[^/]+/[^/]+/T/\.AddressBookLocks(/|$)"))
"##;

/// The full profile text for one helper.
pub fn helper_sandbox_profile(kind: HelperSandbox) -> String {
    match kind {
        HelperSandbox::Fda => COMMON.to_owned(),
        HelperSandbox::Pim => format!("{COMMON}{PIM}"),
    }
}

/// Apply a helper's process-wide Seatbelt profile. It denies networking,
/// starting programs, forking, file writes beyond what the frameworks need,
/// and Mach services beyond an allowlist, so a code-execution bug in content
/// the helper parses cannot use its privacy grants to send data elsewhere.
/// I/O on the inherited local socket stays allowed. There is no way to undo
/// the restriction; callers must stop if it cannot be installed.
pub fn apply_helper_sandbox(kind: HelperSandbox) -> io::Result<()> {
    let profile =
        CString::new(helper_sandbox_profile(kind)).map_err(|_| io::Error::other("profile"))?;
    apply_profile(&profile)
}

fn apply_profile(profile: &CStr) -> io::Result<()> {
    let mut error = ptr::null_mut();
    // SAFETY: the profile is NUL-terminated. Flags of zero select
    // profile source rather than a name; `error` receives any owned diagnostic.
    let status = unsafe { sandbox_init(profile.as_ptr(), 0, &mut error) };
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
    apply_profile(c"(version 1) (")
}
