//! Scope-level provenance for model-provider consent. This store records no content.
//!
//! Broca asks, before a model call, whether the calling scope has read private
//! content; a wrong "no" sends private content to a provider the person never
//! approved. So every doubt answers "yes, from every source": an unreadable
//! file, a failed or late write, a missing in-use marker, or a previous process
//! that did not shut down cleanly.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cerebellum_core::format_floor::{read_floors, DurableFormat, FormatFloor};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{AcceptedBindFacts, Frame, ModuleError, Planes};

mod activated;
pub(crate) use activated::Activated;
mod agent_marks;
mod delivery;
mod format;
mod recorder;
mod restored;
use format::SessionKey;
pub(crate) use restored::take_over as take_over_restored;
#[cfg(test)]
mod format_tests;

pub(crate) const QUERY: &str = "private_content.query";
pub(crate) const CAPABILITY: &str = "private-content-marks/v2";
/// Highest readable format. Adding a reader must not switch on a new writer.
pub const PRIVATE_CONTENT_FORMAT: DurableFormat = DurableFormat::new("private-content-marks", 4);
const RETENTION_MS: u64 = 24 * 60 * 60 * 1000;
const REFRESH_MS: u64 = 60 * 60 * 1000;
pub(crate) const FILE_NAME: &str = "private-content-marks.json";
/// Present while a process that may deliver content is running; removed only
/// by a clean shutdown that persisted every mark it made.
const MARKER_NAME: &str = "private-content-running.json";
const MAX_BYTES: u64 = 8 * 1024 * 1024;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Source {
    PersonBrowser,
    DesktopApp,
    SignedInSite,
    Unattributed,
}

const SOURCES: [Source; 3] = [
    Source::PersonBrowser,
    Source::DesktopApp,
    Source::SignedInSite,
];

/// How long a scope's mark is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Retention {
    /// A head agent (or another long-lived agent scope) keeps what it read in
    /// its context for its whole life, so its marks never expire. There is
    /// one entry per such scope, so the store grows with the number of heads,
    /// not the number of reads.
    Head,
    /// A codemode run or flow: kept 24 hours after its latest read.
    Run,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Mark {
    Legacy(u64),
    Attributed { at_ms: u64, agent_id: String },
}

impl Mark {
    fn new(now: u64, agent: Option<&str>) -> Self {
        match agent.filter(|id| !id.is_empty()) {
            Some(agent_id) => Self::Attributed {
                at_ms: now,
                agent_id: agent_id.to_owned(),
            },
            None => Self::Legacy(now),
        }
    }

    fn time(&self) -> u64 {
        match self {
            Self::Legacy(time) => *time,
            Self::Attributed { at_ms, .. } => *at_ms,
        }
    }

    fn agent(&self) -> Option<&str> {
        match self {
            Self::Legacy(_) => None,
            Self::Attributed { agent_id, .. } => Some(agent_id),
        }
    }
}

type Marks = BTreeMap<String, BTreeMap<Source, Mark>>;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u64,
    heads: Marks,
    runs: Marks,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    agents: BTreeMap<String, BTreeSet<Source>>,
    #[serde(skip)]
    sessions: format::Sessions,
}

/// The first stored shape: one map, every entry kept 24 hours.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentV1 {
    version: u64,
    scopes: Marks,
}

impl Document {
    fn empty() -> Self {
        Self {
            version: 2,
            ..Self::default()
        }
    }

    fn marks(&self, retention: Retention) -> &Marks {
        match retention {
            Retention::Head => &self.heads,
            Retention::Run => &self.runs,
        }
    }

    fn marks_mut(&mut self, retention: Retention) -> &mut Marks {
        match retention {
            Retention::Head => &mut self.heads,
            Retention::Run => &mut self.runs,
        }
    }

    fn legacy_hit(&self, scope: &str) -> bool {
        [&self.heads, &self.runs]
            .into_iter()
            .any(|rows| rows.get(scope).is_some_and(|marks| !marks.is_empty()))
    }

    /// Adds every mark of `other`, keeping the later time of a shared mark.
    fn merge(&mut self, other: &Document) {
        for retention in [Retention::Head, Retention::Run] {
            for (scope, sources) in other.marks(retention) {
                let mine = self.marks_mut(retention).entry(scope.clone()).or_default();
                for (source, time) in sources {
                    merge_mark(mine, *source, time);
                }
            }
        }
        for (agent, sources) in &other.agents {
            self.agents
                .entry(agent.clone())
                .or_default()
                .extend(sources);
        }
        self.sessions.merge(&other.sessions);
        self.version = self.version.max(other.version);
    }
}

fn merge_mark(marks: &mut BTreeMap<Source, Mark>, source: Source, incoming: &Mark) {
    let existing = marks.entry(source).or_insert_with(|| incoming.clone());
    if incoming.agent() != existing.agent() {
        *existing = Mark::Legacy(incoming.time().max(existing.time()));
    } else if incoming.time() > existing.time() {
        *existing = incoming.clone();
    }
}

/// Reads the marks file. `Ok(None)` means there is no file yet.
fn load(path: &Path) -> io::Result<Option<Document>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid private-content marks");
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(invalid());
    }
    decode(&bytes).map(Some)
}

fn decode(bytes: &[u8]) -> io::Result<Document> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid private-content marks");
    if format::requires_v4(bytes)? {
        return format::read_v4(bytes).map_err(Into::into);
    }
    let value: Value = serde_json::from_slice(bytes)?;
    let document = match value.get("version").and_then(Value::as_u64) {
        // Read as head marks, which never expire: version 1 did not record
        // whether a scope was a head, and a head's marks must not lapse.
        Some(1) => {
            let old: DocumentV1 = serde_json::from_value(value)?;
            debug_assert_eq!(old.version, 1);
            Document {
                heads: old.scopes,
                ..Document::empty()
            }
        }
        Some(2 | 3) => serde_json::from_value(value)?,
        _ => return Err(invalid()),
    };
    if document
        .heads
        .keys()
        .chain(document.runs.keys())
        .any(|scope| scope.is_empty())
    {
        return Err(invalid());
    }
    if document.agents.keys().any(|agent| agent.is_empty())
        || document
            .heads
            .values()
            .chain(document.runs.values())
            .flat_map(|marks| marks.values())
            .any(|mark| mark.agent().is_some_and(str::is_empty))
        || (document.version < 3
            && (!document.agents.is_empty()
                || document
                    .heads
                    .values()
                    .chain(document.runs.values())
                    .flat_map(|marks| marks.values())
                    .any(|mark| mark.agent().is_some())))
    {
        return Err(invalid());
    }
    Ok(document)
}

/// Validate an existing snapshot without opening or changing its file.
#[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
pub(crate) fn validate_snapshot(bytes: &[u8]) -> io::Result<()> {
    decode(bytes).map(drop)
}

