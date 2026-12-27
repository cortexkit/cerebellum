use super::super::identity::listed_file::{look, look_again_if_moved, NotListed};
use super::super::identity::{
    installed_file_principal, shell_image, signed_script_host, unsigned_script_host, IdentityError,
    ImageHash, ImageStamp, InstalledFile as ImageFacts, Principal,
};
#[cfg(all(feature = "desk-probe", debug_assertions))]
use super::super::identity::{listed_file::Listed, trace_image_stamp};
use super::super::launch_queue::{advanced_on_deadline, VerifyQueue};
use super::script_host_path;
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
    image: ImageKey,
    shortcut_stamp: FileStamp,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct ImageKey {
    stamp: ImageStamp,
    // Hard links share a file stamp, but the directories on their paths can
    // grant different access to the signed-in user.
    path: PathBuf,
}

/// Evidence pinned to the selected record through consent and dispatch. A
/// concurrent inventory read cannot replace it under the caller's approval.
#[derive(Debug, Eq, PartialEq)]
pub struct InstalledWindowsEntry {
    candidate: Candidate,
    principal: Principal,
    session_writable: bool,
    sha256: [u8; 32],
}

impl InstalledWindowsEntry {
    pub fn executable_name(&self) -> Option<&str> {
        self.candidate.target.file_name()?.to_str()
    }

    pub fn session_writable(&self) -> bool {
        self.session_writable
    }
}

#[derive(Clone, Copy)]
enum Inspection<'a> {
    Inventory,
    /// With the program's hash from the list the person approved it from.
    Launch(&'a [u8; 32]),
}

impl<'a> Inspection<'a> {
    fn listed_sha256(self) -> Option<&'a [u8; 32]> {
        match self {
            Self::Inventory => None,
            Self::Launch(sha256) => Some(sha256),
        }
    }

    fn allows_writable(self) -> bool {
        // An inventory can name a verified writable app. Launch approval must
        // stay bound to executable bytes the signed-in user cannot replace.
        matches!(self, Self::Inventory)
    }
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

struct VerificationCache {
    slots: HashMap<ImageKey, State>,
    // Hash prefixes describe file bytes; access verdicts above describe paths.
    paused: HashMap<FileIdentity, (ImageStamp, ImageHash)>,
    jobs: VerifyQueue<VerifyWork>,
}

impl Default for VerificationCache {
    fn default() -> Self {
        Self {
            slots: HashMap::new(),
            paused: HashMap::new(),
            jobs: VerifyQueue::new(MAX_ENTRIES),
        }
    }
}

impl VerificationCache {
    fn take_hash(&mut self, stamp: ImageStamp) -> ImageHash {
        // A newly observed stamp for the same file supersedes its saved prefix.
        self.paused
            .remove(&stamp.id)
            .filter(|(saved, _)| *saved == stamp)
            .map_or_else(ImageHash::default, |(_, hash)| hash)
    }

    fn save_hash(&mut self, stamp: ImageStamp, hash: ImageHash, bound: usize) -> bool {
        if hash.offset() != 0 && self.paused.len() < bound {
            self.paused.insert(stamp.id, (stamp, hash));
            return true;
        }
        false
    }
}

fn verification_state(result: Result<ImageFacts, IdentityError>) -> State {
    match result {
        Ok(facts) => State::Read(facts),
        Err(IdentityError::Shell) => State::Blocked,
        // A hash that runs out of time has not completed first verification.
        Err(IdentityError::ImageHashDeadline) => State::PendingIdle,
        Err(_) => State::Unreadable(Instant::now()),
    }
}

fn verify_candidate(
    cache: &Mutex<VerificationCache>,
    changed: &Condvar,
    job: VerifyWork,
    inspect: impl FnOnce(&Candidate, &mut ImageHash) -> Result<ImageFacts, IdentityError>,
) {
    let image = &job.entry.image;
    let Ok(mut held) = cache.lock() else { return };
    let mut hash = held.take_hash(image.stamp);
    drop(held);
    let start = hash.offset();
    let result = inspect(&job.entry, &mut hash);
    let advanced = advanced_on_deadline(
        matches!(
            result,
            Err(IdentityError::Deadline | IdentityError::ImageHashDeadline)
        ),
        start,
        hash.offset(),
    );
    let state = if advanced {
        State::PendingIdle
    } else {
        verification_state(result)
    };

    let Ok(mut cache) = cache.lock() else { return };
    if !matches!(
        cache.slots.get(image),
        Some(State::Pending | State::RetryPending)
    ) {
        cache.jobs.finish(None);
        return;
    }
    let rotated = matches!(state, State::PendingIdle)
        && cache.save_hash(image.stamp, hash, MAX_ENTRIES)
        && advanced;
    #[cfg(all(feature = "desk-probe", debug_assertions))]
    {
        // Do not copy arbitrary Start menu titles into the diagnostic log.
        let title = match job.entry.title.as_str() {
            "Character Map" => Some("Character Map"),
            "Node.js" => Some("Node.js"),
            "OpenCode" => Some("OpenCode"),
            _ => None,
        };
        if let Some(title) = title {
            let disposition = match &state {
                State::PendingIdle if rotated => "rotated",
                State::PendingIdle => "await_read",
                State::Read(_) => "read",
                State::Blocked => "blocked",
                _ => "backoff",
            };
            desk_note!(
                "installed.verifier.slice",
                "title={title:?} resume_offset={start} disposition={disposition}"
            );
        }
    }
    if !rotated {
        cache.slots.insert(image.clone(), state);
    }
    cache.jobs.finish(rotated.then_some(job));
    changed.notify_all();
}

