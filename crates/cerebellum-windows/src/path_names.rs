use std::{cmp::Ordering, io};

/// Compare two long names using Windows' case-insensitive ordinal order.
/// Callers supply how to read the long names so a held namespace need not be
/// reopened by path. If either reading fails, no comparison is made.
#[cfg(windows)]
pub fn read_normalized_path_order(
    requested: impl FnOnce() -> io::Result<String>,
    observed: impl FnOnce() -> io::Result<String>,
) -> io::Result<Ordering> {
    read_order_with(requested, observed, crate::profile_fs::path_order)
}

/// The long form of `path`: `GetLongPathNameW`, which replaces each 8.3
/// short name in it with the directory entry's long name. It looks names up
/// in their folders and reads no file's contents.
#[cfg(windows)]
pub fn long_path_name(path: &str) -> io::Result<String> {
    use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
    if path.contains('\0') {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let input: Vec<u16> = path.encode_utf16().chain([0]).collect();
    // The longest path Windows accepts, plus its terminator.
    let mut wide = vec![0u16; 32_768];
    // The input is NUL-terminated and the output buffer has the supplied capacity.
    let len =
        unsafe { GetLongPathNameW(input.as_ptr(), wide.as_mut_ptr(), wide.len() as u32) } as usize;
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    if len >= wide.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    String::from_utf16(&wide[..len]).map_err(io::Error::other)
}

fn read_order_with(
    requested: impl FnOnce() -> io::Result<String>,
    observed: impl FnOnce() -> io::Result<String>,
    ordinal_order: impl FnOnce(&str, &str) -> Option<Ordering>,
) -> io::Result<Ordering> {
    ordinal_order(&requested()?, &observed()?).ok_or_else(|| io::ErrorKind::InvalidData.into())
}

#[cfg(test)]
const REQUIRE_PATH_FIXTURES: &str = "CEREBELLUM_REQUIRE_WINDOWS_PATH_FIXTURES";

#[cfg(all(test, windows))]
pub(crate) fn skip_path_fixture(fixture: &str, reason: &str) {
    skip_or_fail_fixture(
        std::env::var_os(REQUIRE_PATH_FIXTURES).as_deref(),
        fixture,
        reason,
    );
}

#[cfg(test)]
fn skip_or_fail_fixture(required: Option<&std::ffi::OsStr>, fixture: &str, reason: &str) {
    assert!(
        required != Some(std::ffi::OsStr::new("1")),
        "{fixture} fixture unavailable: {reason} ({REQUIRE_PATH_FIXTURES}=1)"
    );
    eprintln!("skipping {fixture} test: {reason}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    #[should_panic(expected = "8.3 alias fixture unavailable: short name not assigned")]
    fn missing_path_fixture_fails_when_required() {
        skip_or_fail_fixture(
            Some(OsStr::new("1")),
            "8.3 alias",
            "short name not assigned",
        );
    }

    #[test]
    fn missing_path_fixture_can_skip_when_not_required() {
        for value in [None, Some(OsStr::new("0"))] {
            skip_or_fail_fixture(value, "8.3 alias", "short name not assigned");
        }
    }

    #[test]
    fn normalizes_both_name_readings_before_comparison() {
        let short_parent = r"C:\PROGRA~1\Google Chrome\chrome.exe";
        let short_child = r"C:\Program Files\GOOGLE~1\chrome.exe";
        let long = r"C:\Program Files\Google Chrome\chrome.exe";
        let normalize = |name| match name {
            name if name == short_parent || name == short_child => Ok(long.to_owned()),
            _ => Err(io::ErrorKind::NotFound.into()),
        };
        assert_ne!(short_parent, short_child);
        assert_eq!(
            read_order_with(
                || normalize(short_parent),
                || normalize(short_child),
                |left, right| Some(left.cmp(right)),
            )
            .unwrap(),
            Ordering::Equal
        );
    }

    #[test]
    fn a_failed_name_reading_never_reaches_the_comparator() {
        for fail_requested in [false, true] {
            let read = |fail| {
                if fail {
                    Err(io::ErrorKind::NotFound.into())
                } else {
                    Ok(r"C:\chroME.exe".to_owned())
                }
            };
            let failure = read_order_with(
                || read(fail_requested),
                || read(!fail_requested),
                |_, _| panic!("the name could not be normalized"),
            );
            assert_eq!(failure.unwrap_err().kind(), io::ErrorKind::NotFound);
        }
    }
}
