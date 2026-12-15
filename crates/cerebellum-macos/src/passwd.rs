use objc2_core_foundation::{CFRetained, CFString};
use std::ffi::{CStr, OsStr};
use std::io;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr;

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

/// Home recorded for `uid` by directory services, without consulting the environment.
pub fn home(uid: libc::uid_t) -> io::Result<PathBuf> {
    let mut buffer = vec![0; 1024];
    loop {
        let mut passwd = MaybeUninit::<libc::passwd>::uninit();
        let mut result = ptr::null_mut();
        // SAFETY: passwd, result and buffer are writable for the supplied sizes.
        let status = unsafe {
            libc::getpwuid_r(
                uid,
                passwd.as_mut_ptr(),
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut result,
            )
        };
        match status {
            libc::ERANGE if buffer.len() < 1024 * 1024 => buffer.resize(buffer.len() * 2, 0),
            0 if !result.is_null() => {
                // SAFETY: success with non-null result initializes passwd and
                // its strings within buffer, which is still alive.
                let home = unsafe { passwd.assume_init() }.pw_dir;
                if home.is_null() {
                    return Err(io::Error::from(io::ErrorKind::InvalidInput));
                }
                // SAFETY: pw_dir is a NUL-terminated string owned by buffer.
                let home = unsafe { CStr::from_ptr(home) };
                let path = PathBuf::from(OsStr::from_bytes(home.to_bytes()));
                if path.is_absolute() {
                    return Ok(path);
                }
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            }
            0 => return Err(io::Error::from(io::ErrorKind::NotFound)),
            status => return Err(io::Error::from_raw_os_error(status)),
        }
    }
}
