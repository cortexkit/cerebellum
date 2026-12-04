use super::super::identity::{installed_file_principal, shell_image, IdentityError, Principal};
use crate::app_state::source::{InstalledApp, InstalledApps};
use cerebellum_windows::{
    desk_note, desk_step, file_identity, lock_image_file, read_shortcut, start_menu_directories,
    system_windows_directory, FileIdentity, LockedImageFile, ShortcutFields,
};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

mod shortcut_cache;
use shortcut_cache::{Reading as ShortcutReading, ShortcutCache};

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
    raw_target: PathBuf,
    target: PathBuf,
    stamp: FileStamp,
    shortcut_stamp: FileStamp,
}

type DiscoveredShortcut = (Candidate, PathBuf);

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

#[derive(Clone)]
enum State {
    Pending,
    PendingIdle,
    RetryPending,
    Read(ImageFacts),
    Blocked,
    Unreadable(Instant),
}

type ReadWork = Box<dyn FnOnce(&mut ShortcutWalk) + Send>;

fn verification_state(result: Result<ImageFacts, IdentityError>) -> State {
    match result {
        Ok(facts) => State::Read(facts),
        Err(IdentityError::Shell) => State::Blocked,
        // A hash that runs out of time has not completed first verification.
        Err(IdentityError::ImageHashDeadline) => State::PendingIdle,
        Err(_) => State::Unreadable(Instant::now()),
    }
}

fn record_verification(
    cache: &Mutex<HashMap<FileStamp, State>>,
    changed: &Condvar,
    stamp: FileStamp,
    state: State,
) {
    if let Ok(mut cache) = cache.lock() {
        if let Some(slot @ (State::Pending | State::RetryPending)) = cache.get_mut(&stamp) {
            *slot = state;
            changed.notify_all();
        }
    }
}

struct VerifyWork {
    entry: Candidate,
    #[cfg(all(feature = "desk-probe", debug_assertions))]
    trace: Option<cerebellum_windows::desk_trace::Context>,
}

#[derive(Clone)]
pub(crate) struct LaunchInventory {
    cache: Arc<Mutex<HashMap<FileStamp, State>>>,
    changed: Arc<Condvar>,
    verifier: mpsc::SyncSender<VerifyWork>,
    reader: mpsc::SyncSender<ReadWork>,
    name_blocked: fn(&str) -> bool,
}

impl LaunchInventory {
    pub(crate) fn start(name_blocked: fn(&str) -> bool) -> io::Result<Self> {
        let cache = Arc::new(Mutex::new(HashMap::new()));
        let changed = Arc::new(Condvar::new());
        let (verifier, receive) = mpsc::sync_channel::<VerifyWork>(MAX_ENTRIES);
        let verifier_cache = cache.clone();
        let verifier_changed = changed.clone();
        std::thread::Builder::new()
            .name("windows-installed-verifier".into())
            .spawn(move || {
                subc_os::protect_current_thread().unwrap_or_else(|_| std::process::abort());
                while let Ok(job) = receive.recv() {
                    let end = Instant::now() + VERIFY_TIME;
                    let verify = || {
                        desk_note!(
                            "installed.verifier.inspect",
                            "checking: title={:?} target_filename={:?}",
                            job.entry.title,
                            job.entry.target.file_name()
                        );
                        desk_step!("installed.verifier.inspect", inspect(&job.entry, end))
                    };
                    #[cfg(all(feature = "desk-probe", debug_assertions))]
                    let result = match job.trace {
                        Some(trace) => trace.run(verify),
                        None => verify(),
                    };
                    #[cfg(not(all(feature = "desk-probe", debug_assertions)))]
                    let result = verify();
                    let state = verification_state(result.map(|(_, _, facts)| facts));
                    record_verification(&verifier_cache, &verifier_changed, job.entry.stamp, state);
                }
            })?;
        let (reader, receive) = mpsc::sync_channel::<ReadWork>(1);
        std::thread::Builder::new()
            .name("windows-installed-reader".into())
            .spawn(move || {
                subc_os::protect_current_thread().unwrap_or_else(|_| std::process::abort());
                let mut walk = ShortcutWalk::default();
                while let Ok(read) = receive.recv() {
                    read(&mut walk);
                }
            })?;
        Ok(Self {
            cache,
            changed,
            verifier,
            reader,
            name_blocked,
        })
    }

