use std::ffi::{CStr, OsStr};
use std::io;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr;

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
