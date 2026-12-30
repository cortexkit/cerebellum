use super::*;
use std::sync::Arc;
use std::time::SystemTime;

pub(super) type DesktopFiles = Arc<[(String, PathBuf)]>;

/// A session's one most recent complete discovery, bounded by the normal scan
/// entry and byte limits. It stores neither open files nor the results of launch checks.
#[derive(Default)]
pub struct DiscoveryCache {
    slot: Mutex<Option<(String, Arc<CachedScan>)>>,
}

impl DiscoveryCache {
    pub fn resolve(
        &self,
        reader: &IdentityReader,
        env: &Environment,
        target: &str,
        stopped: &dyn Fn() -> bool,
        program_policy: ProgramPolicy,
    ) -> Result<Snapshot, LaunchRefusal> {
        self.resolve_scanned(reader, env, target, &mut Scan::new(stopped), program_policy)
    }

    pub(super) fn resolve_scanned(
        &self,
        reader: &IdentityReader,
        env: &Environment,
        target: &str,
        scan: &mut Scan<'_>,
        program_policy: ProgramPolicy,
    ) -> Result<Snapshot, LaunchRefusal> {
        self.with_scan(env, scan, |scan| {
            super::resolve_scanned(reader, env, target, scan, program_policy)
        })
    }

    pub fn running_names(
        &self,
        reader: &IdentityReader,
        env: &Environment,
        apps: &[&VerifiedApp],
        stopped: &dyn Fn() -> bool,
        program_policy: ProgramPolicy,
    ) -> Result<Vec<Vec<DesktopName>>, LaunchRefusal> {
        let mut scan = Scan::new(stopped);
        self.with_scan(env, &mut scan, |scan| {
            let root = open_path(Path::new("/")).map_err(|_| AppIdentityUnproven)?;
            super::running_names_at(reader, &root, env, apps, scan, program_policy)
        })
    }

    fn with_scan<T>(
        &self,
        env: &Environment,
        scan: &mut Scan<'_>,
        read: impl FnOnce(&mut Scan<'_>) -> Result<T, LaunchRefusal>,
    ) -> Result<T, LaunchRefusal> {
        let dirs = data_dirs(env);
        let cached = self.slot.lock().ok().and_then(|slot| {
            let (cached_dirs, cached) = slot.as_ref()?;
            (cached_dirs == dirs).then(|| Arc::clone(cached))
        });
        if let Some(cached) = cached {
            if cached.still_current(scan)? {
                scan.cached = Some(cached);
            }
        }
        if scan.cached.is_none() {
            scan.capture = Capture::new();
        }

        let result = read(scan);
        if scan.finished {
            scan.check()?;
            if let Some(capture) = scan.capture.take() {
                if let Ok(mut slot) = self.slot.lock() {
                    *slot = Some((dirs.to_owned(), Arc::new(capture.readings)));
                }
            }
        }
        result
    }
}

#[derive(Clone)]
pub(super) struct ParsedEntry {
    pub(super) name: Option<String>,
    pub(super) hidden: bool,
    pub(super) flatpak: bool,
    pub(super) key: ImageKey,
    pub(super) exec: Option<PathBuf>,
}

impl ParsedEntry {
    pub(super) fn parse(entry: &Entry) -> Self {
        let fields = fields(&entry.bytes);
        Self {
            name: fields.get("Name").and_then(|name| unescape(name)),
            hidden: flag(&fields, "Hidden") || flag(&fields, "NoDisplay"),
            flatpak: fields.contains_key("X-Flatpak"),
            key: entry.key,
            exec: fields
                .get("Exec")
                .and_then(|line| exec_line(line).ok())
                .map(|(path, _)| path),
        }
    }
}

#[derive(Default)]
pub(super) struct CachedScan {
    // None records an applications root that did not exist, not a failed stat
    // of a directory whose contents were used.
    pub(super) directories: Vec<(PathBuf, Option<ImageKey>)>,
    pub(super) files: BTreeMap<PathBuf, DesktopFiles>,
    pub(super) entries: BTreeMap<PathBuf, ParsedEntry>,
}

impl CachedScan {
    fn still_current(&self, scan: &Scan<'_>) -> Result<bool, LaunchRefusal> {
        for (path, expected) in &self.directories {
            scan.check()?;
            let matches = match (fs::metadata(path), expected) {
                (Ok(meta), Some(key)) => meta.is_dir() && image_key(&meta) == *key,
                (Err(error), None) => error.kind() == io::ErrorKind::NotFound,
                _ => false,
            };
            if !matches {
                return Ok(false);
            }
        }
        for (path, entry) in &self.entries {
            scan.check()?;
            if !fs::metadata(path).is_ok_and(|meta| meta.is_file() && image_key(&meta) == entry.key)
            {
                return Ok(false);
            }
        }
        scan.check()?;
        Ok(true)
    }
}

pub(super) struct Capture {
    start_second: i64,
    pub(super) readings: CachedScan,
}

impl Capture {
    fn new() -> Option<Self> {
        let start = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()?;
        Some(Self {
            start_second: start.as_secs().try_into().ok()?,
            readings: CachedScan::default(),
        })
    }

