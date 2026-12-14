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

fn read_order_with(
    requested: impl FnOnce() -> io::Result<String>,
    observed: impl FnOnce() -> io::Result<String>,
    ordinal_order: impl FnOnce(&str, &str) -> Option<Ordering>,
) -> io::Result<Ordering> {
    ordinal_order(&requested()?, &observed()?).ok_or_else(|| io::ErrorKind::InvalidData.into())
}

#[cfg(test)]
mod tests {
    use super::*;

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
