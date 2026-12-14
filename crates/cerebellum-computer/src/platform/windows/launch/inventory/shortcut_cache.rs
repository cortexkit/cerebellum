use super::{FileIdentity, ShortcutFields, MAX_ENTRIES};
use cerebellum_windows::{desk_note, file_change_time, file_identity};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MAX_AGE: Duration = Duration::from_secs(10 * 60);
const MAX_CACHED_FIELD_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Reading {
    identity: FileIdentity,
    size: u64,
    last_write: u64,
    change_time: i64,
}

impl Reading {
    pub(super) fn read(file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            identity: file_identity(file)?,
            size: metadata.len(),
            last_write: metadata.last_write_time(),
            change_time: file_change_time(file)?,
        })
    }
}

struct ParsedShortcut {
    path: PathBuf,
    reading: Reading,
    observed: Instant,
    fields: ShortcutFields,
}

#[derive(Default)]
pub(super) struct ShortcutCache {
    entries: HashMap<FileIdentity, ParsedShortcut>,
}

impl ShortcutCache {
    pub(super) fn fields(
        &mut self,
        path: &Path,
        reading: Option<Reading>,
        now: Instant,
        parse: impl FnOnce() -> io::Result<ShortcutFields>,
    ) -> io::Result<ShortcutFields> {
        let Some(reading) = reading else {
            desk_note!("installed.shortcut.cache", "metadata unavailable; parsing");
            return parse();
        };
        if let Some(entry) = self.entries.get(&reading.identity) {
            // A hard link at another path need not have the same relative target.
            if entry.path.as_os_str() == path.as_os_str()
                && entry.reading == reading
                && now.duration_since(entry.observed) < MAX_AGE
            {
                desk_note!("installed.shortcut.cache", "hit");
                return Ok(entry.fields.clone());
            }
            self.entries.remove(&reading.identity);
        }
        desk_note!("installed.shortcut.cache", "miss; parsing");
        let fields = parse()?;
        // Oversized fields get the same admission checks but are not retained.
        if self.entries.len() < MAX_ENTRIES
            && fields.target.as_os_str().len() + fields.arguments.len() <= MAX_CACHED_FIELD_BYTES
        {
            self.entries.insert(
                reading.identity,
                ParsedShortcut {
                    path: path.to_owned(),
                    reading,
                    observed: now,
                    fields: fields.clone(),
                },
            );
        }
        Ok(fields)
    }

    pub(super) fn retain(&mut self, now: Instant, present: Option<&HashSet<&Path>>) {
        self.entries.retain(|_, entry| {
            now.duration_since(entry.observed) < MAX_AGE
                && present.is_none_or(|present| present.contains(entry.path.as_path()))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading() -> Reading {
        let file = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
        Reading {
            identity: cerebellum_windows::file_identity(&file).unwrap(),
            size: 128,
            last_write: 1,
            change_time: 2,
        }
    }

    fn fields(target: &str) -> ShortcutFields {
        ShortcutFields {
            target: target.into(),
            arguments: Default::default(),
        }
    }

    const LINK: &str = r"C:\fixtures\Example.lnk";

    #[test]
    fn unchanged_shortcut_skips_a_second_com_load() {
        let mut cache = ShortcutCache::default();
        let reading = reading();
        let now = Instant::now();
        let path = Path::new(LINK);
        let original = fields(r"C:\fixtures\original.exe");
        cache
            .fields(path, Some(reading), now, || Ok(original.clone()))
            .unwrap();
        let loaded = cache
            .fields(path, Some(reading), now, || {
                panic!("loaded an unchanged shortcut")
            })
            .unwrap();
        assert_eq!(loaded, original);
    }

    #[test]
    fn changed_shortcut_change_time_forces_a_new_com_load() {
        let mut cache = ShortcutCache::default();
        let mut reading = reading();
        let now = Instant::now();
        let path = Path::new(LINK);
        cache
            .fields(path, Some(reading), now, || {
                Ok(fields(r"C:\fixtures\original.exe"))
            })
            .unwrap();
        reading.change_time += 1;
        let updated = fields(r"C:\fixtures\updated.exe");
        let loaded = cache
            .fields(path, Some(reading), now, || Ok(updated.clone()))
            .unwrap();
        assert_eq!(loaded, updated);
    }

    #[test]
    fn shortcut_cache_age_is_measured_from_parse_not_last_hit() {
        let mut cache = ShortcutCache::default();
        let reading = reading();
        let now = Instant::now();
        let path = Path::new(LINK);
        cache
            .fields(path, Some(reading), now, || {
                Ok(fields(r"C:\fixtures\original.exe"))
            })
            .unwrap();
        cache
            .fields(
                path,
                Some(reading),
                now + MAX_AGE - Duration::from_secs(1),
                || panic!("loaded a shortcut before the age bound"),
            )
            .unwrap();
        let updated = fields(r"C:\fixtures\updated.exe");
        let loaded = cache
            .fields(path, Some(reading), now + MAX_AGE, || Ok(updated.clone()))
            .unwrap();
        assert_eq!(loaded, updated);
    }

    #[test]
    fn shortcut_absent_from_complete_walk_is_dropped() {
        let mut cache = ShortcutCache::default();
        let reading = reading();
        let now = Instant::now();
        let path = Path::new(LINK);
        cache
            .fields(path, Some(reading), now, || {
                Ok(fields(r"C:\fixtures\original.exe"))
            })
            .unwrap();
        cache.retain(now, None);
        assert!(
            cache.entries.contains_key(&reading.identity),
            "partial walk proved absence"
        );
        cache.retain(now, Some(&HashSet::new()));
        assert!(
            !cache.entries.contains_key(&reading.identity),
            "missing file was retained"
        );
    }
}