#[derive(Debug)]
pub(crate) enum ReplaceError {
    /// The target was not replaced.
    BeforeRename(io::Error),
    /// The target may have been replaced, but the result is not confirmed
    /// durable. Recover the surviving image before publishing it.
    AfterRename(io::Error),
}

/// Write an owner-only file atomically, without distinguishing the phase of
/// a failure. A failed directory sync still returns its original I/O error.
pub(crate) fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_atomically(path, bytes, sync_directory).map_err(|error| match error {
        ReplaceError::BeforeRename(error) | ReplaceError::AfterRename(error) => error,
    })
}

/// Write and sync an owner-only temporary file, then rename it over the
/// target. The caller supplies its directory sync so it can also use the
/// same sync to recover durability after a rename.
pub(crate) fn replace_atomically(
    path: &Path,
    bytes: &[u8],
    sync_parent: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), ReplaceError> {
    let directory = path
        .parent()
        .expect("directory of an atomically written file");
    rename_into_place(path, directory, bytes)?;
    sync_parent(directory).map_err(ReplaceError::AfterRename)
}

fn rename_into_place(path: &Path, directory: &Path, bytes: &[u8]) -> Result<(), ReplaceError> {
    cerebellum_core::private_fs::create_dir_all_durable(directory)
        .map_err(ReplaceError::BeforeRename)?;
    let (temporary, mut file) = loop {
        let temporary = path.with_extension(format!(
            "{}.{}.tmp",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        match cerebellum_core::private_fs::create_new_file(&temporary) {
            Ok(file) => break (temporary, file),
            // A crash can strand a temporary file. Leave it alone, including
            // when the OS has reused the old process ID.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(ReplaceError::BeforeRename(error)),
        }
    };
    #[cfg(test)]
    let fault = replacement_faults::take(path);
    #[cfg(test)]
    let bytes = if fault == Some(replacement_faults::Fault::Write) {
        &bytes[..bytes.len().min(1)]
    } else {
        bytes
    };
    // On Windows File::sync_all calls FlushFileBuffers for this open temp.
    let prepared = file.write_all(bytes).and_then(|()| {
        #[cfg(test)]
        if let Some(fault @ replacement_faults::Fault::Write) = fault {
            return Err(replacement_faults::failure(&temporary, fault));
        }
        file.sync_all()
    });
    drop(file);
    let result = prepared.map_err(ReplaceError::BeforeRename).and_then(|()| {
        #[cfg(test)]
        if let Some(fault @ replacement_faults::Fault::Rename) = fault {
            return Err(ReplaceError::BeforeRename(replacement_faults::failure(
                &temporary, fault,
            )));
        }
        #[cfg(test)]
        let path = format_tests::rename_target(&temporary, path);
        rename_prepared(&temporary, path)
    });
    if matches!(result, Err(ReplaceError::BeforeRename(_))) {
        let _ = fs::remove_file(temporary);
    }
    result
}

#[cfg(test)]
pub(crate) mod replacement_faults {
    use std::{
        cell::RefCell,
        fmt, fs, io,
        path::{Path, PathBuf},
    };

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum Fault {
        Write,
        Rename,
    }

    #[derive(Debug)]
    pub(crate) struct StagedFailure {
        pub(crate) fault: Fault,
        pub(crate) temporary: PathBuf,
        pub(crate) bytes: Vec<u8>,
    }

    impl fmt::Display for StagedFailure {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "injected atomic replacement {:?} failure", self.fault)
        }
    }

    impl std::error::Error for StagedFailure {}

    thread_local! {
        static FAULT: RefCell<Option<(PathBuf, Fault)>> = const { RefCell::new(None) };
    }

    /// Fail one replacement of this target during a synchronous call.
    pub(crate) fn with_fault<T>(path: &Path, fault: Fault, run: impl FnOnce() -> T) -> T {
        struct Restore(Option<(PathBuf, Fault)>);
        impl Drop for Restore {
            fn drop(&mut self) {
                FAULT.with(|current| current.replace(self.0.take()));
            }
        }
        let _restore = Restore(FAULT.with(|current| current.replace(Some((path.into(), fault)))));
        run()
    }

    pub(super) fn take(path: &Path) -> Option<Fault> {
        FAULT.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.as_ref().is_some_and(|(target, _)| target == path) {
                slot.take().map(|(_, fault)| fault)
            } else {
                None
            }
        })
    }

    pub(super) fn failure(temporary: &Path, fault: Fault) -> io::Error {
        // Read the actual temp before cleanup, not the bytes the writer meant to stage.
        match fs::read(temporary) {
            Ok(bytes) => io::Error::new(
                io::ErrorKind::PermissionDenied,
                StagedFailure {
                    fault,
                    temporary: temporary.into(),
                    bytes,
                },
            ),
            Err(error) => error,
        }
    }
}

#[cfg(not(windows))]
fn rename_prepared(temporary: &Path, path: &Path) -> Result<(), ReplaceError> {
    fs::rename(temporary, path).map_err(ReplaceError::BeforeRename)
}

#[cfg(windows)]
fn rename_prepared(temporary: &Path, path: &Path) -> Result<(), ReplaceError> {
    cerebellum_windows::profile_fs::rename_write_through(temporary, path, true)
        .map_err(|error| windows_rename_failure(temporary, error))
}

#[cfg(windows)]
fn windows_rename_failure(temporary: &Path, error: io::Error) -> ReplaceError {
    // A write-through failure alone does not establish that the namespace
    // is unchanged. Only a source that is still present proves that here.
    match temporary.try_exists() {
        Ok(true) => ReplaceError::BeforeRename(error),
        Ok(false) | Err(_) => ReplaceError::AfterRename(error),
    }
}

#[cfg(all(test, windows))]
#[test]
fn windows_move_error_with_a_vanished_temp_has_an_unknown_outcome() {
    let home = format_tests::Scratch::new();
    let target = home.marks();
    let temp = target.with_extension("tmp");
    fs::write(&temp, b"new image").unwrap();
    let error = || io::Error::other("injected write-through failure");
    assert!(matches!(
        windows_rename_failure(&temp, error()),
        ReplaceError::BeforeRename(_)
    ));
    rename_prepared(&temp, &target).unwrap();
    assert!(matches!(
        windows_rename_failure(&temp, error()),
        ReplaceError::AfterRename(_)
    ));
    assert_eq!(fs::read(target).unwrap(), b"new image");
}

/// Make the entries of `directory` durable. Windows cannot open a directory
/// for syncing; its replace is the durability boundary, as it is for the
/// format floor writer, so there only a test fault can make this fail.
pub(crate) fn sync_directory(directory: &Path) -> io::Result<()> {
    #[cfg(test)]
    directory_faults::check(directory)?;
    #[cfg(unix)]
    File::open(directory)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = directory;
    Ok(())
}

/// Deterministic directory sync faults for tests, keyed by directory so tests
/// running in parallel never see each other's faults.
#[cfg(test)]
pub(crate) mod directory_faults {
    use std::{
        collections::BTreeMap,
        io,
        path::{Path, PathBuf},
        sync::Mutex,
    };

