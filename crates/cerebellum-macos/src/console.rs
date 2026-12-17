//! Browser setup uses the console account to locate per-user applications.
//! Keep the SystemConfiguration link out of the standalone data readers.

use objc2_core_foundation::{CFRetained, CFString};
use std::{io, ptr};

const SC_STATUS_NO_KEY: i32 = 1004;

#[link(name = "SystemConfiguration", kind = "framework")]
extern "C" {
    fn SCDynamicStoreCopyConsoleUser(
        store: *const std::ffi::c_void,
        uid: *mut libc::uid_t,
        gid: *mut libc::gid_t,
    ) -> *mut CFString;
    fn SCError() -> i32;
}

/// UID reported by SystemConfiguration for the primary console, if logged in.
pub fn console_user_id() -> io::Result<Option<libc::uid_t>> {
    let mut uid = libc::uid_t::MAX;
    // SAFETY: null requests a temporary store and no group ID. The UID output
    // is writable. A non-null name is a retained CFString from the Copy call.
    let name = unsafe {
        ptr::NonNull::new(SCDynamicStoreCopyConsoleUser(
            ptr::null(),
            &mut uid,
            ptr::null_mut(),
        ))
        .map(|name| CFRetained::from_raw(name))
    };
    match name {
        Some(name) if name.to_string() == "loginwindow" => Ok(None),
        Some(_) if uid != libc::uid_t::MAX => Ok(Some(uid)),
        Some(_) => Err(io::Error::other("console user ID is unreadable")),
        // SAFETY: SCError reads the calling thread's last framework error.
        None if unsafe { SCError() } == SC_STATUS_NO_KEY => Ok(None),
        None => Err(io::Error::other("console user is unreadable")),
    }
}

/// Effective UID of the current process, read from the kernel.
pub fn effective_user_id() -> libc::uid_t {
    // SAFETY: geteuid takes no arguments and cannot fail.
    unsafe { libc::geteuid() }
}
