use std::io;
use std::path::PathBuf;

use cerebellum_core::format_floor::{DurableFormat, FormatFloor};
use serde::{Deserialize, Serialize};

const FILE: &str = "grant-revokes-unread.json";
pub(crate) const FORMAT: DurableFormat = DurableFormat::new("grant-revokes-unread", 1);
const MAX_MARKS: usize = 64;
const MAX_ID_BYTES: usize = 128;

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

/// A removal the previous reader could not interpret. An absent identifier
/// cannot be matched to a later delivery; only a different reader can clear it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Unread {
    build: Build,
    revoke_id: Option<String>,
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
    /// `None` means the file could not be read and must not be overwritten.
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
            Ok(path) => Self::open(path, Build::current()),
            Err(_) => Self {
                unread: None,
                ..Self::default()
            },
        }
    }

    fn open(path: PathBuf, build: Build) -> Self {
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
        Self {
            path: Some(path),
            build,
            unread,
            dirty: false,
        }
    }

    #[cfg(all(test, unix))]
    pub(super) fn for_test(path: PathBuf, revision: &str) -> Self {
        Self::open(
            path,
            Build {
                revision: revision.to_owned(),
                ..Build::current()
            },
        )
    }

    pub(super) fn blocking(&self) -> bool {
        self.dirty || self.unread.as_ref().is_none_or(|unread| !unread.is_empty())
    }

    pub(super) fn could_clear_after_reading(&self) -> bool {
        self.unread
            .as_ref()
            .is_some_and(|unread| unread.iter().any(|mark| self.build.can_retry(&mark.build)))
    }

    pub(super) fn note(&mut self, id: Option<String>) -> io::Result<()> {
        let Some(mut unread) = self.unread.clone() else {
            return Err(io::Error::other(
                "the mark for unread removals cannot be read",
            ));
        };
        let mut mark = Unread {
            build: self.build.clone(),
            revoke_id: id.filter(|id| valid_id(id)),
        };
        if unread.contains(&mark)
            || unread
                .iter()
                .any(|known| known.build == self.build && known.revoke_id.is_none())
        {
            return if self.dirty {
                self.save(unread)
            } else {
                Ok(())
            };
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

    pub(super) fn clear_after_reading(&mut self) -> io::Result<()> {
        // A different build also clears marks for removals that expired in the queue.
        self.clear(|build, mark| build.can_retry(&mark.build))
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
                FormatFloor::governing(path)
                    .raise(FORMAT)
                    .map_err(io::Error::other)?;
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

    fn build(revision: &str) -> Build {
        Build {
            version: [0, 1, 0],
            revision: revision.to_owned(),
        }
    }

    #[test]
    fn an_unread_removal_still_blocks_earlier_approvals_after_a_restart() {
        let scratch = cortexkit_test_support::ScratchDir::new("cerebellum-unread-removal");
        let path = scratch.join(FILE);
        let current = build("original");
        let first = FirstDrain::with_marks(Marks::open(path.clone(), current.clone()));
        first.unapplied(Some("removal-one".into())).unwrap();
        first.unapplied(Some("removal-two".into())).unwrap();
        drop(first);

        let restarted = FirstDrain::with_marks(Marks::open(path.clone(), current));
        assert!(!restarted.ready());
        assert!(!restarted.finish_reading().unwrap());
        restarted.remove_mark("different-removal").unwrap();
        restarted.remove_mark("removal-one").unwrap();
        assert!(!restarted.finish_reading().unwrap());
        assert!(path.exists());
        restarted.remove_mark("removal-two").unwrap();
        assert!(
            !restarted.ready(),
            "other deliveries could still be waiting"
        );
        assert!(restarted.finish_reading().unwrap());
        assert!(restarted.ready());
        assert!(!path.exists());
    }

    #[test]
    fn a_different_build_at_the_same_version_clears_the_mark_after_reading_the_queue() {
        let scratch = cortexkit_test_support::ScratchDir::new("cerebellum-unread-upgrade");
        let path = scratch.join(FILE);
        let first = FirstDrain::with_marks(Marks::open(path.clone(), build("original")));
        first.unapplied(None).unwrap();
        drop(first);

        let upgraded = FirstDrain::with_marks(Marks::open(path.clone(), build("next")));
        assert!(!upgraded.ready());
        assert!(upgraded.check_queue());
        assert!(upgraded.finish_reading().unwrap());
        assert!(upgraded.ready());
        assert!(!path.exists());
    }

    #[test]
    fn an_unreadable_mark_is_neither_ignored_nor_overwritten() {
        let scratch = cortexkit_test_support::ScratchDir::new("cerebellum-unread-mark");
        let path = scratch.join(FILE);
        let bytes = b"{\"version\":99,\"unread\":[]}";
        std::fs::write(&path, bytes).unwrap();
        let drain = FirstDrain::with_marks(Marks::open(path.clone(), build("current")));
        assert!(!drain.ready());
        assert!(!drain.finish_reading().unwrap());
        assert!(drain.unapplied(None).is_err());
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
}
