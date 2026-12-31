//! Account for the directory entries that a Windows root rebind would keep.

use std::cmp::Ordering;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Directory,
    File,
    ReparsePoint,
}

#[derive(Debug, PartialEq, Eq)]
enum DirectoryRefusal<'a> {
    ReparsePoint,
    Unaccounted {
        missing: Vec<&'a str>,
        unlisted: Vec<&'a str>,
    },
}

fn account_directories<'a>(
    recorded: &[&'a str],
    entries: &[(&'a str, EntryKind)],
    order: impl Fn(&str, &str) -> Ordering,
) -> Result<(), DirectoryRefusal<'a>> {
    if entries
        .iter()
        .any(|(_, kind)| *kind == EntryKind::ReparsePoint)
    {
        return Err(DirectoryRefusal::ReparsePoint);
    }
    let mut directories: Vec<_> = entries
        .iter()
        .filter_map(|(name, kind)| (*kind == EntryKind::Directory).then_some(*name))
        .collect();
    let mut recorded = recorded.to_vec();
    recorded.sort_unstable_by(|a, b| order(a, b));
    directories.sort_unstable_by(|a, b| order(a, b));
    let unmatched = |wanted: &[&'a str], candidates: &[&'a str]| -> Vec<&'a str> {
        wanted
            .iter()
            .copied()
            .filter(|name| {
                let first = candidates.partition_point(|candidate| order(candidate, name).is_lt());
                let matches = |index| {
                    candidates
                        .get(index)
                        .is_some_and(|candidate: &&str| order(candidate, name).is_eq())
                };
                !matches(first) || matches(first + 1)
            })
            .collect()
    };
    let missing = unmatched(&recorded, &directories);
    let unlisted = unmatched(&directories, &recorded);
    if missing.is_empty() && unlisted.is_empty() {
        Ok(())
    } else {
        Err(DirectoryRefusal::Unaccounted { missing, unlisted })
    }
}

#[cfg(windows)]
pub(crate) mod native;
#[cfg(all(windows, windows_agent_browser_reviewed))]
pub(crate) use native::descriptor_parts;
#[cfg(windows)]
pub use native::WindowsRebindReport;

#[cfg(windows)]
pub(crate) fn is_private_staging_name(name: &str, target: &str) -> bool {
    let nonce = name
        .strip_prefix('.')
        .and_then(|name| name.strip_prefix(target))
        .and_then(|name| name.strip_prefix(".ck-")?.strip_suffix(".tmp"));
    // The exclusive writer formats a 128-bit nonce as 32 lowercase hex digits.
    nonce.is_some_and(|nonce| {
        nonce.len() == 32
            && nonce
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

#[cfg(test)]
mod decision_tests {
    use super::*;

    fn order(a: &str, b: &str) -> Ordering {
        a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase())
    }

    #[test]
    fn names_missing_and_unlisted_directories_but_ignores_plain_files() {
        let entries = [
            ("ONE", EntryKind::Directory),
            ("extra", EntryKind::Directory),
            ("desktop.ini", EntryKind::File),
            ("missing", EntryKind::File),
        ];
        assert_eq!(
            account_directories(&["one", "missing"], &entries, order),
            Err(DirectoryRefusal::Unaccounted {
                missing: vec!["missing"],
                unlisted: vec!["extra"],
            })
        );
        assert_eq!(account_directories(&["one"], &entries[0..1], order), Ok(()));
    }

    #[test]
    fn reparses_refuse_even_when_all_recorded_directories_exist() {
        assert_eq!(
            account_directories(
                &["one"],
                &[
                    ("one", EntryKind::Directory),
                    ("link", EntryKind::ReparsePoint)
                ],
                order,
            ),
            Err(DirectoryRefusal::ReparsePoint)
        );
    }
}