    pub(super) fn predates_scan(&self, key: ImageKey) -> bool {
        // A coarse filesystem clock can put a concurrent edit in the same
        // mtime tick. Don't retain a scan that observed a same-second write.
        // An older timestamp on a filesystem with ticks longer than a second
        // can still hide an edit within that tick; launch checks run afresh.
        key.mtime.0 < self.start_second
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    struct Fixture {
        root: PathBuf,
        cache: DiscoveryCache,
        reader: IdentityReader,
    }

    impl Fixture {
        fn new(case: &str) -> Self {
            let root =
                Path::new("/tmp").join(format!("ck-entry-cache-{case}-{}", std::process::id()));
            fs::create_dir(&root).unwrap();
            fs::create_dir(root.join("applications")).unwrap();
            Self {
                root,
                cache: DiscoveryCache::default(),
                reader: IdentityReader::new().unwrap(),
            }
        }

        fn applications(&self) -> PathBuf {
            self.root.join("applications")
        }

        fn entry(&self, relative: &str) -> PathBuf {
            let path = self.applications().join(relative);
            fs::write(&path, "[Desktop Entry]\nName=Fixture\nType=Application\n").unwrap();
            pin_mtime(&path, 100);
            pin_mtime(path.parent().unwrap(), 100);
            path
        }

        fn resolve(&self, byte_budget: u64) -> (LaunchRefusal, usize) {
            let env = Environment::from([(
                "XDG_DATA_DIRS".into(),
                format!(
                    "{}:{}",
                    self.root.display(),
                    self.root.join("absent").display()
                ),
            )]);
            let mut scan = Scan {
                remaining_bytes: byte_budget,
                ..Scan::new(&|| false)
            };
            // These /tmp entries aren't launchable, so resolve exercises the
            // discovery path without depending on installed packages or spawning.
            let refusal = self.cache.resolve_scanned(
                &self.reader,
                &env,
                "Fixture",
                &mut scan,
                super::super::tests::no_program_expected,
            );
            (refusal.err().unwrap(), scan.reads)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.root).unwrap();
        }
    }

    fn pin_mtime(path: &Path, nanos: u32) {
        File::open(path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::new(1_000_000_000, nanos))
            .unwrap();
    }