struct VerifyWork {
    entry: Candidate,
    #[cfg(all(feature = "desk-probe", debug_assertions))]
    trace: Option<cerebellum_windows::desk_trace::Context>,
}

fn next_job(cache: &Mutex<VerificationCache>) -> Option<VerifyWork> {
    cache.lock().ok()?.jobs.start()
}

/// One read may wait behind the running one. A further one waits here until `end` for
/// that place, so two calls at the same moment don't make one of them fail, and no
/// queue grows behind a blocked filesystem or COM call.
fn enqueue_until(
    reader: &mpsc::SyncSender<ReadWork>,
    mut read: ReadWork,
    end: Instant,
) -> Result<(), &'static str> {
    loop {
        match reader.try_send(read) {
            Ok(()) => return Ok(()),
            Err(mpsc::TrySendError::Full(back)) if Instant::now() < end => {
                read = back;
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(mpsc::TrySendError::Full(_)) => return Err("busy until the deadline"),
            Err(mpsc::TrySendError::Disconnected(_)) => return Err("the reader has ended"),
        }
    }
}

#[derive(Clone)]
pub(crate) struct LaunchInventory {
    cache: Arc<Mutex<VerificationCache>>,
    changed: Arc<Condvar>,
    verifier: mpsc::SyncSender<()>,
    reader: mpsc::SyncSender<ReadWork>,
    name_blocked: fn(&str) -> bool,
    pub(super) reap: Arc<super::reap::ReapQueue>,
}

