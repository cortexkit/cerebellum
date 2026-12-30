use std::io;
use std::path::PathBuf;
use std::time::Duration;

use cerebellum_core::format_floor::DurableFormat;
use serde::{Deserialize, Serialize};

const FILE: &str = "grant-revokes-unread.json";
pub const FORMAT: DurableFormat = DurableFormat::new("grant-revokes-unread", 1);
const MAX_MARKS: usize = 64;
const MAX_ID_BYTES: usize = 128;
const MAX_AGE_MS: u64 = 8 * 24 * 60 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Build {
    version: [u64; 3],
    revision: String,
}

impl Build {
    fn current() -> Self {
        Self {
            version: [
                env!("CARGO_PKG_VERSION_MAJOR"),
                env!("CARGO_PKG_VERSION_MINOR"),
                env!("CARGO_PKG_VERSION_PATCH"),
            ]
            .map(|part| part.parse().expect("Cargo package version component")),
            revision: env!("CEREBELLUM_BUILD_REV").to_owned(),
        }
    }

    fn can_retry(&self, earlier: &Self) -> bool {
        self.version > earlier.version
            || (self.version == earlier.version
                && self.revision != earlier.revision
                && self.revision != "unknown"
                && earlier.revision != "unknown")
    }
}

/// A removal the reader could not interpret. An absent identifier cannot be
/// matched to a later delivery, but the mark can still expire.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Unread {
    build: Build,
    revoke_id: Option<String>,
    marked_at_ms: u64,
}