    static FAILING: Mutex<BTreeMap<PathBuf, io::ErrorKind>> = Mutex::new(BTreeMap::new());

    /// Every later sync of `directory` fails with `kind` until [`clear`].
    pub(crate) fn fail(directory: &Path, kind: io::ErrorKind) {
        FAILING.lock().unwrap().insert(directory.to_owned(), kind);
    }

    pub(crate) fn clear(directory: &Path) {
        FAILING.lock().unwrap().remove(directory);
    }

    pub(super) fn check(directory: &Path) -> io::Result<()> {
        match FAILING.lock().unwrap().get(directory) {
            Some(kind) => Err(io::Error::new(*kind, "injected directory fault")),
            None => Ok(()),
        }
    }
}

/// The in-use marker. A successor that finds it answers every query as marked
/// for a while: this process may have delivered content whose marks never
/// reached the file. A marker left by a running process means it stopped
/// without a clean shutdown, however long ago it started, so the successor
/// answers marked for at least 24 hours from when it found the marker. An
/// unreadable marker counts the same way. So an older build that can't parse
/// a newer marker still fails closed, and the marker needs no format floor
/// (the file that stops an older build from opening data it can't read).
#[derive(Serialize, Deserialize)]
struct Marker {
    started_ms: u64,
    fail_closed_until_ms: u64,
    /// Written only by a clean shutdown that persisted every mark it made
    /// while an inherited window was still open. The successor uses the
    /// recorded bounds, including 24 hours from this process's start, rather
    /// than adding 24 hours from discovery. Older readers use the same bounds.
    #[serde(default, skip_serializing_if = "is_false")]
    clean_shutdown: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl Marker {
    /// The window every reader, old or new, derives from the stored fields.
    fn recorded_until(&self) -> u64 {
        self.fail_closed_until_ms
            .max(self.started_ms.saturating_add(RETENTION_MS))
    }
}

fn read_marker(path: &Path, now: u64) -> u64 {
    match fs::read(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(_) => now + RETENTION_MS,
        Ok(bytes) => match serde_json::from_slice::<Marker>(&bytes) {
            Ok(marker) if marker.clean_shutdown => marker.recorded_until(),
            Ok(marker) => marker.recorded_until().max(now + RETENTION_MS),
            Err(_) => now + RETENTION_MS,
        },
    }
}

fn write_marker(
    path: &Path,
    started_ms: u64,
    fail_closed_until_ms: u64,
    clean_shutdown: bool,
) -> io::Result<()> {
    let bytes = serde_json::to_vec(&Marker {
        started_ms,
        fail_closed_until_ms,
        clean_shutdown,
    })
    .expect("marker serializes");
    write_atomically(path, &bytes)
}

struct State {
    /// The newest marks, always updated before a reply leaves.
    document: Document,
    /// The marks as last read from or written to the file.
    persisted: Document,
    /// Failed or late writes so far. A write clears `write_failed` only if no
    /// other write failed after it began.
    failures: u64,
    /// A write failed or missed its deadline since the last successful write.
    write_failed: bool,
    /// The file exists but could not be read. Its marks are unknown, and
    /// head marks never expire, so it is never written over: every query
    /// answers marked until a retry reads it. Only an operator replaces it.
    load_failed: bool,
    /// This process's in-use marker could not be written.
    marker_missing: bool,
    /// Some mark made by this process may not be on disk, so a clean shutdown
    /// keeps the in-use marker.
    unpersisted: bool,
    // A snapshot can clear pending writes only if no newer write came due.
    write_generation: u64,
    // A delivery with no key cannot be represented even after disk repair.
    keyless: bool,
    /// A previous process left its in-use marker: answer everything marked
    /// until then.
    inherited_until_ms: u64,
    started_ms: u64,
    /// The label categories activated moves made effective, per agent, as the
    /// agent-data checkpoint last read them. Kept apart from `document`, so
    /// the label file never stores them. `None` while that checkpoint can't
    /// be read: every query then answers marked. See [`activated`].
    activated: Option<activated::Activated>,
}

impl State {
    fn new(started_ms: u64) -> Self {
        Self {
            document: Document::empty(),
            persisted: Document::empty(),
            failures: 0,
            write_failed: false,
            load_failed: false,
            marker_missing: false,
            unpersisted: false,
            write_generation: 0,
            keyless: false,
            inherited_until_ms: 0,
            started_ms,
            activated: Some(activated::Activated::new()),
        }
    }

