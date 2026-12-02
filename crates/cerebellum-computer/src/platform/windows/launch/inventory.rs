use super::super::identity::{installed_file_principal, shell_image, IdentityError, Principal};
use crate::app_state::source::{InstalledApp, InstalledApps};
use cerebellum_windows::{
    file_identity, lock_image_file, read_shortcut, start_menu_directories, FileIdentity,
    LockedImageFile,
};
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_ENTRIES: usize = 4096;
const VERIFY_TIME: Duration = Duration::from_secs(2);
const RETRY_AFTER: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct FileStamp(FileIdentity, u64);

impl FileStamp {
    fn read(file: &File) -> io::Result<Self> {
        Ok(Self(
            file_identity(file)?,
            file.metadata()?.last_write_time(),
        ))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Candidate {
    title: String,
    entry: PathBuf,
    target: PathBuf,
    stamp: FileStamp,
    shortcut_stamp: FileStamp,
}

/// Evidence pinned to the selected record through consent and dispatch. A
/// concurrent inventory read cannot replace it under the caller's approval.
#[derive(Debug, Eq, PartialEq)]
pub struct InstalledWindowsEntry {
    candidate: Candidate,
    principal: Principal,
    final_path: PathBuf,
}

impl InstalledWindowsEntry {
    pub fn executable_name(&self) -> Option<&str> {
        self.candidate.target.file_name()?.to_str()
    }
}

#[derive(Clone)]
struct ImageFacts {
    principal: Principal,
    original: Option<String>,
}

#[derive(Clone, Debug)]
pub struct UncertainWindowsEntry {
    title: String,
    declared_executable: String,
    resolved_executable: String,
    original: ImageAlias,
}

impl UncertainWindowsEntry {
    fn could_match(
        &self,
        wanted: &str,
        canonical: Option<&Principal>,
        title_matches: impl FnOnce(&str) -> bool,
    ) -> bool {
        match canonical {
            // Until the signer is known, any publisher is possible for the
            // original filename. Unsigned identities use the resolved name.
            Some(Principal::Signed { program, .. }) => self.original.name.as_ref() == Some(program),
            Some(Principal::Unsigned { image_name, .. }) => &self.resolved_executable == image_name,
            Some(Principal::Packaged { .. }) => false,
            None => {
                self.title.trim().eq_ignore_ascii_case(wanted)
                    || self.declared_executable.eq_ignore_ascii_case(wanted)
                    || self.resolved_executable.eq_ignore_ascii_case(wanted)
                    || self
                        .original
                        .name
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case(wanted))
                    || title_matches(&self.title)
            }
        }
    }
}

impl InstalledApps {
    pub fn windows_may_shadow(
        &self,
        wanted: &str,
        canonical: Option<&Principal>,
        title_matches: impl Fn(&str) -> bool,
    ) -> bool {
        !self.complete
            && self.windows_uncertain.as_ref().is_none_or(|entries| {
                entries
                    .iter()
                    .any(|entry| entry.could_match(wanted, canonical, &title_matches))
            })
    }
}

/// A successful read of the executable's OriginalFilename metadata, which
/// can also establish that the field is absent.
#[derive(Clone, Debug)]
struct ImageAlias {
    name: Option<String>,
}

#[derive(Clone)]
enum State {
    Pending(Option<ImageAlias>),
    Read(ImageFacts),
    Blocked,
    Unreadable(Instant, Option<ImageAlias>),
}

type ReadWork = Box<dyn FnOnce() + Send>;

#[derive(Clone)]
pub(crate) struct LaunchInventory {
    cache: Arc<Mutex<HashMap<FileStamp, State>>>,
    verifier: mpsc::SyncSender<Candidate>,
    reader: mpsc::SyncSender<ReadWork>,
    name_blocked: fn(&str) -> bool,
}

impl LaunchInventory {
    pub(crate) fn start(name_blocked: fn(&str) -> bool) -> io::Result<Self> {
        let cache = Arc::new(Mutex::new(HashMap::new()));
        let (verifier, receive) = mpsc::sync_channel::<Candidate>(MAX_ENTRIES);
        let verifier_cache = cache.clone();
        std::thread::Builder::new()
            .name("windows-installed-verifier".into())
            .spawn(move || {
                subc_os::protect_current_thread().unwrap_or_else(|_| std::process::abort());
                while let Ok(entry) = receive.recv() {
                    let end = Instant::now() + VERIFY_TIME;
                    let mut alias = None;
                    let state = match inspect(&entry, end, |name| {
                        alias = Some(ImageAlias {
                            name: name.map(str::to_owned),
                        });
                    }) {
                        Ok((_, _, facts)) => State::Read(facts),
                        Err(IdentityError::Shell) => State::Blocked,
                        Err(error) => {
                            let now = Instant::now();
                            if now >= end || matches!(error, IdentityError::Deadline) {
                                alias = None;
                            }
                            State::Unreadable(now, alias)
                        }
                    };
                    if let Ok(mut cache) = verifier_cache.lock() {
                        if let Some(slot @ State::Pending(_)) = cache.get_mut(&entry.stamp) {
                            *slot = state;
                        }
                    }
                }
            })?;
        let (reader, receive) = mpsc::sync_channel::<ReadWork>(1);
        std::thread::Builder::new()
            .name("windows-installed-reader".into())
            .spawn(move || {
                subc_os::protect_current_thread().unwrap_or_else(|_| std::process::abort());
                while let Ok(read) = receive.recv() {
                    read();
                }
            })?;
        Ok(Self {
            cache,
            verifier,
            reader,
            name_blocked,
        })
    }

