use super::{FileIdentity, ShortcutFields};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MAX_AGE: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Reading {
    pub(super) identity: FileIdentity,
    pub(super) size: u64,
    pub(super) last_write: u64,
    pub(super) change_time: i64,
}

#[derive(Default)]
pub(super) struct ShortcutCache {
    entries: HashMap<FileIdentity, ShortcutFields>,
}

impl ShortcutCache {
    fn fields(
        &mut self,
        _path: &Path,
        reading: Option<Reading>,
        _now: Instant,
        parse: impl FnOnce() -> io::Result<ShortcutFields>,
    ) -> io::Result<ShortcutFields> {
        let fields = parse()?;
        if let Some(reading) = reading {
            self.entries.insert(reading.identity, fields.clone());
        }
        Ok(fields)
    }

    fn retain(&mut self, _now: Instant, _present: Option<&HashSet<&Path>>) {}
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