    fn fails_closed(&self, now: u64) -> bool {
        self.write_failed
            || self.keyless
            || self.marker_missing
            || self.load_failed
            || self.activated.is_none()
            || now < self.inherited_until_ms
    }
}

pub(crate) struct PrivateContent {
    state: Mutex<State>,
    // Disk work never holds the memory lock: Broca must not wait for a platform
    // read, consent answer or filesystem write to decide where content may go.
    workers: crate::blocking_permits::PermitPool,
    path: Option<PathBuf>,
    floor: FormatFloor,
    write_deadline_ms: AtomicU64,
    #[cfg(test)]
    pub(crate) write_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    #[cfg(test)]
    pub(crate) before_parent_fence: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    #[cfg(test)]
    delivery_clock: Option<Arc<AtomicU64>>,
    #[cfg(test)]
    pub(crate) after_write_snapshot: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl PrivateContent {
    pub(crate) fn in_memory() -> Self {
        Self {
            state: Mutex::new(State::new(crate::wall_clock_ms())),
            workers: crate::blocking_permits::PermitPool::new(1),
            path: None,
            floor: FormatFloor::isolated(),
            write_deadline_ms: AtomicU64::new(crate::budgets::PRIVATE_CONTENT_WRITE.cap_ms),
            #[cfg(test)]
            write_hook: Mutex::new(None),
            #[cfg(test)]
            before_parent_fence: Mutex::new(None),
            #[cfg(test)]
            delivery_clock: None,
            #[cfg(test)]
            after_write_snapshot: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_delivery_clock(&mut self, clock: Arc<AtomicU64>) {
        self.delivery_clock = Some(clock);
    }

    fn delivery_now(&self) -> u64 {
        #[cfg(test)]
        if let Some(clock) = &self.delivery_clock {
            return clock.load(Ordering::Relaxed);
        }
        crate::wall_clock_ms()
    }

    pub(crate) fn production() -> Self {
        let store = match cerebellum_core::platform_dirs::data_home() {
            Some(home) => Self::open(
                cerebellum_core::format_floor::module_directory(&home)
                    .join("private-content")
                    .join(FILE_NAME),
            ),
            // Without a data home nothing survives a restart, and no marker
            // can tell the next start so: answer everything marked for good.
            None => {
                let store = Self::in_memory();
                store.state.lock().unwrap().marker_missing = true;
                store
            }
        };
        // Startup reads the move checkpoint's activated labels right after
        // this (see `agent_data::Participant::publish_view_at_start`); until
        // then no query can clear a session.
        store.publish_activated(None);
        store
    }

    /// Opens the store at startup, before the first route is served: loads
    /// the marks, honours a marker a previous process left, and writes this
    /// process's own marker.
    pub(crate) fn open(path: PathBuf) -> Self {
        Self::open_at(path, crate::wall_clock_ms())
    }

    pub(crate) fn open_at(path: PathBuf, now: u64) -> Self {
        let store = Self {
            path: Some(path.clone()),
            floor: FormatFloor::at(
                path.parent()
                    .expect("marks directory")
                    .join(cerebellum_core::format_floor::FORMAT_FLOOR_FILE),
            ),
            ..Self::in_memory()
        };
        let marker = path.with_file_name(MARKER_NAME);
        let mut inherited = read_marker(&marker, now);
        let data = path.parent().and_then(Path::parent);
        if data.is_some_and(crate::restored::waits) {
            inherited = inherited.max(now + RETENTION_MS);
        }
        // Carry an inherited window in this process's own marker, so a crash
        // inside it still fails closed for at least as long.
        let marker_written =
            write_marker(&marker, now, inherited.max(now + RETENTION_MS), false).is_ok();
        {
            let mut state = store.state.lock().unwrap();
            *state = State::new(now);
            state.inherited_until_ms = inherited;
            state.marker_missing = !marker_written;
            match load(&path) {
                Ok(Some(document)) => {
                    state.persisted = document.clone();
                    state.document = document;
                }
                Ok(None) => {}
                Err(_) => state.load_failed = true,
            }
            prune(&mut state.document, now);
        }
        store
    }

    fn marker_path(&self) -> Option<PathBuf> {
        self.path
            .as_ref()
            .map(|path| path.with_file_name(MARKER_NAME))
    }

    pub(crate) fn health(&self) -> &'static str {
        let state = self.state.lock().unwrap();
        let now = crate::wall_clock_ms();
        if state.activated.is_none() {
            "activated_view_unavailable"
        } else if state.write_failed || state.marker_missing || state.load_failed || state.keyless {
            "unreadable"
        } else if now < state.inherited_until_ms {
            "unclean_shutdown"
        } else {
            "loaded"
        }
    }

    pub(crate) fn unreadable_store_health_message(&self) -> Option<&'static str> {
        (self.health() == "unreadable").then_some(
            "The record of private content could not be read. Content will be treated as private.",
        )
    }

    /// Try once more to save marks that did not reach the file. Without this, a
    /// mark whose write failed, with no later read to write it again, is lost
    /// once the window that the next start opens has passed. The in-use marker
    /// still stays, so the next start opens that window either way.
    ///
    /// Waits at most one write phase, and never past `end`. The write runs on a
    /// thread of its own, because the runtime waits for its blocking threads
    /// when it ends: a hung disk would then hold up the exit.
    pub(crate) async fn save_before_stop(self: &Arc<Self>, end: tokio::time::Instant) {
        let failures = {
            let state = self.state.lock().unwrap();
            if self.path.is_none() || !state.unpersisted {
                return;
            }
            state.failures
        };
        let phase = Duration::from_millis(self.write_deadline_ms.load(Ordering::Relaxed));
        let end = end.min(tokio::time::Instant::now() + phase);
        let store = Arc::clone(self);
        let _ = tokio::time::timeout_at(end, async move {
            // A write that is still hung holds the permit; don't add another.
            let permit = store.workers.acquire().await;
            let (done, finished) = tokio::sync::oneshot::channel();
            let writer = std::thread::Builder::new().name("private-content-save".into());
            let started = writer.spawn(move || {
                let _permit = permit;
                #[cfg(test)]
                store.run_write_hook();
                let _ = done.send(store.persist(failures, crate::wall_clock_ms()));
            });
            if started.is_ok() {
                let _ = finished.await;
            }
        })
        .await;
    }

    /// Called by the draining (SIGTERM) teardown after the last reply. Removes
    /// the in-use marker only when every mark this process made reached the
    /// file and no earlier unclean shutdown's window is still open. With every
    /// mark persisted but a window open, it records the clean shutdown and
    /// that window. The start time in the marker can extend the next reader's
    /// window (see `Marker::recorded_until`). Otherwise the running marker
    /// stays and the next start treats it as a crash.
    pub(crate) fn shut_down_cleanly(&self) {
        self.shut_down_cleanly_at(crate::wall_clock_ms());
    }

    pub(crate) fn shut_down_cleanly_at(&self, now: u64) {
        let Some(marker) = self.marker_path() else {
            return;
        };
        let state = self.state.lock().unwrap();
        // A missed write deadline always leaves the running marker, even if a
        // later write repairs the store for this process's queries.
        if state.unpersisted
            || state.failures != 0
            || state.write_failed
            || state.marker_missing
            || state.load_failed
            || state.keyless
        {
            return;
        }
        if now < state.inherited_until_ms {
            // A failed rewrite leaves the running marker, which reads as a
            // crash: more conservative, never less.
            let _ = write_marker(&marker, state.started_ms, state.inherited_until_ms, true);
            return;
        }
        let _ = fs::remove_file(&marker);
        #[cfg(unix)]
        if let Some(directory) = marker.parent() {
            let _ = File::open(directory).and_then(|directory| directory.sync_all());
        }
    }

    /// The scopes holding head marks and run marks, in that order.
    #[cfg(test)]
    pub(crate) fn state_for_test(&self) -> (Vec<String>, Vec<String>) {
        let state = self.state.lock().unwrap();
        (
            state
                .document
                .heads
                .keys()
                .cloned()
                .chain(
                    state
                        .document
                        .sessions
                        .heads
                        .keys()
                        .map(|key| key.scope_ref.clone()),
                )
                .collect(),
            state
                .document
                .runs
                .keys()
                .cloned()
                .chain(
                    state
                        .document
                        .sessions
                        .runs
                        .keys()
                        .map(|key| key.scope_ref.clone()),
                )
                .collect(),
        )
    }

    #[cfg(test)]
    pub(crate) async fn wait_for_writer(&self) {
        tokio::time::timeout(crate::test_support::HANG_GUARD, async {
            loop {
                drop(self.workers.acquire().await);
                {
                    let state = self.state.lock().unwrap();
                    if !state.unpersisted || state.write_failed {
                        break;
                    }
                }
                // A propagation may have scheduled a write whose task has
                // not yet taken the permit.
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("private-content writer did not finish");
    }

    /// A shared build server's disk can take longer than the production
    /// deadline to sync while it flushes build output. Tests of durability,
    /// rather than of the deadline, lengthen it so they cannot flake into the
    /// fail-closed path.
    #[cfg(test)]
    pub(crate) fn set_write_deadline(&self, deadline: Duration) {
        self.write_deadline_ms
            .store(deadline.as_millis() as u64, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn answer(&self, scopes: &[&str], now: u64) -> Value {
        let mut state = self.state.lock().unwrap();
        prune(&mut state.document, now);
        if state.fails_closed(now) || scopes.iter().any(|scope| state.document.legacy_hit(scope)) {
            recorder::closed_answer()
        } else {
            json!({"private_content": false, "sources": []})
        }
    }

    /// Marks one scope directly. Replies mark through `mark_delivered`.
    #[cfg(test)]
    pub(crate) async fn mark(self: &Arc<Self>, scope: &str, retention: Retention, source: Source) {
        self.mark_at(scope, retention, source, crate::wall_clock_ms())
            .await;
    }

    #[cfg(test)]
    pub(crate) async fn mark_at(
        self: &Arc<Self>,
        scope: &str,
        retention: Retention,
        source: Source,
        now: u64,
    ) {
        self.mark_all(&[(scope.to_owned(), retention)], source, now)
            .await;
    }

    /// Records `source` for every target in memory, then waits a bounded time
    /// for the file to catch up when it must.
    #[cfg(test)]
    async fn mark_all(self: &Arc<Self>, targets: &[(String, Retention)], source: Source, now: u64) {
        if let Some(failures) = self.record(targets, &[source], now) {
            self.write(failures, now).await;
        }
    }

    /// Records the marks in memory. Returns the failure count to write
    /// against when the file must be written, `None` when it need not be.
    #[cfg(test)]
    fn record(&self, targets: &[(String, Retention)], sources: &[Source], now: u64) -> Option<u64> {
        self.record_agent(targets, sources, now, None)
    }

    #[cfg(test)]
    fn record_agent(
        &self,
        targets: &[(String, Retention)],
        sources: &[Source],
        now: u64,
        agent: Option<&str>,
    ) -> Option<u64> {
        targets.iter().fold(None, |pending, (scope, retention)| {
            self.record_legacy(scope, *retention, sources, now, agent)
                .or(pending)
        })
    }

    #[cfg(test)]
    fn run_write_hook(&self) {
        let hook = self.write_hook.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    async fn write(self: &Arc<Self>, failures: u64, now: u64) -> bool {
        // One deadline covers waiting for the single writer permit and the
        // write itself, so a slow or hung disk delays a content reply by at
        // most this phase. Writes are serialized by the one-permit pool: each
        // snapshots the whole document, so a later write never loses an
        // earlier one's marks. A hung write keeps its permit until its thread
        // really ends; later marks wait out their deadline and fail closed
        // without starting more blocking jobs.
        let store = Arc::clone(self);
        let written = tokio::time::timeout(
            Duration::from_millis(self.write_deadline_ms.load(Ordering::Relaxed)),
            async move {
                let permit = store.workers.acquire().await;
                tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    #[cfg(test)]
                    store.run_write_hook();
                    let written = store.persist(failures, now);
                    if written.is_err() {
                        store.extend_marker(now);
                    }
                    written
                })
                .await
            },
        )
        .await;
        if !matches!(written, Ok(Ok(Ok(())))) {
            // The reply is sent anyway; the store instead answers every
            // query as marked until a later write succeeds, and keeps its
            // in-use marker so a restart does too.
            self.fail_closed();
            return false;
        }
        true
    }

    fn fail_closed(&self) {
        let mut state = self.state.lock().unwrap();
        state.failures += 1;
        state.write_failed = true;
        state.unpersisted = true;
    }

    /// After a failed write, a successor that finds this process's marker
    /// must fail closed for 24 hours from the failure, not only from this
    /// process's start. Best effort: the disk may be what failed.
    fn extend_marker(&self, now: u64) {
        let Some(marker) = self.marker_path() else {
            return;
        };
        let (started, inherited) = {
            let state = self.state.lock().unwrap();
            (state.started_ms, state.inherited_until_ms)
        };
        let _ = write_marker(&marker, started, inherited.max(now + RETENTION_MS), false);
    }

    /// Writes the current document atomically. `failures` is the failure
    /// count seen when the mark that needed this write was recorded.
    fn persist(&self, failures: u64, now: u64) -> io::Result<()> {
        let path = self.path.as_ref().expect("durable marks path");
        if self.state.lock().unwrap().load_failed {
            // The file's marks were never read. Read them now, or leave the
            // file alone: writing this process's marks over it would erase
            // every scope it recorded.
            let loaded = load(path)?;
            let mut state = self.state.lock().unwrap();
            if let Some(mut loaded) = loaded {
                prune(&mut loaded, now);
                prune(&mut state.document, now);
                state.document.merge(&loaded);
                state.persisted = loaded;
            }
            state.load_failed = false;
        }
        let marker_missing = self.state.lock().unwrap().marker_missing;
        if marker_missing {
            let marker = self.marker_path().expect("durable marker path");
            let (started, inherited) = {
                let state = self.state.lock().unwrap();
                (state.started_ms, state.inherited_until_ms)
            };
            write_marker(
                &marker,
                started,
                inherited.max(started + RETENTION_MS),
                false,
            )?;
            self.state.lock().unwrap().marker_missing = false;
        }
        let floor = read_floors(self.floor.path().expect("durable floor path"))
            .map_err(io::Error::other)?;
        let version = floor.get(PRIVATE_CONTENT_FORMAT.name).copied().unwrap_or(0);
        PRIVATE_CONTENT_FORMAT
            .refuse_newer(version)
            .map_err(io::Error::other)?;
        let (mut document, generation) = {
            let state = self.state.lock().unwrap();
            (state.document.clone(), state.write_generation)
        };
        #[cfg(test)]
        {
            let hook = self.after_write_snapshot.lock().unwrap().clone();
            if let Some(hook) = hook {
                hook();
            }
        }
        document.version = document.version.max(version);
        // Select from the snapshot being written. An import can trigger a
        // retry of pending exact marks, but importing flags alone adds no rows.
        if !document.sessions.is_empty() {
            document.version = document.version.max(format::EXACT_SESSION_VERSION);
        }
        let bytes = format::write_document(&document)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(io::Error::other("private-content marks exceed size limit"));
        }
        self.floor
            .raise(DurableFormat::new(
                PRIVATE_CONTENT_FORMAT.name,
                document.version,
            ))
            .map_err(io::Error::other)?;
        write_atomically(path, &bytes)?;
        // Recorded while still holding the writer permit, so the persisted
        // copy always matches the newest file on disk.
        let mut state = self.state.lock().unwrap();
        state.document.version = state.document.version.max(document.version);
        state.persisted = document;
        // If another mark's write failed or timed out after this mark read the
        // failure count, this write does not clear the failed state; the next
        // write, which reads the updated count, can.
        if state.failures == failures {
            state.write_failed = false;
            if state.write_generation == generation {
                state.unpersisted = false;
            }
        }
        Ok(())
    }
}

/// Run marks lapse 24 hours after their latest read; head marks never do.
fn prune(document: &mut Document, now: u64) {
    document.runs.retain(|_, sources| {
        sources.retain(|_, mark| now.saturating_sub(mark.time()) < RETENTION_MS);
        !sources.is_empty()
    });
    document.sessions.prune(now);
}

/// Browser reply fields that never carry page or screen content. Paths name
/// fixed diagnostics, opaque handles, counts, or origins without paths or queries.
/// The result-schema privacy test and `carries_content` share this table so
/// metadata classification cannot drift between testing and reply delivery.
pub(crate) const BROWSER_METADATA_FIELDS: &[&str] = &[
    "browser",
    "outcome",
    "ask_id",
    "reason",
    "remedy",
    "settled",
    "settlement_reason",
    "input_dispatched",
    "effect_status",
    "expires_in_ms",
    "handoff",
    "needs_person.kind",
    "needs_person.site",
    "tab",
    "connected",
    "origin",
    "connection_epoch",
    "interaction_epoch",
    "extension_revision",
    "tabs.[].tab",
    "tabs.[].claim",
    "tabs.[].interaction_epoch",
    // A host and its port, never a path, a query or the page's title.
    "tabs.[].site",
    "snapshot_id",
    // Closed enum describing the report's shape, not its page text.
    "state_report",
    "wait",
    "truncated",
    "refs_truncated",
    "omitted_frames",
    // Origins without a path or a query, and how many more there are.
    "embedded_blocked.[]",
    "embedded_blocked_more",
    "frame_note",
    "image.mime",
    "image.width_px",
    "image.height_px",
    "image_width_px",
    "image_height_px",
    "popup_activated_briefly",
    "observer_available",
    "revoked",
    "detail.field",
    "detail.reason_code",
    "detail.decision",
    "detail.consent",
    "detail.ask_id",
    "detail.reason",
    "detail.attempted_origin",
    "detail.required.tier",
    "detail.required.credential",
    "detail.required.financial",
    "detail.grant_request.origins.[]",
    "detail.grant_request.severity_tier",
    "detail.grant_request.hazards.[]",
    "detail.method",
    "detail.code",
    "detail.message",
    "detail.extension_revision",
    "detail.required_revision",
    "detail.step",
    "detail.problem",
    "detail.check",
    // Names from a closed enum of classification record fields, never values.
    "detail.changed_fields.[]",
    "detail.cause",
    // A word from a closed list in `tool_result::refusal_text`.
    "detail.cancel_cause",
    "detail.history_entry_changed",
    "detail.history_index_changed",
    "detail.history_length_changed",
    "detail.url_changed",
    "detail.loader_changed",
];

/// Inspect the returned payload, not the requested action or its outcome: an
/// input refusal can still return the application's changed state.
fn carries_content(reply: &Value) -> bool {
    let nonempty_text = |value: &Value| value.as_str().is_some_and(|text| !text.is_empty());
    reply.as_object().is_some_and(|fields| {
        fields.iter().any(|(field, value)| {
            if BROWSER_METADATA_FIELDS.contains(&field.as_str()) {
                return false;
            }
            match field.as_str() {
                "state_text" => nonempty_text(value),
                // A handle delivers pixels through image.resolve even when
                // inline bytes are withheld. Mark before sending the handle.
                "image_handle" => nonempty_text(value),
                // Even an empty value or an unselected index reveals page state.
                "value" => value.is_string(),
                "selectedIndex" => value.is_i64(),
                "image" => value.get("data_b64").is_some_and(nonempty_text),
                "detail" => value.get("hit_name").is_some_and(nonempty_text),
                "read_page" => carries_content(value),
                _ => false,
            }
        })
    })
}

/// The computer_use refusals that stay unmarked, each with the only top-level
/// fields and `detail` fields it may carry. Each is built from fixed strings,
/// the caller's own argument names and internal step names, never from what
/// the desktop reports:
/// - `invalid_request` {field, reason}: `computer_capability/mod.rs`
///   `invalid_read_state_request`, `element_actions.rs` and `takeover.rs`
///   `invalid`; `field` is the caller's argument name, `reason` a fixed code.
/// - `screen_locked`: `mod.rs` `screen_locked_reply` and, for a call the lock
///   stopped part-way, `screen_lock.rs`; fixed text, at most with the names of
///   the keys the caller asked for.
/// - `audit_unavailable` {remedy}: when a caller retries a request under the
///   same identifier, it can receive this saved refusal. Its remedy is fixed text.
/// - `permission_missing`: `permissions.rs` `refusal`; the permission and its
///   state are fixed vocabulary, the remedy names a System Settings pane.
/// - `blocking_capacity_exhausted`: `quarantine.rs` `capacity_exhausted_reply`;
///   step and call are internal names.
/// - `cancelled` with no other field: `mod.rs`, a call stopped before work.
///
/// The same outcome with any other field marks: other builders of these
/// outcomes add fields (for example an app's name in a consent refusal).
const DESKTOP_REFUSALS_WITHOUT_APP_TEXT: &[(&str, &[&str], &[&str])] = &[
    ("invalid_request", &["field", "reason"], &[]),
    ("screen_locked", &["reason", "remedy"], &[]),
    ("audit_unavailable", &["remedy"], &[]),
    (
        "permission_missing",
        &["detail", "remedy"],
        &["permission", "state"],
    ),
    (
        "blocking_capacity_exhausted",
        &["detail", "remedy"],
        &["dispatched", "step", "call"],
    ),
    ("cancelled", &[], &[]),
];

fn desktop_reply_is_content_free(reply: &Value) -> bool {
    let Some(fields) = reply.as_object() else {
        return false;
    };
    let Some(outcome) = reply.get("outcome").and_then(Value::as_str) else {
        return false;
    };
    let Some((_, allowed, detail_allowed)) = DESKTOP_REFUSALS_WITHOUT_APP_TEXT
        .iter()
        .find(|(refusal, _, _)| *refusal == outcome)
    else {
        return false;
    };
    let detail_free = match reply.get("detail") {
        None => true,
        Some(Value::Object(detail)) => detail.iter().all(|(field, value)| {
            detail_allowed.contains(&field.as_str()) && !value.is_object() && !value.is_array()
        }),
        Some(_) => false,
    };
    detail_free
        && fields.iter().all(|(field, value)| {
            field == "outcome"
                || (allowed.contains(&field.as_str())
                    && (field == "detail" || !value.is_object() && !value.is_array()))
        })
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ReplyPlane {
    PersonBrowser,
    // Linux does not enable desktop-app access in production, but tests still
    // exercise the desktop-app reply path.
    #[cfg_attr(
        not(any(target_os = "macos", target_os = "windows", test)),
        allow(dead_code)
    )]
    DesktopApp,
    /// The agent's own browser, answering the call that read the page: the
    /// calling route's profile is the one that was read.
    OwnBrowser,
    /// A retained own-browser reply replayed by call key. Retained replies are
    /// found by principal and call key alone, so the receiving route's profile
    /// may not be the one that read the page; it always counts as a signed-in
    /// site.
    OwnBrowserReplay,
}

pub(crate) fn replay_plane(reply: &Value) -> ReplyPlane {
    let reply = reply.get("result").unwrap_or(reply);
    let reply = reply.get("structuredContent").unwrap_or(reply);
    if reply["browser"] == "user" {
        ReplyPlane::PersonBrowser
    } else if reply.get("context").is_some() {
        ReplyPlane::OwnBrowserReplay
    } else {
        ReplyPlane::DesktopApp
    }
}

pub(crate) async fn send_reply(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    plane: ReplyPlane,
    writer: &tokio::sync::mpsc::Sender<Frame>,
    address: (u8, u16, u32, u64),
    reply: Value,
) -> Result<(), ModuleError> {
    let (ver, channel, epoch, corr) = address;
    let response = crate::tool_response_frame(ver, channel, epoch, corr, reply)?;
    let delivered: Value = serde_json::from_slice(&response.body).map_err(ModuleError::Json)?;
    mark_delivered(planes, facts, plane, &delivered).await;
    crate::send(writer, response).await
}

pub(crate) async fn mark_delivered(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    plane: ReplyPlane,
    delivered: &Value,
) {
    if let Some(source) = classify_delivered(planes, &facts.identity, plane, delivered) {
        write_delivery_marks(planes, facts, &[source]).await;
    }
}

pub(crate) fn classify_delivered(
    planes: &Planes,
    identity: &cerebellum_core::identity::RouteIdentity,
    plane: ReplyPlane,
    delivered: &Value,
) -> Option<Source> {
    let delivered = delivered.get("result").unwrap_or(delivered);
    let reply = delivered.get("structuredContent").unwrap_or(delivered);
    let content = carries_content(reply)
        || delivered
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|parts| {
                parts.iter().any(|part| {
                    part["type"] == "image"
                        && part["data"].as_str().is_some_and(|data| !data.is_empty())
                })
            });
    match plane {
        ReplyPlane::PersonBrowser => content.then_some(Source::PersonBrowser),
        // The production computer plane delivers replies that violate their
        // schema unchanged, and app text appears in many fields (app lists,
        // matched apps, candidates), so every desktop reply marks unless it is
        // a refusal known to carry none.
        ReplyPlane::DesktopApp => {
            (content || !desktop_reply_is_content_free(reply)).then_some(Source::DesktopApp)
        }
        ReplyPlane::OwnBrowser => {
            let profile = crate::browser_signed_in::SignedInDomains::profile_name(identity);
            (content
                && planes
                    .signed_in
                    .has_login_evidence(&identity.agent_project_id, &profile))
            .then_some(Source::SignedInSite)
        }
        ReplyPlane::OwnBrowserReplay => content.then_some(Source::SignedInSite),
    }
}

pub(crate) async fn write_delivery_marks(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    sources: &[Source],
) {
    if sources.is_empty() {
        return;
    }
    let now = planes.private_content.delivery_now();
    if let Some(failures) = delivery::record(planes, facts, sources, now) {
        planes.private_content.write(failures, now).await;
    }
}

pub(crate) fn is_broca(principal: &Option<subc_protocol::Principal>) -> bool {
    matches!(principal, Some(subc_protocol::Principal::Reserved { module_id }) if module_id == "broca")
}

pub(crate) fn bind_admitted(
    principal: &Option<subc_protocol::Principal>,
    target: &subc_protocol::RouteTarget,
) -> bool {
    is_broca(principal)
        && matches!(target, subc_protocol::RouteTarget::ManagementSurface { module_id } if module_id == "cerebellum")
}

pub(crate) async fn handle(
    frame: &Frame,
    writer: &tokio::sync::mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    planes: &Planes,
    request: &serde_json::Map<String, Value>,
) -> Result<(), ModuleError> {
    let (ver, channel, epoch, corr) = (
        frame.header.ver,
        frame.header.channel,
        frame.header.epoch,
        frame.header.corr,
    );
    if !is_broca(&facts.principal) {
        return crate::send_route_error(
            writer,
            ver,
            channel,
            epoch,
            corr,
            "principal_denied",
            "private-content queries need reserved:broca",
        )
        .await;
    }
    let scopes = match crate::broker_scopes::Requested::query(request) {
        Ok(parsed) => parsed,
        Err((field, reason)) => {
            return crate::send_invalid_request_response(
                writer, ver, channel, epoch, corr, &field, reason,
            )
            .await
        }
    };
    let reply = agent_marks::query(planes, &scopes).await;
    crate::send_tool_response(writer, ver, channel, epoch, corr, reply).await
}

#[cfg(test)]
mod marker_tests {
    use super::*;

    use format_tests::Scratch;

    fn marked(store: &PrivateContent, now: u64) -> bool {
        store.answer(&["unmarked"], now)["private_content"] == true
    }

    const DAY: u64 = RETENTION_MS;

    /// A process that ran for more than a day and then died without its
    /// shutdown teardown may have delivered content whose mark never reached
    /// the file. Its marker is past the deadline it wrote at startup, but it
    /// still proves an unclean stop.
    #[test]
    fn a_marker_left_by_a_process_older_than_a_day_still_answers_marked() {
        let scratch = Scratch::new();
        let path = scratch.0.join(FILE_NAME);
        drop(PrivateContent::open_at(path.clone(), 1_000));
        // No shutdown: the process died two days after it started.
        let found = 1_000 + 2 * DAY;
        let successor = PrivateContent::open_at(path, found);
        assert!(marked(&successor, found));
        assert!(marked(&successor, found + DAY - 1));
        assert!(!marked(&successor, found + DAY));
    }

    /// The process that first discovers a crash records its own start plus
    /// one day. A later crash extends the window from its discovery.
    #[test]
    fn a_clean_shutdown_keeps_only_its_window_and_a_later_crash_extends_it() {
        let scratch = Scratch::new();
        let path = scratch.0.join(FILE_NAME);
        let marker = path.with_file_name(MARKER_NAME);
        drop(PrivateContent::open_at(path.clone(), 1_000));
        let second_start = 2_000;
        let second = PrivateContent::open_at(path.clone(), second_start);
        let window = second_start + DAY;
        assert!(marked(&second, second_start));
        second.shut_down_cleanly_at(second_start + 10);
        let recorded: Value = serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
        assert_eq!(recorded["clean_shutdown"], true, "{recorded}");
        assert_eq!(recorded["fail_closed_until_ms"], window, "{recorded}");

        let third_start = window - 100;
        let third = PrivateContent::open_at(path.clone(), third_start);
        assert!(marked(&third, third_start));
        assert!(
            !marked(&third, window),
            "a recorded clean shutdown must not open a new day"
        );
        // The third process dies inside the window.
        drop(third);
        let found = third_start + DAY / 2;
        let fourth = PrivateContent::open_at(path, found);
        assert!(marked(&fourth, window + 1));
        assert!(marked(&fourth, found + DAY - 1));
        assert!(!marked(&fourth, found + DAY));
    }

    #[test]
    fn a_second_clean_handoff_can_extend_the_window_from_the_previous_start() {
        let scratch = Scratch::new();
        let path = scratch.0.join(FILE_NAME);
        drop(PrivateContent::open_at(path.clone(), 1_000));
        let found = 2_000;
        let first = PrivateContent::open_at(path.clone(), found);
        first.shut_down_cleanly_at(found + 10);
        drop(first);

        let hour = 3_600_000;
        let second_start = found + 2 * hour;
        let second = PrivateContent::open_at(path.clone(), second_start);
        assert!(marked(&second, second_start));
        second.shut_down_cleanly_at(second_start + 10);
        drop(second);

        let next = PrivateContent::open_at(path, found + 3 * hour);
        assert!(marked(&next, found + DAY));
        assert!(marked(&next, second_start + DAY - 1));
        assert!(!marked(&next, second_start + DAY));
    }

    /// A build from before the clean-shutdown field reads its marker with
    /// this shape, ignoring unknown fields. It must derive the same window as
    /// this build does from a clean-shutdown marker.
    #[test]
    fn an_older_reader_derives_the_same_window_from_a_clean_shutdown_marker() {
        #[derive(Deserialize)]
        struct OldMarker {
            started_ms: u64,
            fail_closed_until_ms: u64,
        }
        let scratch = Scratch::new();
        let path = scratch.0.join(FILE_NAME);
        let marker = path.with_file_name(MARKER_NAME);
        drop(PrivateContent::open_at(path.clone(), 1_000));
        let second = PrivateContent::open_at(path, 5_000);
        second.shut_down_cleanly_at(5_010);
        let bytes = fs::read(&marker).unwrap();
        let old: OldMarker = serde_json::from_slice(&bytes).unwrap();
        let old_window = old
            .fail_closed_until_ms
            .max(old.started_ms.saturating_add(RETENTION_MS));
        let later = 5_000 + DAY / 2;
        assert_eq!(read_marker(&marker, later), old_window);
        assert_eq!(old_window, 5_000 + DAY);
    }
}

#[cfg(test)]
mod growth_tests {
    use super::*;
    use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeStamp};

    /// Worker refs currently have the same permanent retention as heads. Keep
    /// this characterization until an authoritative scope-end signal can
    /// retire them without making historical privacy queries answer public.
    #[tokio::test]
    async fn audit_worker_head_growth_reaches_the_cap_and_then_fails_closed() {
        const EIGHT_MIB: u64 = 8 * 1024 * 1024;
        assert_eq!(MAX_BYTES, EIGHT_MIB);
        let scratch = format_tests::Scratch::new();
        let path = scratch.0.join(FILE_NAME);
        fs::write(
            &path,
            br#"{"version":4,"heads":{},"runs":{},"sessions":[]}"#,
        )
        .unwrap();
        let store = Arc::new(PrivateContent::open_at(path.clone(), 1));
        // This test is about the size cap, not the write deadline: a loaded
        // test run can take longer than the production deadline to fsync,
        // which would fail the store closed for the wrong reason.
        store.set_write_deadline(crate::test_support::HANG_GUARD);
        let principal = subc_protocol::Principal::Reserved {
            module_id: "prefrontal".into(),
        };
        let mut stamp = ScopeStamp::new(principal, "worker", 0, ScopeKind::Worker)
            .with_attributes(ScopeAttributes::new().with_agent_id(Some("agent".into())));
        let retention = delivery::retention(&stamp);
        assert_eq!(retention, Retention::Head);

        let record = |stamp: &ScopeStamp| {
            store.record_exact(
                &SessionKey::from_stamp(stamp).unwrap(),
                retention,
                &[Source::SignedInSite],
                1,
                Some("agent"),
            )
        };
        let worker_ref = |worker| format!("worker:agent-0123456789abcdef:task-{worker:032x}");
        let mut failures = None;
        for worker in 0..100 {
            stamp.scope_ref = worker_ref(worker);
            failures = record(&stamp);
        }
        assert!(store.write(failures.unwrap(), 1).await);
        let mut probe = stamp.clone();
        for worker in 0..100 {
            probe.scope_ref = worker_ref(worker);
            assert_eq!(
                store.answer_exact_at(&probe, 1)["sources"],
                json!(["signed_in_site"]),
                "worker {worker}"
            );
        }
        let original = stamp.clone();
        let original_size = fs::metadata(&path).unwrap().len();

        // Reusing an opaque ref does not bound its permanent history: each
        // epoch adds a row. Measure one row on disk, then use equally wide
        // epoch numbers so the next row after the last fitting one overflows.
        let first = 100_000;
        stamp.scope_epoch = first;
        assert!(store.write(record(&stamp).unwrap(), 1).await);
        let size = fs::metadata(&path).unwrap().len();
        assert!(size > original_size);
        let row_bytes = size - original_size;
        let remaining = (EIGHT_MIB - size) / row_bytes;
        assert!(remaining > 0);
        let over_limit = first + remaining + 1;
        assert!(over_limit < 1_000_000);
        for epoch in first + 1..over_limit {
            stamp.scope_epoch = epoch;
            failures = record(&stamp);
        }
        assert!(store.write(failures.unwrap(), 1).await);
        let before = fs::read(&path).unwrap();
        assert_eq!(before.len() as u64, size + remaining * row_bytes);
        assert!(before.len() as u64 <= EIGHT_MIB);
        assert!(before.len() as u64 + row_bytes > EIGHT_MIB);
        let later = 1 + RETENTION_MS * 3;
        for retained in [&original, &stamp] {
            assert_eq!(
                store.answer_exact_at(retained, later)["sources"],
                json!(["signed_in_site"])
            );
        }
        stamp.scope_epoch = over_limit;
        assert_eq!(store.answer_exact_at(&stamp, later)["sources"], json!([]));
        let floor = scratch.0.join("format-floor.json");
        let prior_floor = fs::read(&floor).unwrap();
        let failures = record(&stamp).unwrap();
        let error = store.persist(failures, 1).unwrap_err();
        assert_eq!(error.to_string(), "private-content marks exceed size limit");
        assert!(!store.write(failures, 1).await);
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(fs::read(floor).unwrap(), prior_floor);
        assert_eq!(store.health(), "unreadable");
        let answer = store.answer(&["unmarked"], later);
        assert_eq!(answer["private_content"], true);
        assert_eq!(answer["sources"], serde_json::to_value(SOURCES).unwrap());
        let state = store.state.lock().unwrap();
        assert_eq!(state.document.sessions.heads.len() as u64, 102 + remaining);
        assert!(state.document.sessions.runs.is_empty());
        assert!(state.write_failed);
    }
}