impl Unread {
    fn time_until_expiry(&self, now: u64) -> Duration {
        // A clock set back by days must not keep the mark for years. Expiry
        // still needs confirmation that the server has no removal waiting.
        Duration::from_millis(MAX_AGE_MS.saturating_sub(now.abs_diff(self.marked_at_ms)))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct File {
    version: u64,
    unread: Vec<Unread>,
}

pub(super) struct Marks {
    path: Option<PathBuf>,
    build: Build,
    /// `None` means the old file could neither be read nor safely set aside.
    unread: Option<Vec<Unread>>,
    dirty: bool,
}

impl Default for Marks {
    fn default() -> Self {
        Self {
            path: None,
            build: Build::current(),
            unread: Some(Vec::new()),
            dirty: false,
        }
    }
}

impl Marks {
    pub(super) fn production() -> Self {
        match cerebellum_core::journal::journal_data_path(FILE) {
            Ok(path) => Self::open(
                path,
                Build::current(),
                cerebellum_core::runtime::clock::wall_clock_ms(),
            ),
            Err(_) => Self {
                unread: None,
                ..Self::default()
            },
        }
    }

    fn open(path: PathBuf, build: Build, now: u64) -> Self {
        let unread = match crate::permission_files::read(&path) {
            Ok(bytes) => serde_json::from_slice::<File>(&bytes)
                .ok()
                .filter(|file| {
                    file.version == FORMAT.version
                        && !file.unread.is_empty()
                        && file.unread.len() <= MAX_MARKS
                        && file
                            .unread
                            .iter()
                            .all(|mark| mark.revoke_id.as_deref().is_none_or(valid_id))
                })
                .map(|file| file.unread),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Some(Vec::new()),
            Err(_) => None,
        };
        let mut marks = Self {
            path: Some(path),
            build,
            unread,
            dirty: false,
        };
        if marks.unread.is_none() {
            marks.recover_unreadable(now);
        }
        marks
    }

    fn recover_unreadable(&mut self, now: u64) {
        let path = self.path.as_ref().expect("opened mark file");
        // Keep the unreadable file before replacing it, so a stopped process
        // never leaves a gap with no mark on disk.
        let mut nonce = [0; 16];
        if crate::permission_files::check(path).is_err()
            || getrandom::getrandom(&mut nonce).is_err()
            || std::fs::hard_link(
                path,
                path.with_extension(format!("{:032x}.unreadable", u128::from_be_bytes(nonce))),
            )
            .is_err()
        {
            return;
        }
        self.unread = Some(Vec::new());
        let _ = self.note(None, now);
    }

    #[cfg(all(any(test, permission_fixtures), unix))]
    pub(super) fn for_test(path: PathBuf, revision: &str) -> Self {
        Self::open(
            path,
            Build {
                revision: revision.to_owned(),
                ..Build::current()
            },
            cerebellum_core::runtime::clock::wall_clock_ms(),
        )
    }

    pub(super) fn blocking(&self) -> bool {
        self.dirty || self.unread.as_ref().is_none_or(|unread| !unread.is_empty())
    }

    pub(super) fn time_until_check(&self, now: u64) -> Option<Duration> {
        self.unread
            .as_ref()?
            .iter()
            .map(|mark| {
                if self.build.can_retry(&mark.build) {
                    Duration::ZERO
                } else {
                    mark.time_until_expiry(now)
                }
            })
            .min()
    }

    pub(super) fn note(&mut self, id: Option<String>, now: u64) -> io::Result<()> {
        let Some(mut unread) = self.unread.clone() else {
            return Err(io::Error::other(
                "the mark for unread removals cannot be read",
            ));
        };
        let mut mark = Unread {
            build: self.build.clone(),
            revoke_id: id.filter(|id| valid_id(id)),
            marked_at_ms: now,
        };
        let known_here = |known: &Unread| known.build == self.build;
        if mark.revoke_id.is_some()
            && unread.iter().any(|known| {
                known_here(known)
                    && (known.revoke_id == mark.revoke_id || known.revoke_id.is_none())
            })
        {
            return if self.dirty {
                self.save(unread)
            } else {
                Ok(())
            };
        }
        if mark.revoke_id.is_none() {
            // An unidentifiable delivery could be new, not a repeat.
            unread.retain(|known| !known_here(known) || known.revoke_id.is_some());
        }
        if unread.len() >= MAX_MARKS {
            // A bounded file still remembers that this build did not understand
            // everything, even when it cannot keep each identifier separately.
            unread.retain(|known| known.build != self.build);
            if unread.len() >= MAX_MARKS {
                self.dirty = true;
                return Err(io::Error::other(
                    "too many builds left unread removal marks",
                ));
            }
            mark.revoke_id = None;
        }
        unread.push(mark);
        // Keep the mark in memory even if its write fails. The unread event
        // remains unacknowledged, so a restart can still find it in the queue.
        self.unread = Some(unread.clone());
        self.dirty = true;
        self.save(unread)
    }

    pub(super) fn clear_applied(&mut self, id: &str) -> io::Result<()> {
        self.clear(|_, mark| mark.revoke_id.as_deref() == Some(id))
    }

    pub(super) fn clear_after_reading(&mut self, now: u64) -> io::Result<()> {
        self.clear(|build, mark| {
            build.can_retry(&mark.build) || mark.time_until_expiry(now).is_zero()
        })
    }

    fn clear(&mut self, remove: impl Fn(&Build, &Unread) -> bool) -> io::Result<()> {
        let Some(mut next) = self.unread.clone() else {
            return Ok(());
        };
        let count = next.len();
        next.retain(|mark| !remove(&self.build, mark));
        if next.len() != count {
            self.save(next)?;
        }
        Ok(())
    }

    fn save(&mut self, unread: Vec<Unread>) -> io::Result<()> {
        if let Some(path) = self.path.as_ref() {
            crate::permission_files::check(path)?;
            if unread.is_empty() {
                match std::fs::remove_file(path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
                #[cfg(not(windows))]
                if let Some(directory) = path.parent() {
                    cerebellum_core::private_fs::sync_directory(directory)?;
                }
            } else {
                let bytes = serde_json::to_vec(&File {
                    version: FORMAT.version,
                    unread: unread.clone(),
                })?;
                crate::agent_grants::save_private_atomic(path, &bytes)?;
            }
        }
        self.unread = Some(unread);
        self.dirty = false;
        Ok(())
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID_BYTES
}

pub(super) fn unread_id(bytes: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let id = value.get("revoke_id")?.as_str()?;
    (value.get("module")?.as_str()? == "cerebellum" && valid_id(id)).then(|| id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grant_revokes::FirstDrain;

    const NOW: u64 = 10 * MAX_AGE_MS;

    fn build(revision: &str) -> Build {
        Build {
            version: [0, 1, 0],
            revision: revision.to_owned(),
        }
    }

    #[test]
    fn only_a_newer_version_or_another_known_revision_tries_an_unread_removal_again() {
        let version = |version, revision: &str| Build {
            version,
            revision: revision.to_owned(),
        };
        let earlier = version([0, 3, 0], "original");
        for (now, before, expected) in [
            (version([0, 3, 1], "original"), &earlier, true),
            (version([0, 3, 1], "unknown"), &earlier, true),
            (version([0, 3, 0], "next"), &earlier, true),
            (version([0, 3, 0], "original"), &earlier, false),
            (version([0, 3, 0], "unknown"), &earlier, false),
            (
                version([0, 3, 0], "next"),
                &version([0, 3, 0], "unknown"),
                false,
            ),
            (version([0, 2, 9], "next"), &earlier, false),
        ] {
            assert_eq!(now.can_retry(before), expected, "{now:?} after {before:?}");
        }
    }

    #[test]
    fn an_unread_removal_still_blocks_earlier_approvals_after_a_restart() {
        let scratch = cortexkit_test_support::ScratchDir::new("cerebellum-unread-removal");
        let path = scratch.join(FILE);
        let current = build("original");
        let first = FirstDrain::with_marks(Marks::open(path.clone(), current.clone(), NOW));
        first.unapplied(Some("removal-one".into()), NOW).unwrap();
        first.unapplied(Some("removal-two".into()), NOW).unwrap();
        drop(first);

        let restarted = FirstDrain::with_marks(Marks::open(path.clone(), current, NOW));
        assert!(!restarted.ready());
        assert!(!restarted.finish_reading(NOW).unwrap());
        restarted.remove_mark("different-removal").unwrap();
        restarted.remove_mark("removal-one").unwrap();
        assert!(!restarted.finish_reading(NOW).unwrap());
        assert!(path.exists());
        restarted.remove_mark("removal-two").unwrap();
        assert!(
            !restarted.ready(),
            "other deliveries could still be waiting"
        );
        assert!(restarted.finish_reading(NOW).unwrap());
        assert!(restarted.ready());
        assert!(!path.exists());
    }

    #[test]
    fn a_different_build_at_the_same_version_clears_the_mark_after_reading_the_queue() {
        let scratch = cortexkit_test_support::ScratchDir::new("cerebellum-unread-upgrade");
        let path = scratch.join(FILE);
        let first = FirstDrain::with_marks(Marks::open(path.clone(), build("original"), NOW));
        first.unapplied(None, NOW).unwrap();
        drop(first);

        let upgraded = FirstDrain::with_marks(Marks::open(path.clone(), build("next"), NOW));
        assert!(!upgraded.ready());
        assert!(upgraded.check_queue(NOW));
        assert!(upgraded.finish_reading(NOW).unwrap());
        assert!(upgraded.ready());
        assert!(!path.exists());
    }

    #[test]
    fn an_unreadable_mark_is_preserved_and_starts_a_new_eight_day_wait() {
        let scratch = cortexkit_test_support::ScratchDir::new("cerebellum-unread-mark");
        let path = scratch.join(FILE);
        let bytes = b"{\"version\":99,\"unread\":[]}";
        std::fs::write(&path, bytes).unwrap();
        let drain = FirstDrain::with_marks(Marks::open(path.clone(), build("current"), NOW));
        assert!(!drain.ready());
        assert!(!drain.finish_reading(NOW + MAX_AGE_MS - 1).unwrap());
        assert!(drain.finish_reading(NOW + MAX_AGE_MS).unwrap());
        assert!(!path.exists());
        let backups: Vec<_> = std::fs::read_dir(scratch.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read(&backups[0]).unwrap(), bytes);
    }

    #[test]
    fn a_mark_expires_in_the_same_build_only_after_the_queue_check() {
        for expire_at in [NOW + MAX_AGE_MS, NOW - MAX_AGE_MS] {
            let scratch = cortexkit_test_support::ScratchDir::new("cerebellum-unread-expiry");
            let path = scratch.join(FILE);
            let mut first = Marks::open(path.clone(), build("current"), NOW);
            first.note(Some("removal".into()), NOW).unwrap();
            first.note(Some("removal".into()), NOW + 1000).unwrap();
            let drain = FirstDrain::with_marks(Marks::open(path.clone(), build("current"), NOW));
            assert!(!drain.check_queue(NOW + MAX_AGE_MS - 1));
            assert!(drain.check_queue(expire_at));
            assert!(!drain.ready());
            assert!(drain.finish_reading(expire_at).unwrap());
            assert!(drain.ready());
            assert!(!path.exists());
        }
    }
}
