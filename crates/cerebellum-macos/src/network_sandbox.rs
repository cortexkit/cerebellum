use std::ffi::{c_char, c_int, CStr};
use std::io;
use std::ptr;

extern "C" {
    fn sandbox_init(profile: *const c_char, flags: u64, error: *mut *mut c_char) -> c_int;
    fn sandbox_free_error(error: *mut c_char);
}

/// Apply a process-wide Seatbelt profile that denies networking. It permits
/// other operations, including I/O on the inherited local socket. There is no
/// way to undo the restriction; callers must stop if it cannot be installed.
pub fn apply_network_sandbox() -> io::Result<()> {
    apply_profile(c"(version 1) (allow default) (deny network*)")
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