    #[test]
    fn second_launch_resolution_reuses_parsed_entries_until_an_entry_is_touched_or_added() {
        let fixture = Fixture::new("touch-add");
        let entry = fixture.entry("first.desktop");
        let nested = fixture.applications().join("nested");
        fs::create_dir(&nested).unwrap();
        fixture.entry("nested/second.desktop");
        pin_mtime(&fixture.applications(), 100);

        assert_eq!(
            fixture.resolve(DISCOVERY_BYTES),
            (LaunchRefusal::NotInstalled, 2)
        );
        assert_eq!(
            fixture.resolve(DISCOVERY_BYTES),
            (LaunchRefusal::NotInstalled, 0)
        );

        // A file touch doesn't change its parent directory's mtime.
        let parent_key = image_key(&fs::metadata(fixture.applications()).unwrap());
        pin_mtime(&entry, 200);
        assert_eq!(
            image_key(&fs::metadata(fixture.applications()).unwrap()),
            parent_key
        );
        assert_eq!(
            fixture.resolve(DISCOVERY_BYTES),
            (LaunchRefusal::NotInstalled, 2)
        );
        assert_eq!(
            fixture.resolve(DISCOVERY_BYTES),
            (LaunchRefusal::NotInstalled, 0)
        );

        fixture.entry("nested/added.desktop");
        pin_mtime(&nested, 200);
        assert_eq!(
            fixture.resolve(DISCOVERY_BYTES),
            (LaunchRefusal::NotInstalled, 3)
        );
        assert_eq!(
            fixture.resolve(DISCOVERY_BYTES),
            (LaunchRefusal::NotInstalled, 0)
        );
    }

    #[test]
    fn replacing_a_directory_at_the_same_path_and_mtime_discards_the_scan() {
        let fixture = Fixture::new("swapped");
        let entry = fixture.root.join("shared.desktop");
        fs::write(&entry, "[Desktop Entry]\nName=Fixture\n").unwrap();
        pin_mtime(&entry, 100);
        let dir = fixture.applications();
        let next = fixture.root.join("next");
        fs::create_dir(&next).unwrap();
        for root in [&dir, &next] {
            std::os::unix::fs::symlink(&entry, root.join("first.desktop")).unwrap();
            pin_mtime(root, 100);
        }
        assert_eq!(
            fixture.resolve(DISCOVERY_BYTES),
            (LaunchRefusal::NotInstalled, 1)
        );
        assert_eq!(
            fixture.resolve(DISCOVERY_BYTES),
            (LaunchRefusal::NotInstalled, 0)
        );

        // The entry still points to the same file, and the directory at that
        // path has the same mtime, but no longer the same inode.
        let original = image_key(&fs::metadata(&dir).unwrap());
        fs::rename(&dir, fixture.root.join("old")).unwrap();
        fs::rename(&next, &dir).unwrap();
        let replacement = image_key(&fs::metadata(&dir).unwrap());
        assert_eq!(replacement.mtime, original.mtime);
        assert_ne!(replacement.ino, original.ino);
        assert_eq!(
            fixture.resolve(DISCOVERY_BYTES),
            (LaunchRefusal::NotInstalled, 1)
        );
        assert_eq!(
            fixture.resolve(DISCOVERY_BYTES),
            (LaunchRefusal::NotInstalled, 0)
        );
    }

    #[test]
    fn skipped_and_over_budget_entries_prevent_reuse() {
        let fixture = Fixture::new("incomplete");
        let first = fixture.entry("first.desktop");
        let bad = fixture.applications().join("unreadable.desktop");
        std::os::unix::fs::symlink(fixture.applications(), &bad).unwrap();
        pin_mtime(&fixture.applications(), 100);
        for _ in 0..2 {
            assert_eq!(
                fixture.resolve(DISCOVERY_BYTES),
                (LaunchRefusal::NotInstalled, 2)
            );
        }

        fs::remove_file(bad).unwrap();
        fixture.entry("second.desktop");
        let budget = fs::metadata(first).unwrap().len();
        for _ in 0..2 {
            assert_eq!(fixture.resolve(budget), (INCOMPLETE_SCAN, 2));
        }
        assert_eq!(
            fixture.resolve(DISCOVERY_BYTES),
            (LaunchRefusal::NotInstalled, 2)
        );
        assert_eq!(
            fixture.resolve(DISCOVERY_BYTES),
            (LaunchRefusal::NotInstalled, 0)
        );
    }
}