    fn read<T: Send + 'static>(
        &self,
        end: Instant,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let (send, receive) = mpsc::sync_channel(1);
        // Do not queue stale reads behind a blocked filesystem or COM call.
        self.reader
            .try_send(Box::new(move || {
                if Instant::now() < end {
                    let _ = send.send(work());
                }
            }))
            .ok()?;
        receive
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .ok()
    }

    pub(in crate::platform::windows) fn listed(&self, timeout: Duration) -> InstalledApps {
        let end = Instant::now() + timeout;
        let inventory = self.clone();
        self.read(end, move || inventory.read_list(end))
            .unwrap_or_default()
    }

    fn read_list(&self, end: Instant) -> InstalledApps {
        let scan_end = end.checked_sub(Duration::from_millis(25)).unwrap_or(end);
        let (entries, complete) = candidates(scan_end);
        self.read_scanned(end, entries, complete)
    }

    fn read_scanned(
        &self,
        end: Instant,
        entries: Vec<(Candidate, PathBuf)>,
        complete: bool,
    ) -> InstalledApps {
        let mut response = InstalledApps {
            apps: Vec::new(),
            complete,
            windows_uncertain: complete.then(Vec::new),
        };
        for (entry, final_path) in entries {
            if Instant::now() >= end {
                record_uncertainty(&mut response, None);
                break;
            }
            if self.blocked(&entry, &final_path, None) {
                continue;
            }
            match self.cached(&entry) {
                Some(State::Read(mut facts)) => {
                    // Hard links can share a file cache record but their
                    // names are entry facts, not a property of that record.
                    if let Principal::Unsigned { image_name, .. } = &mut facts.principal {
                        let Some(name) = final_path.file_name().and_then(|name| name.to_str())
                        else {
                            record_uncertainty(&mut response, None);
                            continue;
                        };
                        *image_name = name.to_owned();
                    }
                    if self.blocked(&entry, &final_path, Some(&facts)) {
                        continue;
                    }
                    let app = InstalledApp {
                        name: entry.title.clone(),
                        bundle_identity: facts.principal.to_string(),
                        path: entry.entry.clone(),
                        version: None,
                        build_version: None,
                        windows_entry: Some(Arc::new(InstalledWindowsEntry {
                            candidate: entry,
                            principal: facts.principal,
                            final_path,
                        })),
                    };
                    response.apps.push(app);
                }
                Some(State::Blocked) => (),
                Some(State::Pending(Some(original)) | State::Unreadable(_, Some(original))) => {
                    let alias = |path: &Path| path.file_name()?.to_str().map(str::to_owned);
                    let known = alias(&entry.target).zip(alias(&final_path)).map(
                        |(declared_executable, resolved_executable)| UncertainWindowsEntry {
                            title: entry.title,
                            declared_executable,
                            resolved_executable,
                            original,
                        },
                    );
                    record_uncertainty(&mut response, known);
                }
                _ => record_uncertainty(&mut response, None),
            }
        }
        response
    }