    fn read<T: Send + 'static>(
        &self,
        end: Instant,
        work: impl FnOnce(&mut ShortcutWalk) -> T + Send + 'static,
    ) -> Option<T> {
        let (send, receive) = mpsc::sync_channel(1);
        let read = move |walk: &mut ShortcutWalk| {
            if Instant::now() < end {
                let _ = send.send(work(walk));
            } else {
                desk_note!(
                    "installed.reader",
                    "request expired before the worker started"
                );
            }
        };
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        let read = {
            let trace = cerebellum_windows::desk_trace::Context::capture();
            move |walk: &mut ShortcutWalk| match trace {
                Some(trace) => trace.run(|| read(walk)),
                None => read(walk),
            }
        };
        // Do not queue stale reads behind a blocked filesystem or COM call.
        desk_step!(
            "installed.reader.enqueue",
            self.reader.try_send(Box::new(read))
        )
        .ok()?;
        desk_step!(
            "installed.reader.recv_timeout",
            receive.recv_timeout(end.saturating_duration_since(Instant::now()))
        )
        .ok()
    }

    pub(in crate::platform::windows) fn listed(&self, timeout: Duration) -> InstalledApps {
        self.listed_with(timeout, false)
    }

    pub(in crate::platform::windows) fn listed_for_open_app(
        &self,
        timeout: Duration,
    ) -> InstalledApps {
        self.listed_with(timeout, true)
    }

    fn listed_with(&self, timeout: Duration, wait_for_first: bool) -> InstalledApps {
        desk_note!("installed.listed", "remaining_budget={timeout:?}");
        let end = Instant::now() + timeout;
        let inventory = self.clone();
        self.read(end, move |walk| {
            inventory.read_list(walk, end, wait_for_first)
        })
        .unwrap_or_default()
    }

    fn read_list(
        &self,
        walk: &mut ShortcutWalk,
        end: Instant,
        wait_for_first: bool,
    ) -> InstalledApps {
        let remaining = end.saturating_duration_since(Instant::now());
        // A COM call can overrun its slice. Leave time to schedule verification
        // and collect cached results without extending the caller's deadline.
        let scan_end = end - (remaining / 4).min(Duration::from_millis(100));
        let wait_end = end - (remaining / 8).min(Duration::from_millis(25));
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        let scan = cerebellum_windows::desk_trace::Step::start("installed.candidates");
        let (entries, complete) = walk.candidates(scan_end);
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        scan.detail(format_args!(
            "candidates={} complete={complete}",
            entries.len()
        ));
        self.list_candidates(end, wait_end, entries, complete, wait_for_first)
    }

    fn list_candidates(
        &self,
        end: Instant,
        wait_end: Instant,
        entries: Vec<DiscoveredShortcut>,
        complete: bool,
        wait_for_first: bool,
    ) -> InstalledApps {
        let mut response = InstalledApps {
            apps: Vec::new(),
            complete,
        };
        let mut attempted = HashSet::new();
        if wait_for_first {
            // Schedule all candidates before waiting. A slow first verifier
            // must not prevent later candidates from entering the queue.
            for (entry, path) in &entries {
                if Instant::now() >= end {
                    response.complete = false;
                    break;
                }
                if self.blocked(entry, path, None) || !attempted.insert(entry.stamp) {
                    continue;
                }
                if !matches!(
                    self.cached(entry, true),
                    Some(State::Read(_) | State::Blocked | State::Pending)
                ) {
                    response.complete = false;
                }
            }
            if response.complete {
                #[cfg(all(feature = "desk-probe", debug_assertions))]
                let wait = cerebellum_windows::desk_trace::Step::start("installed.verifier.wait");
                response.complete = self.wait_for_first_verification(&attempted, wait_end);
                #[cfg(all(feature = "desk-probe", debug_assertions))]
                wait.detail(format_args!("complete={}", response.complete));
            }
        }
        for (entry, final_path) in entries {
            if Instant::now() >= end {
                desk_note!(
                    "installed.read_list",
                    "deadline before all candidates could be checked against verifier cache"
                );
                response.complete = false;
                break;
            }
            if self.blocked(&entry, &final_path, None) {
                desk_note!(
                    "installed.read_list",
                    "blocked before verifier lookup: title={:?} target_filename={:?}",
                    entry.title,
                    entry.target.file_name()
                );
                continue;
            }
            match self.cached(&entry, !wait_for_first && attempted.insert(entry.stamp)) {
                Some(State::Read(mut facts)) => {
                    // Hard links can share a file cache record but their
                    // names are entry facts, not a property of that record.
                    if let Principal::Unsigned { image_name, .. } = &mut facts.principal {
                        let Some(name) = final_path.file_name().and_then(|name| name.to_str())
                        else {
                            desk_note!(
                                "installed.read_list",
                                "unsigned candidate final name unavailable: title={:?} target_filename={:?}",
                                entry.title,
                                entry.target.file_name()
                            );
                            response.complete = false;
                            continue;
                        };
                        *image_name = name.to_owned();
                    }
                    if self.blocked(&entry, &final_path, Some(&facts)) {
                        desk_note!(
                            "installed.read_list",
                            "blocked after verifier lookup: title={:?} target_filename={:?}",
                            entry.title,
                            entry.target.file_name()
                        );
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
                Some(State::Blocked) => {
                    desk_note!(
                        "installed.read_list",
                        "verifier blocked shell image: title={:?} target_filename={:?}",
                        entry.title,
                        entry.target.file_name()
                    )
                }
                _ => response.complete = false,
            }
        }
        response
    }

    fn wait_for_first_verification(&self, stamps: &HashSet<FileStamp>, end: Instant) -> bool {
        let Ok(cache) = self.cache.lock() else {
            return false;
        };
        let readiness = |cache: &HashMap<FileStamp, State>| {
            let mut pending = false;
            for stamp in stamps {
                match cache.get(stamp) {
                    Some(State::Read(_) | State::Blocked) => (),
                    Some(State::Pending) => pending = true,
                    _ => return None,
                }
            }
            Some(pending)
        };
        let time = end.saturating_duration_since(Instant::now());
        self.changed
            .wait_timeout_while(cache, time, |cache| readiness(cache) == Some(true))
            .is_ok_and(|(cache, _)| Instant::now() < end && readiness(&cache) == Some(false))
    }

    fn cached(&self, entry: &Candidate, may_schedule: bool) -> Option<State> {
        // The lock error itself borrows the cache and adds no diagnostic detail.
        let mut cache = desk_step!(
            "installed.verifier.cache",
            self.cache.lock().map_err(|_| "poisoned")
        )
        .ok()?;
        let current = cache.get(&entry.stamp);
        match current {
            Some(State::Read(_) | State::Blocked) => return current.cloned(),
            Some(State::Pending | State::RetryPending) => {
                desk_note!("installed.verifier.cache", "pending verification");
                return current.cloned();
            }
            Some(State::Unreadable(time)) if time.elapsed() < RETRY_AFTER => {
                desk_note!(
                    "installed.verifier.cache",
                    "unreadable; retry backoff elapsed={:?}",
                    time.elapsed()
                );
                return current.cloned();
            }
            _ => (),
        }
        if !may_schedule {
            return current.cloned();
        }
        let queued = if matches!(current, Some(State::Unreadable(_))) {
            State::RetryPending
        } else {
            State::Pending
        };
        if cache.len() >= MAX_ENTRIES * 2 {
            cache.retain(|_, slot| matches!(slot, State::Pending | State::RetryPending));
        }
        if desk_step!(
            "installed.verifier.enqueue",
            self.verifier.try_send(VerifyWork {
                entry: entry.clone(),
                #[cfg(all(feature = "desk-probe", debug_assertions))]
                trace: cerebellum_windows::desk_trace::Context::capture(),
            })
        )
        .is_ok()
        {
            cache.insert(entry.stamp, queued.clone());
            return Some(queued);
        }
        None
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
        self.read(end, move |_| inventory.read_fresh(app, end))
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
        if raw.target.as_os_str() != entry.raw_target.as_os_str()
            || shortcut_target(&raw).ok().flatten().as_ref() != Some(&entry.target)
        {
            return None;
        }
        let (file, final_path, facts) = inspect(entry, end).ok()?;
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

pub(super) struct Fresh {
    pub file: LockedImageFile,
    pub final_path: PathBuf,
    pub principal: Principal,
    _entry_lock: File,
}

#[test]
fn windows_stream_image_hash_timeout_leaves_the_cache_unverified_and_retryable() {
    let slot = verification_state(Err(IdentityError::ImageHashDeadline));
    assert!(matches!(slot, State::PendingIdle));
}

#[cfg(test)]
mod wait_tests {
    use super::*;

    fn fixture() -> (LaunchInventory, mpsc::Receiver<VerifyWork>, Candidate) {
        let exe = std::env::current_exe().unwrap();
        let stamp = FileStamp::read(&File::open(&exe).unwrap()).unwrap();
        let (verifier, jobs) = mpsc::sync_channel(2);
        (
            LaunchInventory {
                cache: Arc::new(Mutex::new(HashMap::new())),
                changed: Arc::new(Condvar::new()),
                verifier,
                reader: mpsc::sync_channel(1).0,
                name_blocked: |_| false,
            },
            jobs,
            Candidate {
                title: "Fixture".into(),
                entry: r"C:\fixtures\Fixture.lnk".into(),
                raw_target: exe.clone(),
                target: exe,
                stamp,
                shortcut_stamp: stamp,
            },
        )
    }

    fn list(inventory: &LaunchInventory, entry: Candidate, end: Instant) -> InstalledApps {
        inventory.list_candidates(end, end, vec![(entry.clone(), entry.target)], true, true)
    }

    #[test]
    fn windows_open_app_pending_first_verification_serves_within_budget() {
        let (inventory, jobs, entry) = fixture();
        std::thread::scope(|scope| {
            let verifier = &inventory;
            scope.spawn(move || {
                let job = jobs.recv_timeout(Duration::from_secs(2)).unwrap();
                let facts = ImageFacts {
                    principal: Principal::Unsigned {
                        sha256: [7; 32],
                        image_name: "fixture.exe".into(),
                    },
                    original: None,
                };
                record_verification(
                    &verifier.cache,
                    &verifier.changed,
                    job.entry.stamp,
                    State::Read(facts),
                );
            });
            let listed = list(&inventory, entry, Instant::now() + Duration::from_secs(2));
            assert!(
                listed.complete,
                "first verification should finish in this call"
            );
            assert_eq!(listed.apps.len(), 1);
        });
    }

    #[test]
    fn windows_open_app_pending_first_verification_refuses_at_deadline() {
        let (inventory, jobs, entry) = fixture();
        let end = Instant::now() + Duration::from_millis(100);
        let listed = list(&inventory, entry, end);
        assert!(!listed.complete);
        assert!(listed.apps.is_empty());
        assert!(jobs.try_recv().is_ok(), "fixture was not queued");
        assert!(
            Instant::now() >= end,
            "open did not wait for pending verification"
        );
    }

    #[test]
    fn windows_open_app_pending_first_verification_does_not_wait_for_backoff() {
        let (inventory, jobs, entry) = fixture();
        inventory
            .cache
            .lock()
            .unwrap()
            .insert(entry.stamp, State::Unreadable(Instant::now()));
        let end = Instant::now() + Duration::from_secs(2);
        let listed = list(&inventory, entry, end);
        assert!(!listed.complete);
        assert!(listed.apps.is_empty());
        assert!(jobs.try_recv().is_err(), "a backed-off entry was requeued");
        assert!(Instant::now() < end, "open waited for a backed-off entry");
    }
}

fn inspect(
    candidate: &Candidate,
    end: Instant,
) -> Result<(LockedImageFile, PathBuf, ImageFacts), IdentityError> {
    let unreadable = |_| IdentityError::ReadingUnavailable;
    let lock = desk_step!(
        "installed.inspect.lock_image_file",
        lock_image_file(&candidate.target)
    )
    .map_err(unreadable)?;
    let final_path =
        desk_step!("installed.inspect.final_path", lock.final_path()).map_err(unreadable)?;
    if !local_executable(&final_path)
        || desk_step!(
            "installed.inspect.file_stamp",
            FileStamp::read(lock.read_only_handle())
        )
        .map_err(unreadable)?
            != candidate.stamp
    {
        desk_note!(
            "installed.inspect",
            "final path is not a local executable or image stamp changed"
        );
        return Err(IdentityError::ReadingUnavailable);
    }
    let (principal, original) = installed_file_principal(&lock, &final_path, end)?;
    if Instant::now() >= end {
        desk_note!("installed.inspect", "deadline after principal read");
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

fn shortcut_target(link: &ShortcutFields) -> io::Result<Option<PathBuf>> {
    if !link.arguments.is_empty() {
        return Ok(None);
    }
    let raw = &link.target;
    if !raw.as_os_str().as_encoded_bytes().contains(&b'%') {
        return Ok(local_executable(raw).then(|| raw.clone()));
    }

    // Check the raw components before Path can fold dots or repeated separators.
    let units: Vec<_> = raw.as_os_str().encode_wide().collect();
    let Some(first_separator) = units.iter().position(|&unit| unit == u16::from(b'\\')) else {
        return Ok(None);
    };
    let variable = OsString::from_wide(&units[..first_separator]);
    if !variable.eq_ignore_ascii_case("%SystemRoot%") && !variable.eq_ignore_ascii_case("%windir%")
    {
        return Ok(None);
    }
    let suffix = OsString::from_wide(&units[first_separator + 1..]);
    if suffix
        .as_encoded_bytes()
        .split(|&byte| matches!(byte, b'\\' | b'/'))
        .any(|part| {
            part.is_empty()
                || matches!(part, b"." | b"..")
                || part.contains(&b'%')
                || part.contains(&b':')
        })
    {
        return Ok(None);
    }
    let target = system_windows_directory()?.join(suffix);
    Ok(local_executable(&target).then_some(target))
}

fn shortcut(
    cache: &mut ShortcutCache,
    path: PathBuf,
    common_programs: bool,
) -> io::Result<Option<DiscoveredShortcut>> {
    let title = path
        .file_stem()
        .and_then(|name| name.to_str())
        .ok_or(io::ErrorKind::InvalidData)?
        .to_owned();
    let lock = desk_step!("installed.shortcut.lock", lock_shortcut(&path))?;
    let reading = desk_step!(
        "installed.shortcut.cache_metadata",
        ShortcutReading::read(&lock)
    );
    // The cache only serves listing and name matching; fresh() locks and re-reads
    // the selected shortcut at launch. A same-user program that rewrites a shortcut
    // and restores its timestamps can make the listing stale until the entry ages out.
    let link = cache.fields(&path, reading.ok(), Instant::now(), || {
        desk_step!("installed.shortcut.read", read_shortcut(&path))
    })?;
    let target = desk_step!("installed.shortcut.filter", shortcut_target(&link))?;
    let Some(target) = target.filter(|_| !title.is_empty()) else {
        desk_note!(
            "installed.shortcut",
            "skipped: arguments_present={} title_empty={} local_executable={} title={title:?} target_filename={:?} target_absolute={} target_exe_extension={}",
            !link.arguments.is_empty(),
            title.is_empty(),
            local_executable(&link.target),
            link.target.file_name(),
            link.target.is_absolute(),
            extension_is(&link.target, "exe")
        );
        return Ok(None);
    };
    let shortcut_stamp = desk_step!("installed.shortcut.file_stamp", FileStamp::read(&lock))?;
    let file = desk_step!(
        "installed.candidate.lock_image_file",
        lock_image_file(&target)
    )?;
    let final_path = desk_step!("installed.candidate.final_path", file.final_path())?;
    let stamp = desk_step!(
        "installed.candidate.file_stamp",
        FileStamp::read(file.read_only_handle())
    )?;
    if common_programs && link.target != target {
        desk_note!(
            "installed.shortcut",
            "system-directory shortcut: raw_target={:?}",
            link.target
        );
    }
    desk_note!(
        "installed.shortcut",
        "candidate: title={title:?} target_filename={:?}",
        target.file_name()
    );
    Ok(Some((
        Candidate {
            title,
            entry: path,
            raw_target: link.target,
            target,
            stamp,
            shortcut_stamp,
        },
        final_path,
    )))
}

fn lock_shortcut(path: &Path) -> io::Result<File> {
    // FILE_SHARE_READ: keep the link itself stable through the selected launch.
    OpenOptions::new().read(true).share_mode(1).open(path)
}

#[derive(Default)]
struct ShortcutWalk {
    cache: ShortcutCache,
    resume_at: Option<PathBuf>,
}

impl ShortcutWalk {
    fn candidates(&mut self, end: Instant) -> (Vec<DiscoveredShortcut>, bool) {
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        let enumerate = cerebellum_windows::desk_trace::Step::start("installed.shortcut.enumerate");
        let (paths, enumerated) = shortcut_paths(end);
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        enumerate.detail(format_args!(
            "shortcuts={} complete={enumerated}",
            paths.len()
        ));
        let present = enumerated.then(|| paths.iter().map(|(path, _)| path.as_path()).collect());
        self.cache.retain(Instant::now(), present.as_ref());
        let (entries, scanned) = self.scan(paths, || Instant::now() < end, shortcut);
        (entries, enumerated && scanned && Instant::now() < end)
    }

    fn scan(
        &mut self,
        paths: Vec<(PathBuf, bool)>,
        mut has_time: impl FnMut() -> bool,
        mut parse: impl FnMut(
            &mut ShortcutCache,
            PathBuf,
            bool,
        ) -> io::Result<Option<DiscoveredShortcut>>,
    ) -> (Vec<DiscoveredShortcut>, bool) {
        // Start processing at the next unvisited path from the previous call,
        // but only if it still appears in the fresh enumeration.
        let start = self
            .resume_at
            .take()
            .and_then(|next| paths.iter().position(|(path, _)| *path == next))
            .unwrap_or(0);
        desk_note!(
            "installed.shortcut.scan",
            "resume_index={start} shortcuts={}",
            paths.len()
        );
        let mut complete = true;
        let mut discovered = Vec::new();
        let mut paths: Vec<_> = paths.into_iter().enumerate().collect();
        paths.rotate_left(start);
        for (index, (path, common_programs)) in paths {
            if !has_time() {
                desk_note!("installed.shortcut.scan", "deadline: next_index={index}");
                self.resume_at = Some(path);
                complete = false;
                break;
            }
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            let title = path.file_stem().map(|name| name.to_os_string());
            match desk_step!(
                "installed.shortcut.candidate",
                parse(&mut self.cache, path, common_programs)
            ) {
                Ok(Some(item)) => discovered.push((index, item)),
                Ok(None) => (),
                Err(_) => {
                    #[cfg(all(feature = "desk-probe", debug_assertions))]
                    desk_note!("installed.shortcut", "unreadable: title={title:?}");
                    complete = false;
                }
            }
        }
        discovered.sort_unstable_by_key(|(index, _)| *index);
        (
            discovered.into_iter().map(|(_, item)| item).collect(),
            complete,
        )
    }
}

fn shortcut_paths(end: Instant) -> (Vec<(PathBuf, bool)>, bool) {
    let mut paths = Vec::new();
    let mut complete = true;
    let mut remaining = MAX_ENTRIES;
    let mut directories = Vec::new();
    for (path, common_programs) in start_menu_directories().into_iter().zip([false, true]) {
        match path {
            Ok(path) => directories.push((path, common_programs)),
            Err(_) => complete = false,
        }
    }
    let mut visited = HashSet::new();
    directories.reverse();
    'shortcuts: while let Some((directory, common_programs)) = directories.pop() {
        if Instant::now() >= end || remaining == 0 {
            break;
        }
        remaining -= 1;
        if !visited.insert(directory.clone()) {
            continue;
        }
        match desk_step!("installed.read_dir", std::fs::read_dir(directory)) {
            Ok(list) => {
                for entry in list {
                    if Instant::now() >= end || remaining == 0 {
                        break 'shortcuts;
                    }
                    remaining -= 1;
                    match desk_step!(
                        "installed.entry.metadata",
                        entry.and_then(|entry| Ok((entry.path(), entry.metadata()?)))
                    ) {
                        // Never follow a reparse point found in the Start menu tree.
                        Ok((_, metadata)) if metadata.file_attributes() & 0x400 != 0 => (),
                        Ok((path, metadata)) if metadata.is_dir() => {
                            directories.push((path, common_programs));
                        }
                        Ok((path, metadata))
                            if metadata.is_file() && extension_is(&path, "lnk") =>
                        {
                            paths.push((path, common_programs));
                        }
                        Ok(_) => (),
                        Err(_) => complete = false,
                    }
                }
            }
            Err(_) => complete = false,
        }
    }
    if Instant::now() >= end || remaining == 0 {
        desk_note!(
            "installed.shortcut.enumerate",
            "walk stopped: exhausted_entry_bound={} remaining_entries={remaining}",
            remaining == 0
        );
        return (paths, false);
    }
    // Package registration does not prove which protected image activation would run.
    (paths, complete)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_scan_resumes_at_the_next_path_after_deadline() {
        let paths = |names: &[&str]| {
            names
                .iter()
                .map(|name| (PathBuf::from(*name), false))
                .collect()
        };
        let mut walk = ShortcutWalk::default();
        let mut first = true;
        let mut visited = Vec::new();
        let (_, complete) = walk.scan(
            paths(&["first.lnk", "next.lnk", "last.lnk"]),
            || std::mem::take(&mut first),
            |_, path, _| {
                visited.push(path);
                Ok(None)
            },
        );
        assert!(!complete);
        assert_eq!(visited, [PathBuf::from("first.lnk")]);

        // The next path still exists but shifted during the fresh enumeration.
        visited.clear();
        let (_, complete) = walk.scan(
            paths(&["new.lnk", "first.lnk", "next.lnk", "last.lnk"]),
            || true,
            |_, path, _| {
                visited.push(path);
                Ok(None)
            },
        );
        assert!(complete);
        assert_eq!(
            visited,
            ["next.lnk", "last.lnk", "new.lnk", "first.lnk"].map(PathBuf::from),
        );
    }

    fn link(target: &str, arguments: &str) -> ShortcutFields {
        ShortcutFields {
            target: target.into(),
            arguments: arguments.into(),
        }
    }

    #[test]
    fn system_directory_shortcut_accepts_only_reviewed_variables() {
        let windows = system_windows_directory().unwrap();
        for (raw, suffix) in [
            (r"%windir%\system32\charmap.exe", r"system32\charmap.exe"),
            (
                r"%SYSTEMROOT%\System32\charmap.exe",
                r"System32\charmap.exe",
            ),
        ] {
            assert_eq!(
                shortcut_target(&link(raw, "")).unwrap(),
                Some(windows.join(suffix)),
                "{raw}"
            );
        }
    }

    #[test]
    fn system_directory_shortcut_refuses_unsafe_targets_and_arguments() {
        for (raw, arguments) in [
            (r"%TEMP%\x.exe", ""),
            (r"%USERPROFILE%\x.exe", ""),
            (r"%windir%x\y.exe", ""),
            (r"%windir%\%TEMP%\x.exe", ""),
            (r"%windir%/x.exe", ""),
            (r"%windir%\..\x.exe", ""),
            (r"%windir%\system32\.\x.exe", ""),
            (r"%windir%\\x.exe", ""),
            (r"%windir%\system32\\x.exe", ""),
            (r"\\server\share\x.exe", ""),
            (r"%windir%\system32\charmap.exe", "/?"),
        ] {
            assert_eq!(
                shortcut_target(&link(raw, arguments)).unwrap(),
                None,
                "{raw}"
            );
        }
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