impl LaunchInventory {
    pub(crate) fn start(name_blocked: fn(&str) -> bool) -> io::Result<Self> {
        let cache = Arc::new(Mutex::new(VerificationCache::default()));
        let changed = Arc::new(Condvar::new());
        // The channel is only a wake-up. Jobs and verdicts share the same lock.
        let (verifier, receive) = mpsc::sync_channel(1);
        let verifier_cache = cache.clone();
        let verifier_changed = changed.clone();
        std::thread::Builder::new()
            .name("windows-installed-verifier".into())
            .spawn(move || {
                subc_os::protect_current_thread().unwrap_or_else(|_| std::process::abort());
                while receive.recv().is_ok() {
                    while let Some(job) = next_job(&verifier_cache) {
                        let end = Instant::now() + VERIFY_TIME;
                        #[cfg(all(feature = "desk-probe", debug_assertions))]
                        let trace = job.trace.clone();
                        let verify = || {
                            verify_candidate(
                                &verifier_cache,
                                &verifier_changed,
                                job,
                                |entry, hash| {
                                    desk_step!(
                                        "installed.verifier.inspect",
                                        inspect(entry, end, hash, Inspection::Inventory)
                                    )
                                    .map(|(_, _, facts)| facts)
                                },
                            )
                        };
                        #[cfg(all(feature = "desk-probe", debug_assertions))]
                        match trace {
                            Some(trace) => trace.run(verify),
                            None => verify(),
                        }
                        #[cfg(not(all(feature = "desk-probe", debug_assertions)))]
                        verify();
                    }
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
            reap: Arc::default(),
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
        desk_step!(
            "installed.reader.enqueue",
            enqueue_until(&self.reader, Box::new(read), end)
        )
        .ok()?;
        desk_step!(
            "installed.reader.recv_timeout",
            receive.recv_timeout(end.saturating_duration_since(Instant::now()))
        )
        .ok()
    }

    pub(in crate::platform::windows) fn listed(
        &self,
        timeout: Duration,
        hint: Option<&str>,
    ) -> InstalledApps {
        self.listed_with(timeout, false, hint)
    }

    pub(in crate::platform::windows) fn listed_for_open_app(
        &self,
        timeout: Duration,
        target: &str,
    ) -> InstalledApps {
        self.listed_with(timeout, true, Some(target))
    }

    fn listed_with(
        &self,
        timeout: Duration,
        wait_for_first: bool,
        hint: Option<&str>,
    ) -> InstalledApps {
        desk_note!("installed.listed", "remaining_budget={timeout:?}");
        let end = Instant::now() + timeout;
        let inventory = self.clone();
        let hint = hint
            .map(str::trim)
            .filter(|hint| !hint.is_empty())
            .map(str::to_lowercase);
        self.read(end, move |walk| {
            inventory.read_list(walk, end, wait_for_first, hint.as_deref())
        })
        .unwrap_or_default()
    }

    fn read_list(
        &self,
        walk: &mut ShortcutWalk,
        end: Instant,
        wait_for_first: bool,
        hint: Option<&str>,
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
        self.list_candidates(end, wait_end, entries, complete, wait_for_first, hint)
    }

    fn list_candidates(
        &self,
        end: Instant,
        wait_end: Instant,
        entries: Vec<Candidate>,
        complete: bool,
        wait_for_first: bool,
        hint: Option<&str>,
    ) -> InstalledApps {
        if complete {
            // Partial shortcut scans do not establish which candidates disappeared.
            let present: HashSet<_> = entries.iter().map(|entry| entry.image.stamp).collect();
            if let Ok(mut cache) = self.cache.lock() {
                cache.paused.retain(|_, (stamp, _)| present.contains(stamp));
            }
        }
        let mut response = InstalledApps {
            apps: Vec::new(),
            complete,
        };
        let mut attempted = HashSet::new();
        // A title hint affects order only; the full inventory still decides completeness and uniqueness.
        let hinted =
            |entry: &Candidate| hint.is_some_and(|hint| entry.title.to_lowercase().contains(hint));
        if wait_for_first {
            // Schedule all candidates before waiting. A slow first verifier
            // must not prevent later candidates from entering the queue.
            for entry in &entries {
                if Instant::now() >= end {
                    response.complete = false;
                    break;
                }
                if self.blocked(entry, None) {
                    continue;
                }
                let may_schedule = attempted.insert(entry.image.clone());
                let priority = hinted(entry);
                // A second shortcut for the same image can have the matching title.
                if !may_schedule && !priority {
                    continue;
                }
                if !matches!(
                    self.cached(entry, may_schedule, priority),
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
        for entry in entries {
            if Instant::now() >= end {
                desk_note!(
                    "installed.read_list",
                    "deadline before all candidates could be checked against verifier cache"
                );
                response.complete = false;
                break;
            }
            if self.blocked(&entry, None) {
                desk_note!(
                    "installed.read_list",
                    "blocked before verifier lookup: title={:?} target_filename={:?}",
                    entry.title,
                    entry.target.file_name()
                );
                continue;
            }
            match self.cached(
                &entry,
                !wait_for_first && attempted.insert(entry.image.clone()),
                !wait_for_first && hinted(&entry),
            ) {
                Some(State::Read(facts)) => {
                    if self.blocked(&entry, Some(&facts)) {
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
                            session_writable: facts.session_writable,
                            sha256: facts.sha256,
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

    fn wait_for_first_verification(&self, images: &HashSet<ImageKey>, end: Instant) -> bool {
        let Ok(cache) = self.cache.lock() else {
            return false;
        };
        let readiness = |cache: &VerificationCache| {
            let mut pending = false;
            for image in images {
                match cache.slots.get(image) {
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

    fn cached(&self, entry: &Candidate, may_schedule: bool, priority: bool) -> Option<State> {
        // The lock error itself borrows the cache and adds no diagnostic detail.
        let mut cache = desk_step!(
            "installed.verifier.cache",
            self.cache.lock().map_err(|_| "poisoned")
        )
        .ok()?;
        let current = cache.slots.get(&entry.image).cloned();
        match current {
            Some(State::Read(_) | State::Blocked) => return current,
            Some(State::Pending | State::RetryPending) => {
                if priority {
                    cache.jobs.promote(|job| job.entry.image == entry.image);
                }
                desk_note!("installed.verifier.cache", "pending verification");
                return current;
            }
            Some(State::Unreadable(time)) if time.elapsed() < RETRY_AFTER => {
                desk_note!(
                    "installed.verifier.cache",
                    "unreadable; retry backoff elapsed={:?}",
                    time.elapsed()
                );
                return current;
            }
            _ => (),
        }
        if !may_schedule {
            return current;
        }
        let queued = if matches!(current, Some(State::Unreadable(_))) {
            State::RetryPending
        } else {
            State::Pending
        };
        if cache.slots.len() >= MAX_ENTRIES * 2 {
            cache
                .slots
                .retain(|_, slot| matches!(slot, State::Pending | State::RetryPending));
        }
        // Hold the cache lock while waking the worker; it cannot take work before
        // the corresponding pending slot is installed. A full signal is already a wake-up.
        if matches!(
            self.verifier.try_send(()),
            Err(mpsc::TrySendError::Disconnected(()))
        ) {
            return None;
        }
        if cache.jobs.push(
            VerifyWork {
                entry: entry.clone(),
                #[cfg(all(feature = "desk-probe", debug_assertions))]
                trace: cerebellum_windows::desk_trace::Context::capture(),
            },
            priority,
        ) {
            cache.slots.insert(entry.image.clone(), queued.clone());
            return Some(queued);
        }
        None
    }

    fn blocked(&self, entry: &Candidate, facts: Option<&ImageFacts>) -> bool {
        let blocked = |name: &str| shell_image(name) || (self.name_blocked)(name);
        let file_blocked = |path: &Path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_none_or(blocked)
        };
        blocked(&entry.title)
            || file_blocked(&entry.target)
            || file_blocked(&entry.image.path)
            || script_host_path(&entry.image.path)
            || facts.is_some_and(|facts| {
                facts.original.as_deref().is_some_and(blocked)
                    || signed_script_host(&facts.principal)
                    || unsigned_script_host(&facts.principal, facts.original.as_deref())
                    || blocked(&facts.principal.to_string())
            })
    }

    pub(super) fn fresh(&self, app: InstalledApp, end: Instant) -> Option<Fresh> {
        let inventory = self.clone();
        self.read(end, move |_| inventory.read_fresh(app, end))
            .flatten()
    }

    fn read_fresh(&self, app: InstalledApp, end: Instant) -> Option<Fresh> {
        let Some(evidence) = app.windows_entry else {
            desk_note!("installed.fresh", "missing Windows entry evidence");
            return None;
        };
        let entry = &evidence.candidate;
        if evidence.session_writable() {
            desk_note!("installed.fresh", "entry is session writable");
            return None;
        }
        if app.name != entry.title
            || app.path != entry.entry
            || app.bundle_identity != evidence.principal.to_string()
        {
            desk_note!(
                "installed.fresh",
                "app does not match stored entry evidence"
            );
            return None;
        }
        let entry_lock =
            desk_step!("installed.fresh.lock_shortcut", lock_shortcut(&entry.entry)).ok()?;
        if entry.shortcut_stamp
            != desk_step!(
                "installed.fresh.shortcut_stamp",
                FileStamp::read(&entry_lock)
            )
            .ok()?
        {
            desk_note!("installed.fresh", "shortcut stamp changed");
            return None;
        }
        let raw = desk_step!("installed.fresh.read_shortcut", read_shortcut(&entry.entry)).ok()?;
        if raw.target.as_os_str() != entry.raw_target.as_os_str()
            || desk_step!("installed.fresh.shortcut_target", shortcut_target(&raw))
                .ok()
                .flatten()
                .as_ref()
                != Some(&entry.target)
        {
            desk_note!(
                "installed.fresh",
                "shortcut target changed or could not be resolved"
            );
            return None;
        }
        let (file, final_path, facts) = desk_step!(
            "installed.fresh.inspect",
            look_again_if_moved(
                || inspect(
                    entry,
                    end,
                    &mut ImageHash::default(),
                    Inspection::Launch(&evidence.sha256),
                ),
                |error| matches!(error, IdentityError::ProcessChanged),
            )
        )
        .ok()?;
        if facts.principal != evidence.principal {
            desk_note!("installed.fresh", "principal changed on recheck");
            return None;
        }
        if self.blocked(entry, Some(&facts)) {
            desk_note!("installed.fresh", "rechecked entry is blocked");
            return None;
        }
        if Instant::now() >= end {
            desk_note!("installed.fresh", "deadline after entry recheck");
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

#[cfg(test)]
impl Fresh {
    pub(super) fn mapping_fixture(path: PathBuf) -> Self {
        Self {
            file: lock_image_file(&path).unwrap(),
            _entry_lock: File::open(&path).unwrap(),
            final_path: path,
            principal: Principal::Signed {
                root: [0; 32],
                cn: "fixture".into(),
                organization: "fixture".into(),
                program: "fixture.exe".into(),
            },
        }
    }
}

#[test]
fn windows_stream_image_hash_timeout_leaves_the_cache_unverified_and_retryable() {
    let slot = verification_state(Err(IdentityError::ImageHashDeadline));
    assert!(matches!(slot, State::PendingIdle));
}

#[cfg(any(test, feature = "test-support"))]
mod inventory_fixture {
    use super::*;

    pub(super) fn fixture() -> (LaunchInventory, mpsc::Receiver<()>, Candidate) {
        let exe = std::env::current_exe().unwrap();
        let file = File::open(&exe).unwrap();
        let stamp = ImageStamp::read(&file).unwrap();
        let (verifier, wake) = mpsc::sync_channel(1);
        (
            LaunchInventory {
                cache: Arc::new(Mutex::new(VerificationCache::default())),
                changed: Arc::new(Condvar::new()),
                verifier,
                reader: mpsc::sync_channel(1).0,
                name_blocked: |_| false,
                reap: Arc::default(),
            },
            wake,
            Candidate {
                title: "Fixture".into(),
                entry: r"C:\fixtures\Fixture.lnk".into(),
                raw_target: exe.clone(),
                target: exe.clone(),
                image: ImageKey { stamp, path: exe },
                shortcut_stamp: FileStamp::read(&file).unwrap(),
            },
        )
    }

    pub(super) fn verified(
        inventory: &LaunchInventory,
        entry: &Candidate,
        name: &str,
    ) -> Principal {
        let principal = Principal::Signed {
            root: [7; 32],
            cn: "Fixture signer".into(),
            organization: "Fixture organization".into(),
            program: name.into(),
        };
        inventory.cache.lock().unwrap().slots.insert(
            entry.image.clone(),
            State::Read(ImageFacts {
                principal: principal.clone(),
                original: None,
                session_writable: false,
                sha256: [7; 32],
            }),
        );
        principal
    }
}

#[cfg(feature = "test-support")]
pub fn installed_for_open_app_test(target: &str) -> (InstalledApps, String) {
    let (inventory, _wake, mut entry) = inventory_fixture::fixture();
    let path = system_windows_directory()
        .unwrap()
        .join(r"System32\cmd.exe");
    let file = lock_image_file(&path).unwrap();
    entry.title = "Command Prompt".into();
    entry.target = path;
    entry.image = ImageKey {
        stamp: ImageStamp::read(file.read_only_handle()).unwrap(),
        path: file.final_path().unwrap(),
    };
    let principal = inventory_fixture::verified(&inventory, &entry, "cmd.exe");
    let end = Instant::now() + VERIFY_TIME;
    (
        inventory.list_candidates(end, end, vec![entry], true, true, Some(target)),
        principal.to_string(),
    )
}

/// A classic entry for a mock source that does not launch a process.
#[cfg(feature = "test-support")]
pub fn installed_launch_fixture() -> InstalledApp {
    let (inventory, _wake, candidate) = inventory_fixture::fixture();
    let principal = inventory_fixture::verified(&inventory, &candidate, "fixture-editor.exe");
    InstalledApp {
        name: candidate.title.clone(),
        bundle_identity: principal.to_string(),
        path: candidate.entry.clone(),
        version: None,
        build_version: None,
        windows_entry: Some(Arc::new(InstalledWindowsEntry {
            candidate,
            principal,
            session_writable: false,
            sha256: [7; 32],
        })),
    }
}

#[cfg(test)]
mod wait_tests {
    use super::{
        inventory_fixture::{fixture, verified},
        *,
    };
    use crate::platform::windows::identity::{read_image_hash_for_test, ImageFixture};

    fn list(inventory: &LaunchInventory, entry: Candidate, end: Instant) -> InstalledApps {
        inventory.list_candidates(end, end, vec![entry], true, true, None)
    }

    #[test]
    fn windows_launch_list_omits_script_hosts_but_keeps_terminal() {
        let windows = system_windows_directory().unwrap();
        let (inventory, _wake, template) = fixture();
        let system_hosts = [
            r"system32\CMD.EXE",
            r"System32\WindowsPowerShell\v1.0\powershell.exe",
            r"SysWOW64\WindowsPowerShell\v1.0\powershell_ise.exe",
            r"SysWOW64\wscript.exe",
            r"System32\cscript.exe",
            r"SysWOW64\mshta.exe",
            r"System32\rundll32.exe",
            r"System32\msiexec.exe",
        ];
        let paths = system_hosts
            .into_iter()
            .map(|suffix| PathBuf::from(format!(r"\\?\{}", windows.join(suffix).display())))
            .chain([
                PathBuf::from(r"C:\Portable PowerShell\PWSH.exe"),
                PathBuf::from(r"C:\Apps\wt.exe"),
                PathBuf::from(r"C:\Apps\System32\cmd.exe"),
            ]);
        let entries = paths
            .enumerate()
            .map(|(index, path)| {
                let mut entry = template.clone();
                entry.title = format!("App {index}");
                entry.target = path.clone();
                entry.image.path = path;
                verified(
                    &inventory,
                    &entry,
                    &entry.image.path.file_name().unwrap().to_string_lossy(),
                );
                entry
            })
            .collect();
        let end = Instant::now() + VERIFY_TIME;
        let listed = inventory.list_candidates(end, end, entries, true, false, None);
        assert!(listed.complete);
        let names: Vec<_> = listed.apps.iter().map(|app| app.name.as_str()).collect();
        assert_eq!(names, ["App 9", "App 10"]);
    }

    fn candidate(template: Candidate, image: &ImageFixture) -> Candidate {
        let file = lock_image_file(&image.0).unwrap();
        Candidate {
            title: "Large Image".into(),
            entry: r"C:\fixtures\Large Image.lnk".into(),
            target: image.0.clone(),
            raw_target: image.0.clone(),
            image: ImageKey {
                stamp: ImageStamp::read(file.read_only_handle()).unwrap(),
                path: file.final_path().unwrap(),
            },
            ..template
        }
    }

    #[test]
    fn windows_resume_hash_completes_the_catalog_with_character_map() {
        use sha2::{Digest, Sha256};

        let (inventory, _wake, mut ready) = fixture();
        ready.title = "Character Map".into();
        let charmap = Principal::Signed {
            root: [7; 32],
            cn: "Fixture signer".into(),
            organization: "Fixture organization".into(),
            program: "charmap.exe".into(),
        };
        let (image, writer) = ImageFixture::new();
        writer.set_len(3 * 64 * 1024).unwrap();
        drop(writer);
        let slow = candidate(ready.clone(), &image);
        inventory.cache.lock().unwrap().slots.insert(
            ready.image.clone(),
            State::Read(ImageFacts {
                principal: charmap.clone(),
                original: None,
                session_writable: false,
                sha256: [7; 32],
            }),
        );
        let listed = |wait| {
            let end = Instant::now() + VERIFY_TIME;
            inventory.list_candidates(
                end,
                end,
                vec![slow.clone(), ready.clone()],
                true,
                wait,
                None,
            )
        };
        let partial = listed(false);
        assert!(!partial.complete);
        assert_eq!(partial.apps.len(), 1);
        assert_eq!(partial.apps[0].bundle_identity, charmap.to_string());
        for _ in 0..3 {
            let job = next_job(&inventory.cache).expect("the slow candidate needs no further read");
            assert_eq!(job.entry.image, slow.image);
            verify_candidate(&inventory.cache, &inventory.changed, job, |entry, hash| {
                let end = Instant::now() + VERIFY_TIME;
                inspect_with(entry, None, end, |file, path| {
                    // Permit one chunk, then expire before the next. The final
                    // slice also has time for stamp validation and the verdict.
                    let final_chunk = hash.offset() == 2 * 64 * 1024;
                    let mut checks = 0;
                    let sha256 = read_image_hash_for_test(file, hash, || {
                        checks += 1;
                        final_chunk || checks <= 3
                    })?;
                    Ok(ImageFacts {
                        principal: Principal::Unsigned {
                            sha256,
                            image_name: path.file_name().unwrap().to_str().unwrap().into(),
                        },
                        original: None,
                        session_writable: false,
                        sha256,
                    })
                })
                .map(|(_, _, facts)| facts)
            });
        }
        assert!(
            next_job(&inventory.cache).is_none(),
            "completed hash requeued"
        );

        let complete = listed(true);
        assert!(
            complete.complete,
            "the large image should finish within three slices"
        );
        assert_eq!(complete.apps.len(), 2);
        assert_eq!(complete.apps[1].bundle_identity, charmap.to_string());
        let expected = Principal::Unsigned {
            sha256: Sha256::digest(std::fs::read(&image.0).unwrap()).into(),
            image_name: image.0.file_name().unwrap().to_str().unwrap().to_owned(),
        };
        assert_eq!(complete.apps[0].bundle_identity, expected.to_string());
    }

    /// The rule itself is tested in `listed_file`. This shows that the readings
    /// of a real file reach it.
    #[cfg(debug_assertions)]
    #[test]
    fn windows_launch_look_accepts_a_moved_change_time_only_with_the_listed_bytes() {
        use cerebellum_windows::{file_change_time, set_file_times};
        use std::io::{Seek, SeekFrom, Write};

        let (_, _wake, template) = fixture();
        let (image, mut writer) = ImageFixture::new();
        let written = |file: &File| file.metadata().unwrap().last_write_time() as i64;
        let (write_time, change_time) = (written(&writer), file_change_time(&writer).unwrap());
        drop(writer);
        let listed = candidate(template, &image);
        let sha256 = |file: &LockedImageFile| {
            read_image_hash_for_test(file, &mut ImageHash::default(), || true)
        };
        let listed_sha256 = sha256(&lock_image_file(&image.0).unwrap()).unwrap();
        let look = |listed_sha256: Option<&[u8; 32]>| {
            let end = Instant::now() + VERIFY_TIME;
            inspect_with(&listed, listed_sha256, end, |file, _| {
                let sha256 = sha256(file)?;
                Ok(ImageFacts {
                    principal: Principal::Unsigned {
                        sha256,
                        image_name: "fixture.exe".into(),
                    },
                    original: None,
                    session_writable: false,
                    sha256,
                })
            })
            .map(drop)
        };
        let open = || OpenOptions::new().write(true).open(&image.0).unwrap();
        look(Some(&listed_sha256)).expect("the listed file");

        // Move the change time as Windows does, without a write.
        set_file_times(&open(), write_time, change_time + 10_000_000).unwrap();
        look(Some(&listed_sha256)).expect("the listed bytes under a moved change time");
        assert!(look(None).is_err(), "the list itself needs its own stamp");

        // Write one byte and set the write time back.
        writer = open();
        writer.seek(SeekFrom::Start(300)).unwrap();
        writer.write_all(&[1]).unwrap();
        set_file_times(&writer, write_time, change_time + 10_000_000).unwrap();
        drop(writer);
        assert!(look(Some(&listed_sha256)).is_err(), "one byte differs");
        writer = open();
        writer.seek(SeekFrom::Start(300)).unwrap();
        writer.write_all(&[0]).unwrap();
        set_file_times(&writer, write_time, change_time + 10_000_000).unwrap();
        drop(writer);
        look(Some(&listed_sha256)).expect("the listed bytes again");

        let link = image.0.with_extension("link.exe");
        std::fs::hard_link(&image.0, &link).unwrap();
        let linked = look(Some(&listed_sha256));
        std::fs::remove_file(&link).unwrap();
        assert!(linked.is_err(), "a new name for the file");
        look(Some(&listed_sha256)).expect("the second name is gone again");
    }

    #[test]
    fn windows_verifier_hint_promotes_a_queued_key_via_its_other_shortcut() {
        let (inventory, _wake, running) = fixture();
        let distinct = |title: &str| {
            let mut entry = running.clone();
            entry.title = title.into();
            entry.image.path = PathBuf::from(format!("C:\\fixtures\\{title}.exe"));
            entry
        };
        let ordinary = distinct("Ordinary");
        let unnamed = distinct("Other shortcut");
        let hinted = Candidate {
            title: "Character Map".into(),
            ..unnamed.clone()
        };
        assert!(matches!(
            inventory.cached(&running, true, false),
            Some(State::Pending)
        ));
        let in_flight = next_job(&inventory.cache).unwrap();
        let end = Instant::now() + VERIFY_TIME;
        let entries = vec![ordinary.clone(), unnamed, hinted.clone()];
        assert!(
            !inventory
                .list_candidates(end, end, entries.clone(), false, false, None)
                .complete
        );
        assert!(
            !inventory
                .list_candidates(end, end, entries, false, true, Some("character map"))
                .complete
        );
        assert!(next_job(&inventory.cache).is_none());

        let finish = |job| {
            verify_candidate(&inventory.cache, &inventory.changed, job, |_, _| {
                Err(IdentityError::Shell)
            })
        };
        finish(in_flight);
        let next = next_job(&inventory.cache).unwrap();
        assert_eq!(next.entry.image, hinted.image);
        finish(next);
        let next = next_job(&inventory.cache).unwrap();
        assert_eq!(next.entry.image, ordinary.image);
        finish(next);
        assert!(next_job(&inventory.cache).is_none());
    }

    #[test]
    fn windows_verifier_no_progress_waits_for_a_read_and_preserves_backoff() {
        let (inventory, _wake, entry) = fixture();
        assert!(matches!(
            inventory.cached(&entry, true, true),
            Some(State::Pending)
        ));
        let job = next_job(&inventory.cache).unwrap();
        verify_candidate(&inventory.cache, &inventory.changed, job, |_, _| {
            Err(IdentityError::ImageHashDeadline)
        });
        assert!(next_job(&inventory.cache).is_none());
        assert!(matches!(
            inventory.cached(&entry, false, false),
            Some(State::PendingIdle)
        ));

        assert!(matches!(
            inventory.cached(&entry, true, true),
            Some(State::Pending)
        ));
        let job = next_job(&inventory.cache).unwrap();
        verify_candidate(&inventory.cache, &inventory.changed, job, |_, _| {
            Err(IdentityError::Deadline)
        });
        assert!(matches!(
            inventory.cached(&entry, true, true),
            Some(State::Unreadable(_))
        ));
        assert!(next_job(&inventory.cache).is_none());
    }

    #[test]
    fn windows_resume_hash_cache_caps_saved_prefixes() {
        let mut cache = VerificationCache::default();
        let mut stamps = Vec::new();
        for _ in 0..2 {
            let (image, writer) = ImageFixture::new();
            drop(writer);
            let file = lock_image_file(&image.0).unwrap();
            let stamp = ImageStamp::read(file.read_only_handle()).unwrap();
            let mut hash = ImageHash::default();
            read_image_hash_for_test(&file, &mut hash, || true).unwrap();
            cache.save_hash(stamp, hash, 1);
            stamps.push((stamp, image));
        }
        assert_eq!(cache.paused.len(), 1);
        assert_eq!(cache.take_hash(stamps[1].0).offset(), 0);
        assert_eq!(cache.take_hash(stamps[0].0).offset(), 512);
        assert!(cache.paused.is_empty());
    }

    #[test]
    fn windows_a_read_waits_for_its_place_behind_two_others() {
        let (reader, receive) = mpsc::sync_channel::<ReadWork>(1);
        let end = Instant::now() + Duration::from_secs(5);
        let ran = Arc::new(Mutex::new(Vec::new()));
        let read = |name: &'static str| -> ReadWork {
            let ran = ran.clone();
            Box::new(move |_| ran.lock().unwrap().push(name))
        };
        enqueue_until(&reader, read("waiting"), end).unwrap();
        let soon = Instant::now() + Duration::from_millis(20);
        assert!(enqueue_until(&reader, read("too late"), soon).is_err());
        assert!(Instant::now() >= soon, "it gave up before its deadline");
        std::thread::scope(|scope| {
            let next = read("next");
            let sent = scope.spawn(|| enqueue_until(&reader, next, end));
            std::thread::sleep(Duration::from_millis(20));
            let mut walk = ShortcutWalk::default();
            for _ in 0..2 {
                receive.recv_timeout(Duration::from_secs(5)).unwrap()(&mut walk);
            }
            sent.join().unwrap().unwrap();
        });
        assert_eq!(*ran.lock().unwrap(), ["waiting", "next"]);
    }

    #[test]
    fn windows_open_app_pending_first_verification_serves_within_budget() {
        let (inventory, wake, entry) = fixture();
        std::thread::scope(|scope| {
            let verifier = &inventory;
            scope.spawn(move || {
                wake.recv_timeout(Duration::from_secs(2)).unwrap();
                let job = next_job(&verifier.cache).unwrap();
                let facts = ImageFacts {
                    principal: Principal::Unsigned {
                        sha256: [7; 32],
                        image_name: "fixture.exe".into(),
                    },
                    original: None,
                    session_writable: false,
                    sha256: [7; 32],
                };
                verify_candidate(&verifier.cache, &verifier.changed, job, |_, _| Ok(facts));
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
        let (inventory, _wake, entry) = fixture();
        let end = Instant::now() + Duration::from_millis(100);
        let listed = list(&inventory, entry, end);
        assert!(!listed.complete);
        assert!(listed.apps.is_empty());
        assert!(
            next_job(&inventory.cache).is_some(),
            "fixture was not queued"
        );
        assert!(
            Instant::now() >= end,
            "open did not wait for pending verification"
        );
    }

    #[test]
    fn windows_open_app_pending_first_verification_does_not_wait_for_backoff() {
        let (inventory, _wake, entry) = fixture();
        inventory
            .cache
            .lock()
            .unwrap()
            .slots
            .insert(entry.image.clone(), State::Unreadable(Instant::now()));
        let end = Instant::now() + Duration::from_secs(2);
        let listed = list(&inventory, entry, end);
        assert!(!listed.complete);
        assert!(listed.apps.is_empty());
        assert!(
            next_job(&inventory.cache).is_none(),
            "a backed-off entry was requeued"
        );
        assert!(Instant::now() < end, "open waited for a backed-off entry");
    }

    #[test]
    fn windows_open_app_pending_first_verification_counts_writable_entries_as_read() {
        let (inventory, _wake, writable) = fixture();
        let mut unrelated = writable.clone();
        unrelated.title = "Unrelated".into();
        unrelated.target = r"C:\fixtures\Unrelated.exe".into();
        unrelated.image.path = unrelated.target.clone();
        // Two paths to the same file can have different permissions.
        assert_eq!(writable.image.stamp, unrelated.image.stamp);
        let entries = vec![writable, unrelated];
        let end = Instant::now() + Duration::from_secs(2);
        assert!(
            !inventory
                .list_candidates(end, end, entries.clone(), true, false, None)
                .complete
        );
        for (entry, session_writable) in entries.iter().zip([true, false]) {
            let job = next_job(&inventory.cache).expect("each path needs its own verification");
            assert_eq!(job.entry.image, entry.image);
            verify_candidate(&inventory.cache, &inventory.changed, job, |_, _| {
                if session_writable && !Inspection::Inventory.allows_writable() {
                    return Err(IdentityError::SessionWritable);
                }
                Ok(ImageFacts {
                    principal: Principal::Unsigned {
                        sha256: [7; 32],
                        image_name: entry
                            .image
                            .path
                            .file_name()
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .into(),
                    },
                    original: None,
                    session_writable,
                    sha256: [7; 32],
                })
            });
        }
        let listed = inventory.list_candidates(end, end, entries, true, true, None);
        assert!(
            listed.complete,
            "a verified writable entry must not make the list partial"
        );
        assert_eq!(listed.apps.len(), 2);
        assert_eq!(listed.apps[0].name, "Fixture");
        assert!(listed.apps[0]
            .windows_entry
            .as_ref()
            .unwrap()
            .session_writable());
        assert_eq!(listed.apps[1].name, "Unrelated");
        assert!(!listed.apps[1]
            .windows_entry
            .as_ref()
            .unwrap()
            .session_writable());
        assert!(
            next_job(&inventory.cache).is_none(),
            "a completed verdict must not be requeued"
        );
    }
}

fn inspect(
    candidate: &Candidate,
    end: Instant,
    hash: &mut ImageHash,
    purpose: Inspection<'_>,
) -> Result<(LockedImageFile, PathBuf, ImageFacts), IdentityError> {
    inspect_with(candidate, purpose.listed_sha256(), end, |file, path| {
        installed_file_principal(file, path, end, hash, purpose.allows_writable())
    })
}

/// Look at the candidate's file through one handle that shares neither writes
/// nor deletes. `listed_file` decides whether it is still the listed one.
fn inspect_with(
    candidate: &Candidate,
    listed_sha256: Option<&[u8; 32]>,
    end: Instant,
    read: impl FnOnce(&LockedImageFile, &Path) -> Result<ImageFacts, IdentityError>,
) -> Result<(LockedImageFile, PathBuf, ImageFacts), IdentityError> {
    let unreadable = |_| IdentityError::ReadingUnavailable;
    let lock = desk_step!(
        "installed.inspect.lock_image_file",
        lock_image_file(&candidate.target)
    )
    .map_err(unreadable)?;
    let final_path =
        desk_step!("installed.inspect.final_path", lock.final_path()).map_err(unreadable)?;
    if !local_executable(&final_path) || final_path != candidate.image.path {
        desk_note!(
            "installed.inspect",
            "not the listed file: local_executable={} listed_path={}",
            local_executable(&final_path),
            final_path == candidate.image.path
        );
        return Err(IdentityError::ReadingUnavailable);
    }
    if script_host_path(&final_path) {
        return Err(IdentityError::Shell);
    }
    let looked = look(
        &candidate.image.stamp,
        listed_sha256,
        || {
            desk_step!(
                "installed.inspect.file_stamp",
                ImageStamp::read(lock.read_only_handle())
            )
            .map_err(unreadable)
        },
        || read(&lock, &final_path).map(|facts| (facts.clone(), facts.sha256)),
    );
    #[cfg(all(feature = "desk-probe", debug_assertions))]
    if !matches!(
        looked,
        Ok(Listed {
            change_time_moved: false,
            ..
        }) | Err(NotListed::Unread(_))
    ) {
        desk_note!(
            "installed.inspect",
            "{}: listed={:?}",
            match &looked {
                Ok(_) => "the change time moved since the listing, with the same bytes",
                Err(NotListed::OtherStamp) => "refused: not the listed stamp",
                Err(NotListed::MovedMeanwhile) => "refused: the stamp moved during the look",
                Err(NotListed::OtherBytes) => "refused: not the listed bytes",
                Err(NotListed::Unread(_)) => "unread",
            },
            candidate.image.stamp
        );
        trace_image_stamp("installed.inspect.stamp_now", &lock);
    }
    let facts = looked
        .map_err(|error| match error {
            NotListed::OtherStamp | NotListed::OtherBytes => IdentityError::ReadingUnavailable,
            NotListed::MovedMeanwhile => IdentityError::ProcessChanged,
            NotListed::Unread(error) => error,
        })?
        .facts;
    if Instant::now() >= end {
        desk_note!("installed.inspect", "deadline after principal read");
        return Err(IdentityError::Deadline);
    }
    Ok((lock, final_path, facts))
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
) -> io::Result<Option<Candidate>> {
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
        ImageStamp::read(file.read_only_handle())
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
    Ok(Some(Candidate {
        title,
        entry: path,
        raw_target: link.target,
        target,
        image: ImageKey {
            stamp,
            path: final_path,
        },
        shortcut_stamp,
    }))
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
    fn candidates(&mut self, end: Instant) -> (Vec<Candidate>, bool) {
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
        mut parse: impl FnMut(&mut ShortcutCache, PathBuf, bool) -> io::Result<Option<Candidate>>,
    ) -> (Vec<Candidate>, bool) {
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
    fn windows_launch_rechecks_held_target_of_renamed_script_host_shortcut() {
        let scratch =
            std::env::temp_dir().join(format!("cereb-script-link-{}", std::process::id()));
        std::fs::create_dir(&scratch).unwrap();
        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let scratch = Scratch(scratch);
        let path = scratch.0.join("Developer Tools.lnk");
        let system = system_windows_directory().unwrap().join("System32");
        // PowerShell writes the test shortcut; the shortcut itself is never run.
        let mut command =
            std::process::Command::new(system.join(r"WindowsPowerShell\v1.0\powershell.exe"));
        command
            .args(["-NoProfile", "-NonInteractive", "-Command", "$ErrorActionPreference = 'Stop'; $sh = New-Object -ComObject WScript.Shell; $link = $sh.CreateShortcut($env:CEREB_TEST_LINK); $link.TargetPath = $env:CEREB_TEST_IMAGE; $link.Save()"])
            .env("CEREB_TEST_LINK", &path)
            .env("CEREB_TEST_IMAGE", system.join("cmd.exe"));
        assert!(cerebellum_windows::spawn::spawn_command(&mut command)
            .and_then(|mut child| child.wait())
            .unwrap()
            .success());
        let candidate = shortcut(&mut ShortcutCache::default(), path, false)
            .unwrap()
            .expect("a classic no-arguments shortcut");
        assert_eq!(candidate.title, "Developer Tools");
        let result = inspect_with(&candidate, None, Instant::now() + VERIFY_TIME, |_, _| {
            panic!("a script host is refused before its file is read")
        });
        assert!(
            matches!(result, Err(IdentityError::Shell)),
            "matched the held image before checking its signer"
        );
    }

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