    fn cached(&self, entry: &Candidate) -> Option<State> {
        let mut cache = self.cache.lock().ok()?;
        let previous = cache.get(&entry.stamp).cloned();
        let alias = match &previous {
            Some(State::Unreadable(time, alias)) if time.elapsed() >= RETRY_AFTER => alias.clone(),
            Some(_) => return previous,
            None => None,
        };
        if cache.len() >= MAX_ENTRIES * 2 {
            cache.retain(|_, slot| matches!(slot, State::Pending(_)));
        }
        if self.verifier.try_send(entry.clone()).is_ok() {
            cache.insert(entry.stamp, State::Pending(alias));
        }
        previous
    }

    fn blocked(&self, entry: &Candidate, final_path: &Path, facts: Option<&ImageFacts>) -> bool {
        let blocked = |name: &str| shell_image(name) || (self.name_blocked)(name);
        let file_blocked = |path: &Path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_none_or(blocked)
        };
        blocked(&entry.title)
            || file_blocked(&entry.target)
            || file_blocked(final_path)
            || facts.is_some_and(|facts| {
                facts.original.as_deref().is_some_and(blocked)
                    || blocked(&facts.principal.to_string())
            })
    }

    pub(super) fn fresh(&self, app: InstalledApp, end: Instant) -> Option<Fresh> {
        let inventory = self.clone();
        self.read(end, move || inventory.read_fresh(app, end))
            .flatten()
    }

    fn read_fresh(&self, app: InstalledApp, end: Instant) -> Option<Fresh> {
        let evidence = app.windows_entry?;
        let entry = &evidence.candidate;
        if app.name != entry.title
            || app.path != entry.entry
            || app.bundle_identity != evidence.principal.to_string()
        {
            return None;
        }
        let entry_lock = lock_shortcut(&entry.entry).ok()?;
        if entry.shortcut_stamp != FileStamp::read(&entry_lock).ok()? {
            return None;
        }
        let raw = read_shortcut(&entry.entry).ok()?;
        if !raw.arguments.is_empty() || raw.target != entry.target {
            return None;
        }
        let (file, final_path, facts) = inspect(entry, end, |_| {}).ok()?;
        if facts.principal != evidence.principal
            || final_path != evidence.final_path
            || self.blocked(entry, &final_path, Some(&facts))
            || Instant::now() >= end
        {
            return None;
        }
        Some(Fresh {
            file,
            final_path,
            principal: facts.principal,
            _entry_lock: entry_lock,
        })
    }
}

fn record_uncertainty(response: &mut InstalledApps, entry: Option<UncertainWindowsEntry>) {
    response.complete = false;
    if let Some(entry) = entry {
        if let Some(entries) = &mut response.windows_uncertain {
            entries.push(entry);
        }
    } else {
        response.windows_uncertain = None;
    }
}

pub(super) struct Fresh {
    pub file: LockedImageFile,
    pub final_path: PathBuf,
    pub principal: Principal,
    _entry_lock: File,
}

fn inspect(
    candidate: &Candidate,
    end: Instant,
    read_original_name: impl FnOnce(Option<&str>),
) -> Result<(LockedImageFile, PathBuf, ImageFacts), IdentityError> {
    let unreadable = |_| IdentityError::ReadingUnavailable;
    let lock = lock_image_file(&candidate.target).map_err(unreadable)?;
    let final_path = lock.final_path().map_err(unreadable)?;
    if !local_executable(&final_path)
        || FileStamp::read(lock.read_only_handle()).map_err(unreadable)? != candidate.stamp
    {
        return Err(IdentityError::ReadingUnavailable);
    }
    let (principal, original) =
        installed_file_principal(&lock, &final_path, end, read_original_name)?;
    if Instant::now() >= end {
        return Err(IdentityError::Deadline);
    }
    Ok((
        lock,
        final_path,
        ImageFacts {
            principal,
            original,
        },
    ))
}

