use std::ffi::{c_char, c_int, c_void, CStr};
use std::io;
use std::ptr::{self, NonNull};

use objc2_core_foundation::{CFRetained, CFString, CFType};

extern "C" {
    fn sysctlbyname(
        name: *const c_char,
        old: *mut c_void,
        old_len: *mut usize,
        new: *mut c_void,
        new_len: usize,
    ) -> c_int;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFTimeZoneCopyDefault() -> *mut CFType;
    fn CFTimeZoneGetName(zone: *const CFType) -> *const CFString;
}

/// Read the major component of the running macOS product version, not the
/// Darwin kernel version or the SDK version.
pub fn macos_major_version() -> io::Result<u32> {
    let mut buffer = [0u8; 64];
    let mut len = buffer.len();
    // SAFETY: the name is NUL-terminated, the buffer has `len` writable bytes,
    // and a null `new` pointer requests a read only.
    let status = unsafe {
        sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            buffer.as_mut_ptr().cast(),
            &mut len,
            ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    buffer.get(..len).and_then(product_major).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "unreadable macOS product version",
        )
    })
}

fn product_major(version: &[u8]) -> Option<u32> {
    let version = CStr::from_bytes_with_nul(version).ok()?.to_str().ok()?;
    let major = version.split('.').next()?;
    if !major.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    major.parse::<u32>().ok().filter(|major| *major > 0)
}

/// Read the name of the current default time zone. This is the system zone
/// unless the process explicitly overrides the default.
pub fn system_time_zone_name() -> Option<String> {
    // SAFETY: the Copy call returns an owned zone. Its GetName result is a
    // borrowed CFString, converted to an owned String while the zone is live.
    let name = unsafe {
        let zone = CFRetained::from_raw(NonNull::new(CFTimeZoneCopyDefault())?);
        CFTimeZoneGetName(&*zone).as_ref()?.to_string()
    };
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_product_version_major_without_a_kernel_version_conversion() {
        assert_eq!(product_major(b"14.6.1\0"), Some(14));
        assert_eq!(product_major(b"26.0\0"), Some(26));
        for version in [b"\0".as_slice(), b"0.1\0", b"+14.2\0", b"14.2", b"\xff\0"] {
            assert_eq!(product_major(version), None);
        }
    }

    #[test]
    fn running_system_reports_a_product_version_and_zone_name() {
        assert!(macos_major_version().unwrap() >= 10);
        assert!(system_time_zone_name().is_some());
    }
}