fn local_executable(path: &Path) -> bool {
    path.is_absolute()
        && matches!(path.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        && extension_is(path, "exe")
}

fn extension_is(path: &Path, extension: &str) -> bool {
    path.extension()
        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
}

fn shortcut(path: PathBuf) -> io::Result<Option<(Candidate, PathBuf)>> {
    shortcut_with(path, |path| {
        let link = read_shortcut(path)?;
        Ok((link.target, !link.arguments.is_empty()))
    })
}

fn shortcut_with(
    path: PathBuf,
    read: impl FnOnce(&Path) -> io::Result<(PathBuf, bool)>,
) -> io::Result<Option<(Candidate, PathBuf)>> {
    let title = path
        .file_stem()
        .and_then(|name| name.to_str())
        .ok_or(io::ErrorKind::InvalidData)?
        .to_owned();
    let lock = match lock_shortcut(&path) {
        Ok(lock) => lock,
        Err(error) if missing(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let (target, has_arguments) = read(&path)?;
    if has_arguments || title.is_empty() || !local_executable(&target) {
        return Ok(None);
    }
    let shortcut_stamp = FileStamp::read(&lock)?;
    let file = match lock_image_file(&target) {
        Ok(file) => file,
        Err(error) if missing(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let final_path = file.final_path()?;
    if !local_executable(&final_path) {
        return Ok(None);
    }
    Ok(Some((
        Candidate {
            title,
            entry: path,
            target,
            stamp: FileStamp::read(file.read_only_handle())?,
            shortcut_stamp,
        },
        final_path,
    )))
}

fn missing(error: &io::Error) -> bool {
    // ERROR_FILE_NOT_FOUND or ERROR_PATH_NOT_FOUND opening the exact path.
    // A COM, signature, access, or sharing failure cannot establish absence.
    matches!(error.raw_os_error(), Some(2 | 3))
}

fn lock_shortcut(path: &Path) -> io::Result<File> {
    // FILE_SHARE_READ: keep the link itself stable through the selected launch.
    OpenOptions::new().read(true).share_mode(1).open(path)
}

fn candidates(end: Instant) -> (Vec<(Candidate, PathBuf)>, bool) {
    scan(end, start_menu_directories(), shortcut)
}

fn scan(
    end: Instant,
    paths: impl IntoIterator<Item = io::Result<PathBuf>>,
    mut read_shortcut: impl FnMut(PathBuf) -> io::Result<Option<(Candidate, PathBuf)>>,
) -> (Vec<(Candidate, PathBuf)>, bool) {
    let mut discovered = Vec::new();
    let mut complete = true;
    let mut remaining = MAX_ENTRIES;
    let mut record = |result| match result {
        Ok(Some(item)) => discovered.push(item),
        Ok(None) => (),
        Err(_) => complete = false,
    };
    let mut directories = Vec::new();
    for path in paths {
        match path {
            Ok(path) => directories.push(path),
            Err(err) => record(Err(err)),
        }
    }
    let mut visited = HashSet::new();
    directories.reverse();
    'shortcuts: while let Some(directory) = directories.pop() {
        if Instant::now() >= end || remaining == 0 {
            return (discovered, false);
        }
        remaining -= 1;
        if !visited.insert(directory.clone()) {
            continue;
        }
        match std::fs::read_dir(directory) {
            Ok(list) => {
                for entry in list {
                    if Instant::now() >= end || remaining == 0 {
                        break 'shortcuts;
                    }
                    remaining -= 1;
                    match entry.and_then(|entry| Ok((entry.path(), entry.metadata()?))) {
                        // Never follow a reparse point found in the Start menu tree.
                        Ok((_, metadata)) if metadata.file_attributes() & 0x400 != 0 => (),
                        Ok((path, metadata)) if metadata.is_dir() => directories.push(path),
                        Ok((path, metadata))
                            if metadata.is_file() && extension_is(&path, "lnk") =>
                        {
                            record(read_shortcut(path))
                        }
                        Ok(_) => (),
                        Err(err) => record(Err(err)),
                    }
                }
            }
            Err(err) => record(Err(err)),
        }
    }
    if Instant::now() >= end || remaining == 0 {
        return (discovered, false);
    }
    // Package registration does not prove which protected image activation would run.
    (discovered, complete)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_uncertainty_is_scoped_only_when_every_alias_is_known() {
        let exe = File::open(std::env::current_exe().unwrap()).unwrap();
        let stamp = FileStamp::read(&exe).unwrap();
        let other_stamp = FileStamp(stamp.0, stamp.1.wrapping_add(1));
        let (verifier, _verification_jobs) = mpsc::sync_channel(1);
        let (reader, _read_jobs) = mpsc::sync_channel(1);
        let principal = |program: &str| Principal::Signed {
            root: [0; 32],
            cn: "Example Publisher".into(),
            organization: String::new(),
            program: program.into(),
        };
        let selected = principal("Fixture.exe");
        let inventory = LaunchInventory {
            cache: Arc::new(Mutex::new(HashMap::from([
                (
                    stamp,
                    State::Read(ImageFacts {
                        principal: selected.clone(),
                        original: Some("Fixture.exe".into()),
                    }),
                ),
                (
                    other_stamp,
                    State::Unreadable(
                        Instant::now(),
                        Some(ImageAlias {
                            name: Some("OtherOriginal.exe".into()),
                        }),
                    ),
                ),
            ]))),
            verifier,
            reader,
            name_blocked: |_| false,
        };
        let entry = |title: &str, target: &str, stamp| Candidate {
            title: title.into(),
            entry: PathBuf::from(format!("{title}.lnk")),
            target: target.into(),
            stamp,
            shortcut_stamp: stamp,
        };
        let entries = vec![
            (entry("Fixture", "Fixture.exe", stamp), "Fixture.exe".into()),
            (
                entry("Other editor", "OtherLink.exe", other_stamp),
                "OtherResolved.exe".into(),
            ),
        ];
        let read = |complete| {
            inventory.read_scanned(Instant::now() + VERIFY_TIME, entries.clone(), complete)
        };
        let listed = read(true);
        assert!(!listed.complete);
        assert_eq!(listed.apps.len(), 1);
        assert_eq!(listed.apps[0].name, "Fixture");
        assert!(!listed.windows_may_shadow("Fixture", None, |_| false));
        assert!(!listed.windows_may_shadow("", Some(&selected), |_| false));
        for alias in [
            "Other editor",
            "OtherLink.exe",
            "OtherResolved.exe",
            "OtherOriginal.exe",
        ] {
            assert!(listed.windows_may_shadow(alias, None, |_| false), "{alias}");
        }
        assert!(listed.windows_may_shadow("editor", None, |title| title.ends_with("editor")));
        let other_program = principal("OtherOriginal.exe");
        assert!(listed.windows_may_shadow("", Some(&other_program), |_| false));
        assert!(read(false).windows_may_shadow("Fixture", None, |_| false));
        inventory
            .cache
            .lock()
            .unwrap()
            .insert(other_stamp, State::Unreadable(Instant::now(), None));
        assert!(read(true).windows_may_shadow("Fixture", None, |_| false));
    }

    #[test]
    fn launch_dangling_link_does_not_make_scan_partial_but_unreadable_match_does() {
        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let scratch = std::env::temp_dir().join(format!(
            "cerebellum-dangling-shortcut-{}",
            std::process::id()
        ));
        std::fs::create_dir(&scratch).unwrap();
        let scratch = Scratch(scratch);
        let programs = scratch.0.join("Programs");
        std::fs::create_dir(&programs).unwrap();
        let good = programs.join("Fixture.lnk");
        let dangling = programs.join("Unrelated.lnk");
        let matching = programs.join("Fixture").join("Fixture.lnk");
        std::fs::create_dir(matching.parent().unwrap()).unwrap();
        let image = std::env::current_exe().unwrap();
        let missing = scratch.0.join("removed.exe");
        std::fs::write(&good, []).unwrap();
        std::fs::write(&dangling, []).unwrap();
        let scan_links = || {
            scan(
                Instant::now() + VERIFY_TIME,
                [Ok(programs.clone())],
                |path| {
                    shortcut_with(path, |path| {
                        if path == good {
                            Ok((image.clone(), false))
                        } else if path == dangling {
                            Ok((missing.clone(), false))
                        } else {
                            Err(io::ErrorKind::PermissionDenied.into())
                        }
                    })
                },
            )
        };
        let (listed, complete) = scan_links();
        assert!(complete);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].0.title, "Fixture");

        std::fs::write(&matching, []).unwrap();
        let (listed, complete) = scan_links();
        assert!(
            !complete,
            "the unreadable matching shortcut could shadow Fixture"
        );
        assert_eq!(listed.len(), 1);
    }

    #[test]
    fn launch_unbound_source_returns_default_partial_inventory() {
        use crate::app_state::source::AppStateSource;
        let source = super::super::super::app_state::WindowsAppStateSource::new(|_| {
            panic!("reads no installed or running identities")
        });
        let list = source.installed_apps(Duration::from_secs(2));
        assert!(!list.complete && list.apps.is_empty());
    }
}
