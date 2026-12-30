//! In-memory stand-ins for every seam a capture touches, shared by this
//! module's tests and the management-dispatch tests in `lib.rs`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cerebellum_core::identity::AcceptedBindFacts;
use serde_json::{json, Value};

use crate::browser_launch::BrowserProcessLiveness;
use crate::browser_session::NavigationDriveError;

use super::vault::{BoxFuture, CookieVault, VaultReachError, VaultRoute};
use super::{
    BackupExclusion, CaptureBrowser, CaptureCandidate, CaptureDriveError, CaptureEnv, CaptureFs,
    CaptureLaunchRefusal, CaptureLauncher, CaptureModule, CaptureNavigateError, CapturePlacement,
    CookieHeader, CookieHeaderError, ProfileIdentity, RemovalGate, ResidueEntry, ScratchEvidence,
    ScratchIdentity, ScratchKind, SessionProbe, SignInWindow, StableIdentity, ToolError,
};
use crate::launch_recovery::{ProcessReading, ProfileEvidence, SingletonLockReading};

/// Evidence that no browser uses a directory: every process read, none
/// names it, and Chrome's lock is absent.
pub(crate) fn unused_profile_evidence() -> ProfileEvidence {
    ProfileEvidence {
        processes: ProcessReading::NoneNamesDirectory { examined: 1 },
        singleton_lock: SingletonLockReading::Absent,
    }
}

/// What one scripted verification load reports.
#[derive(Clone, Debug)]
pub(crate) enum ScriptedVerification {
    /// The load ended on this URL with this status, and the page did or did
    /// not show a credential field. `None` for the URL means the URL that
    /// was requested, as a working session leaves it.
    Ends {
        final_url: Option<String>,
        status: Option<u16>,
        credential_field: bool,
    },
    /// The browser could not carry out the load.
    DriveFails,
    /// The load failed, as the browser driver reports it.
    Fails(NavigationDriveError),
}

impl ScriptedVerification {
    /// A load that stays on the requested URL and answers 200.
    pub(crate) fn works() -> Self {
        Self::Ends {
            final_url: None,
            status: Some(200),
            credential_field: false,
        }
    }

    /// A load sent to the sign-in host, as Ollama sends an expired session.
    pub(crate) fn redirected_off_origin() -> Self {
        Self::Ends {
            final_url: Some("https://signin.ollama.com/?return=settings".to_string()),
            status: Some(200),
            credential_field: true,
        }
    }
}

/// Every verification the fake browsers ran, shared with the test.
#[derive(Clone, Default)]
pub(crate) struct Verifications {
    /// Start and end of each verification, in order.
    pub(crate) spans: Arc<Mutex<Vec<(Instant, Instant)>>>,
    in_flight: Arc<AtomicUsize>,
    /// The most verifications ever running at once.
    pub(crate) max_in_flight: Arc<AtomicUsize>,
}

impl Verifications {
    pub(crate) fn count(&self) -> usize {
        self.spans.lock().unwrap().len()
    }
}

/// Claustrum's producer-pinned wire contract for `credential.deposit_cookie`,
/// copied byte for byte from claustrum 1246105f,
/// `crates/credentials-module/tests/fixtures/deposit_cookie_wire_contract.json`.
/// See the README beside the copy.
pub(crate) const DEPOSIT_CONTRACT: &str =
    include_str!("../../tests/fixtures/deposit_cookie_wire_contract.json");

/// The exact reply bytes the contract fixture gives for `case`.
pub(crate) fn contract_reply(case: &str) -> Vec<u8> {
    let fixture: Value = serde_json::from_str(DEPOSIT_CONTRACT).unwrap();
    fixture[case]
        .as_str()
        .unwrap_or_else(|| panic!("the contract fixture has no {case}"))
        .as_bytes()
        .to_vec()
}

/// A value planted in the fake browser's cookies so leak tests can look for it.
pub(crate) const PLANTED_VALUE: &str = "ck-planted-cookie-value-9e3b71";
pub(crate) const ROOT: &str = "/fake-tmp/ck-cerebellum-capture";

/// One ordered log every fake writes to, so a test can read the sequence of
/// effects across seams.
#[derive(Clone, Default)]
pub(crate) struct Events(Arc<Mutex<Vec<String>>>);

impl Events {
    pub(crate) fn push(&self, event: impl Into<String>) {
        self.0.lock().unwrap().push(event.into());
    }

    pub(crate) fn snapshot(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }

    pub(crate) fn contains_prefix(&self, prefix: &str) -> bool {
        self.snapshot()
            .iter()
            .any(|event| event.starts_with(prefix))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FakeEntry {
    Dir,
    File(Vec<u8>),
}

pub(crate) struct FakeFs {
    pub(crate) entries: Mutex<BTreeMap<PathBuf, FakeEntry>>,
    pub(crate) events: Events,
    /// Paths whose removal fails with PermissionDenied.
    pub(crate) undeletable: Mutex<BTreeSet<PathBuf>>,
    /// Every directory removal fails.
    pub(crate) directories_undeletable: AtomicBool,
    pub(crate) profile_delete_attempts: AtomicUsize,
    /// Held inside each directory removal, so a test can see whether anything
    /// raced past it.
    pub(crate) removal_delay: Mutex<Duration>,
    /// How preparing the capture root fails.
    pub(crate) prepare_error: Mutex<Option<io::Error>>,
    /// How creating a profile directory fails.
    pub(crate) create_error: Mutex<Option<io::Error>>,
    /// Exists on the disk, too, for the tests that use the real launcher.
    pub(crate) real_root: std::sync::OnceLock<cortexkit_test_support::ScratchDir>,
}

impl FakeFs {
    pub(crate) fn new(events: Events) -> Self {
        Self {
            entries: Mutex::new(BTreeMap::new()),
            events,
            undeletable: Mutex::new(BTreeSet::new()),
            directories_undeletable: AtomicBool::new(false),
            profile_delete_attempts: AtomicUsize::new(0),
            removal_delay: Mutex::new(Duration::ZERO),
            prepare_error: Mutex::new(None),
            create_error: Mutex::new(None),
            real_root: std::sync::OnceLock::new(),
        }
    }

    /// Give each profile a real directory as well, and return the capture root
    /// for it. The real launcher writes into a profile before it starts a browser.
    #[cfg(unix)]
    pub(crate) fn on_disk(&self) -> PathBuf {
        let root = self
            .real_root
            .get_or_init(|| cortexkit_test_support::ScratchDir::new("capture-root"));
        root.path().to_path_buf()
    }

    pub(crate) fn plant(&self, path: &Path, entry: FakeEntry) {
        self.entries
            .lock()
            .unwrap()
            .insert(path.to_path_buf(), entry);
    }

    pub(crate) fn exists(&self, path: &Path) -> bool {
        self.entries.lock().unwrap().contains_key(path)
    }

    /// Every entry other than the capture root itself.
    pub(crate) fn contents(&self) -> Vec<(PathBuf, FakeEntry)> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path.as_path() != Path::new(ROOT))
            .map(|(path, entry)| (path.clone(), entry.clone()))
            .collect()
    }

    pub(crate) fn files(&self) -> Vec<(PathBuf, Vec<u8>)> {
        self.contents()
            .into_iter()
            .filter_map(|(path, entry)| match entry {
                FakeEntry::File(bytes) => Some((path, bytes)),
                FakeEntry::Dir => None,
            })
            .collect()
    }

    fn refuse_removal(&self, path: &Path) -> bool {
        self.undeletable.lock().unwrap().contains(path)
    }
}

impl CaptureFs for FakeFs {
    fn prepare_root(&self, root: &Path) -> io::Result<()> {
        self.events.push("prepare_root");
        if let Some(error) = self.prepare_error.lock().unwrap().take() {
            return Err(error);
        }
        self.entries
            .lock()
            .unwrap()
            .entry(root.to_path_buf())
            .or_insert(FakeEntry::Dir);
        Ok(())
    }

    fn residue(&self, root: &Path) -> io::Result<Vec<ResidueEntry>> {
        Ok(self
            .entries
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path.parent() == Some(root))
            .map(|(path, entry)| ResidueEntry {
                path: path.clone(),
                is_dir: *entry == FakeEntry::Dir,
            })
            .collect())
    }

    fn create_profile_dir(&self, path: &Path) -> io::Result<()> {
        if let Some(error) = self.create_error.lock().unwrap().take() {
            return Err(error);
        }
        let mut entries = self.entries.lock().unwrap();
        if entries.contains_key(path) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        if self.real_root.get().is_some() {
            super::create_private_dir(path)?;
        }
        entries.insert(path.to_path_buf(), FakeEntry::Dir);
        self.events.push("profile_created");
        Ok(())
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        if self.refuse_removal(path) {
            self.events.push("file_delete_failed");
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        match self.entries.lock().unwrap().remove(path) {
            Some(_) => {
                self.events.push("file_deleted");
                Ok(())
            }
            None => Err(io::ErrorKind::NotFound.into()),
        }
    }

    fn remove_dir_all(&self, path: &Path) -> io::Result<()> {
        self.profile_delete_attempts.fetch_add(1, Ordering::SeqCst);
        let delay = *self.removal_delay.lock().unwrap();
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        if self.refuse_removal(path) || self.directories_undeletable.load(Ordering::SeqCst) {
            self.events.push("profile_delete_failed");
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut entries = self.entries.lock().unwrap();
        let before = entries.len();
        entries.retain(|entry, _| !entry.starts_with(path));
        if entries.len() == before {
            return Err(io::ErrorKind::NotFound.into());
        }
        self.events.push("profile_deleted");
        Ok(())
    }

    /// Every planted entry reads as this user's private entry; a test that
    /// needs another owner, a symbolic link or a swap uses real directories.
    fn scratch_identity(&self, path: &Path) -> io::Result<ScratchIdentity> {
        use std::hash::{Hash, Hasher};
        let kind = match self.entries.lock().unwrap().get(path) {
            Some(FakeEntry::Dir) => ScratchKind::Directory,
            Some(FakeEntry::File(_)) => ScratchKind::File,
            None => return Err(io::ErrorKind::NotFound.into()),
        };
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        path.hash(&mut hasher);
        Ok(ScratchIdentity {
            kind,
            owned_by_this_user: true,
            private: true,
            device: 1,
            inode: hasher.finish(),
        })
    }

    fn create_profile(&self, root: &Path, name: &OsStr) -> io::Result<ProfileIdentity> {
        let path = root.join(name);
        self.create_profile_dir(&path)?;
        self.profile_identity(root, name)
    }

    /// Fake identities: the root's and the entry's from their paths, and
    /// stable identities derived from those.
    fn profile_identity(&self, root: &Path, name: &OsStr) -> io::Result<ProfileIdentity> {
        let root_identity = self.scratch_identity(root)?;
        let directory = self.scratch_identity(&root.join(name))?;
        let stable = |identity: &ScratchIdentity| StableIdentity {
            volume_uuid: [1; 16],
            inode: identity.inode,
            birth_seconds: 1,
            birth_nanoseconds: 0,
        };
        Ok(ProfileIdentity {
            root: root_identity,
            directory,
            stable: Some((stable(&root_identity), stable(&directory))),
        })
    }

    fn remove_profile(
        &self,
        root: &Path,
        name: &OsStr,
        expected: &ProfileIdentity,
        gate: &mut RemovalGate<'_>,
    ) -> io::Result<()> {
        let now = self.profile_identity(root, name)?;
        if expected.stable.is_none() || now != *expected {
            return Err(super::identity_changed_error());
        }
        // The fake removes the whole tree in one step, so its gate comes
        // right before that step.
        gate.pass()?;
        self.remove_dir_all(&root.join(name))
    }
}

pub(crate) struct FakeExclusion {
    pub(crate) answer: Mutex<Result<bool, ToolError>>,
    /// What `is_excluded` answers once an exclusion has been added, when set;
    /// otherwise it keeps answering `answer`.
    pub(crate) answer_after_add: Mutex<Option<Result<bool, ToolError>>>,
    pub(crate) added: std::sync::atomic::AtomicBool,
    pub(crate) add_fails: Mutex<Option<ToolError>>,
    pub(crate) events: Events,
    /// When set, each `is_excluded` waits here before it answers.
    pub(crate) probe_gate: Mutex<Option<Arc<BlockingGate>>>,
}

impl BackupExclusion for FakeExclusion {
    fn tool_name(&self) -> &'static str {
        "tmutil"
    }

    fn add_exclusion(&self, _path: &Path) -> Result<(), ToolError> {
        self.events.push("tmutil_addexclusion");
        match *self.add_fails.lock().unwrap() {
            Some(error) => Err(error),
            None => {
                self.added.store(true, Ordering::SeqCst);
                Ok(())
            }
        }
    }

    fn is_excluded(&self, _path: &Path) -> Result<bool, ToolError> {
        self.events.push("tmutil_isexcluded");
        let gate = self.probe_gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.pass();
        }
        if self.added.load(Ordering::SeqCst) {
            if let Some(answer) = *self.answer_after_add.lock().unwrap() {
                return answer;
            }
        }
        *self.answer.lock().unwrap()
    }
}

/// What the fake vault answers to one deposit call.
#[derive(Clone, Debug)]
pub(crate) enum FakeReply {
    /// Stored, echoing the request's id.
    Stored { outcome: &'static str, version: u64 },
    /// The vault's refusal body.
    Refused {
        class: &'static str,
        code: &'static str,
    },
    /// Exactly this reply body.
    Raw(Value),
    /// Exactly these reply bytes, as a fixture holds them.
    Bytes(Vec<u8>),
    /// The route fails instead of answering.
    Fails(VaultReachError),
    /// No answer, ever.
    Hangs,
}

impl FakeReply {
    pub(crate) fn refused(class: &'static str, code: &'static str) -> Self {
        Self::Refused { class, code }
    }
}

/// A vault behind the deposit seam: answers from a script and keeps every
/// request body it received. Test-only, so it holds the planted cookie; the
/// leak tests read the reply, the journal and errors, never this.
pub(crate) struct FakeVault {
    /// When set, opening the route fails this way.
    pub(crate) open_fails: Mutex<Option<VaultReachError>>,
    /// Answers in order, one per call; once they run out, every further call
    /// is answered as stored with outcome `created`.
    pub(crate) replies: Mutex<VecDeque<FakeReply>>,
    pub(crate) requests: Mutex<Vec<Vec<u8>>>,
    pub(crate) deposit_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    pub(crate) opens: AtomicUsize,
    pub(crate) events: Events,
}

impl FakeVault {
    pub(crate) fn script(&self, replies: impl IntoIterator<Item = FakeReply>) {
        *self.replies.lock().unwrap() = replies.into_iter().collect();
    }

    pub(crate) fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    /// The `params` of every request received, decoded.
    pub(crate) fn request_params(&self) -> Vec<Value> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|body| serde_json::from_slice::<Value>(body).unwrap())
            .map(|request| request["params"].clone())
            .collect()
    }
}

/// The fixture's handle on its fake vault, which the module holds as a
/// `dyn CookieVault`.
pub(crate) struct SharedFakeVault(pub(crate) Arc<FakeVault>);

impl CookieVault for SharedFakeVault {
    fn open(&self) -> BoxFuture<'_, Result<Box<dyn VaultRoute>, VaultReachError>> {
        let vault = Arc::clone(&self.0);
        Box::pin(async move {
            vault.opens.fetch_add(1, Ordering::SeqCst);
            vault.events.push("vault_open");
            if let Some(error) = vault.open_fails.lock().unwrap().clone() {
                return Err(error);
            }
            Ok(Box::new(FakeRoute(vault)) as Box<dyn VaultRoute>)
        })
    }
}

struct FakeRoute(Arc<FakeVault>);

impl VaultRoute for FakeRoute {
    fn call<'a>(
        &'a mut self,
        request: &'a [u8],
    ) -> BoxFuture<'a, Result<Vec<u8>, VaultReachError>> {
        Box::pin(async move {
            let vault = &self.0;
            vault.events.push("vault_call");
            vault.requests.lock().unwrap().push(request.to_vec());
            let gate = vault.deposit_gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate.acquire().await.unwrap().forget();
            }
            let id = serde_json::from_slice::<Value>(request).unwrap()["params"]["id"].clone();
            let next = vault.replies.lock().unwrap().pop_front();
            let reply = match next.unwrap_or(FakeReply::Stored {
                outcome: "created",
                version: 1,
            }) {
                FakeReply::Stored { outcome, version } => {
                    json!({"result": {"id": id, "outcome": outcome, "record_version": version}})
                }
                FakeReply::Refused { class, code } => {
                    json!({"result": {"error": {"class": class, "code": code}}})
                }
                FakeReply::Raw(body) => body,
                FakeReply::Bytes(bytes) => return Ok(bytes),
                FakeReply::Fails(error) => return Err(error),
                FakeReply::Hangs => std::future::pending().await,
            };
            Ok(serde_json::to_vec(&reply).unwrap())
        })
    }
}
/// How the fake browser behaves once handed to the person.
#[derive(Clone)]
pub(crate) struct BrowserScript {
    /// Show a credential field before the scripted login poll.
    pub(crate) logs_in: bool,
    /// Login becomes observable at this poll (1-based); 1 leaves only the
    /// opening read to observe the credential field.
    pub(crate) login_poll: usize,
    /// Fail only the opening credential read, before any poll has run.
    pub(crate) opening_credential_unreadable: bool,
    /// Report the process gone at this poll (1-based).
    pub(crate) exits_at_poll: Option<usize>,
    /// The person closes the window at this poll (1-based). Chrome goes on.
    pub(crate) closes_window_at_poll: Option<usize>,
    /// Answer every other liveness check with a failed reading instead of
    /// "running".
    pub(crate) liveness_unreadable: bool,
    /// Cookies CDP returns for the fetch URL, in order.
    pub(crate) cookies: Vec<(String, String)>,
    /// The launch service's refusal, before the capture translates it.
    pub(crate) launch_refusal: Option<Value>,
    /// How opening the sign-in page fails, as the browser driver reports it.
    pub(crate) navigate_error: Option<NavigationDriveError>,
    /// The browser answers nothing once a step has failed.
    pub(crate) stops_answering: bool,
    /// The sign-in page is gone once a step has failed, so the browser
    /// refuses every question about it.
    pub(crate) window_gone: bool,
    /// How the first reads of the cookies fail, in order.
    pub(crate) cookie_read_errors: VecDeque<NavigationDriveError>,
    pub(crate) present_error: Option<CaptureDriveError>,
    /// The system keeps the window behind the others.
    pub(crate) window_behind: bool,
    pub(crate) close_fails: bool,
    /// The close panics, as browser work that fails part way.
    pub(crate) close_panics: bool,
    /// Verification results in order; the last repeats once the rest are
    /// used.
    pub(crate) verifications: Vec<ScriptedVerification>,
    /// After the login, add a new cookie name on every poll, as a site that
    /// sets a fresh tracking cookie per request does.
    pub(crate) cookie_names_churn: bool,
}

impl Default for BrowserScript {
    fn default() -> Self {
        Self {
            logs_in: true,
            login_poll: 2,
            opening_credential_unreadable: false,
            exits_at_poll: None,
            closes_window_at_poll: None,
            liveness_unreadable: false,
            cookies: vec![
                ("session".to_string(), PLANTED_VALUE.to_string()),
                ("csrf".to_string(), "t0k3n".to_string()),
            ],
            launch_refusal: None,
            navigate_error: None,
            stops_answering: false,
            window_gone: false,
            cookie_read_errors: VecDeque::new(),
            present_error: None,
            window_behind: false,
            close_fails: false,
            close_panics: false,
            verifications: vec![ScriptedVerification::works()],
            cookie_names_churn: false,
        }
    }
}

pub(crate) struct FakeLauncher {
    pub(crate) script: Mutex<BrowserScript>,
    pub(crate) events: Events,
    pub(crate) launches: AtomicUsize,
    pub(crate) placements: Mutex<Vec<CapturePlacement>>,
    pub(crate) verifications: Verifications,
    /// When set, each launch waits here before it returns.
    pub(crate) launch_gate: Mutex<Option<Arc<BlockingGate>>>,
    /// When set, each browser this launches waits here when it is closed.
    pub(crate) close_gate: Mutex<Option<Arc<BlockingGate>>>,
    /// When set, each browser this launches waits here when it is dropped.
    pub(crate) drop_gate: Mutex<Option<Arc<BlockingGate>>>,
}

/// Which candidates the fake journal says a retained capture intent names.
#[derive(Clone, Debug)]
pub(crate) enum Recorded {
    /// Every candidate, as if each had its intent in the journal.
    All,
    /// Only these launch attempt ids.
    #[cfg_attr(
        not(unix),
        expect(
            dead_code,
            reason = "the tests that name attempts use Unix directories"
        )
    )]
    Only(BTreeSet<String>),
    /// Exactly these intents, as a launch records them: the attempt, the
    /// profile directory and the stamp it carries as its profile uuid. A
    /// candidate is recorded only when all three match.
    #[cfg_attr(
        not(unix),
        expect(
            dead_code,
            reason = "the tests that record intents use Unix directories"
        )
    )]
    Intents(BTreeMap<String, CaptureCandidate>),
}

/// The checked cleanup's evidence, scripted.
pub(crate) struct FakeEvidence {
    pub(crate) recorded: Mutex<Recorded>,
    /// What every process and lock reading answers; `None` stands for
    /// readings that could not be taken.
    pub(crate) profile_use: Mutex<Option<ProfileEvidence>>,
    /// Every set of candidates the journal was asked about, in order.
    pub(crate) journal_queries: Mutex<Vec<BTreeMap<String, CaptureCandidate>>>,
    /// Every directory whose process and lock readings were taken, in order.
    pub(crate) use_reads: Mutex<Vec<PathBuf>>,
    /// Runs inside each process and lock reading, so a test can change the
    /// directory between the checks and the deletion, or hold the reading.
    pub(crate) during_use_read: Mutex<Option<EvidenceHook>>,
    /// Answers for the next process and lock readings, in order, before
    /// `profile_use` answers again.
    pub(crate) use_script: Mutex<VecDeque<Option<ProfileEvidence>>>,
}

/// See [`FakeEvidence::during_use_read`].
pub(crate) type EvidenceHook = Box<dyn Fn(&Path) + Send>;

impl Default for FakeEvidence {
    fn default() -> Self {
        Self {
            recorded: Mutex::new(Recorded::All),
            profile_use: Mutex::new(Some(unused_profile_evidence())),
            journal_queries: Mutex::new(Vec::new()),
            use_reads: Mutex::new(Vec::new()),
            during_use_read: Mutex::new(None),
            use_script: Mutex::new(VecDeque::new()),
        }
    }
}

impl ScratchEvidence for FakeEvidence {
    fn recorded_captures(
        &self,
        candidates: &BTreeMap<String, CaptureCandidate>,
    ) -> BTreeSet<String> {
        self.journal_queries
            .lock()
            .unwrap()
            .push(candidates.clone());
        match &*self.recorded.lock().unwrap() {
            Recorded::All => candidates.keys().cloned().collect(),
            Recorded::Only(ids) => candidates
                .keys()
                .filter(|id| ids.contains(*id))
                .cloned()
                .collect(),
            Recorded::Intents(intents) => candidates
                .iter()
                .filter(|(id, candidate)| intents.get(*id) == Some(*candidate))
                .map(|(id, _)| id.clone())
                .collect(),
        }
    }

    fn profile_use(&self, directory: &Path) -> Option<ProfileEvidence> {
        self.use_reads.lock().unwrap().push(directory.to_path_buf());
        if let Some(hook) = self.during_use_read.lock().unwrap().as_ref() {
            hook(directory);
        }
        if let Some(scripted) = self.use_script.lock().unwrap().pop_front() {
            return scripted;
        }
        self.profile_use.lock().unwrap().clone()
    }
}

/// Holds a fake's blocking call until the test opens it, so the test can act
/// while that call is in progress. A gate never opened lets the call go after
/// thirty seconds, so a failing test cannot hang the runtime's shutdown.
#[derive(Default)]
pub(crate) struct BlockingGate {
    /// Whether a call has reached the gate, and whether the gate is open.
    state: Mutex<(bool, bool)>,
    changed: std::sync::Condvar,
}

impl BlockingGate {
    pub(crate) fn pass(&self) {
        let mut state = self.state.lock().unwrap();
        state.0 = true;
        self.changed.notify_all();
        let give_up = Instant::now() + Duration::from_secs(30);
        while !state.1 {
            let left = give_up.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            state = self.changed.wait_timeout(state, left).unwrap().0;
        }
    }

    pub(crate) fn open(&self) {
        self.state.lock().unwrap().1 = true;
        self.changed.notify_all();
    }

    pub(crate) fn entered(&self) -> bool {
        self.state.lock().unwrap().0
    }

    /// Block until a call has reached the gate, giving up after thirty
    /// seconds; whether one did.
    #[cfg_attr(
        not(unix),
        expect(dead_code, reason = "the tests that wait on it are Unix-only")
    )]
    pub(crate) fn wait_entered(&self) -> bool {
        let give_up = Instant::now() + Duration::from_secs(30);
        let mut state = self.state.lock().unwrap();
        while !state.0 {
            let left = give_up.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            state = self.changed.wait_timeout(state, left).unwrap().0;
        }
        true
    }

    pub(crate) fn is_open(&self) -> bool {
        self.state.lock().unwrap().1
    }
}

impl CaptureLauncher for FakeLauncher {
    #[cfg(all(windows, windows_agent_browser_reviewed))]
    fn preflight_capture(&self) -> Result<(), Value> {
        Ok(())
    }

    fn launch_capture(
        &self,
        _accepted: &AcceptedBindFacts,
        _launch_attempt_id: &str,
        placement: &CapturePlacement,
    ) -> Result<Box<dyn CaptureBrowser>, CaptureLaunchRefusal> {
        let gate = self.launch_gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.pass();
        }
        self.launches.fetch_add(1, Ordering::SeqCst);
        self.placements.lock().unwrap().push(placement.clone());
        let script = self.script.lock().unwrap().clone();
        if let Some(refusal) = script.launch_refusal {
            return Err(CaptureLaunchRefusal::from_launch(&refusal));
        }
        self.events.push("browser_launched");
        Ok(Box::new(FakeBrowser {
            script,
            events: self.events.clone(),
            polls: 0,
            name_reads: 0,
            login_url: String::new(),
            failed: false,
            closed: false,
            verifications: self.verifications.clone(),
            verified: 0,
            close_gate: self.close_gate.lock().unwrap().clone(),
            drop_gate: self.drop_gate.lock().unwrap().clone(),
        }))
    }
}

struct FakeBrowser {
    script: BrowserScript,
    events: Events,
    polls: usize,
    name_reads: usize,
    login_url: String,
    /// A scripted failure has happened.
    failed: bool,
    closed: bool,
    verifications: Verifications,
    verified: usize,
    close_gate: Option<Arc<BlockingGate>>,
    drop_gate: Option<Arc<BlockingGate>>,
}

impl Drop for FakeBrowser {
    fn drop(&mut self) {
        if let Some(gate) = &self.drop_gate {
            gate.pass();
        }
    }
}

impl CaptureBrowser for FakeBrowser {
    fn navigate(&mut self, url: &str, _deadline_ms: u64) -> Result<(), CaptureNavigateError> {
        self.events.push(format!("navigate:{url}"));
        self.login_url = url.to_string();
        self.failed = self.script.navigate_error.is_some();
        self.script
            .navigate_error
            .clone()
            .map_or(Ok(()), |error| Err(error.into()))
    }

    fn present(&mut self, _deadline_ms: u64) -> Result<SignInWindow, CaptureDriveError> {
        self.events.push("present");
        if let Some(error) = self.script.present_error.clone() {
            self.failed = true;
            return Err(error);
        }
        Ok(if self.script.window_behind {
            SignInWindow::BehindOtherWindows
        } else {
            SignInWindow::InFront
        })
    }

    fn main_frame_url(&mut self, _deadline_ms: u64) -> Result<String, CaptureDriveError> {
        if self.failed && self.script.stops_answering {
            return Err(CaptureDriveError::NoAnswer);
        }
        if self.failed && self.script.window_gone {
            return Err(CaptureDriveError::StepFailed);
        }
        Ok(self.login_url.clone())
    }

    fn has_credential_field(&mut self, _deadline_ms: u64) -> Result<bool, CaptureDriveError> {
        if self.polls == 0 && self.script.opening_credential_unreadable {
            return Err(CaptureDriveError::StepFailed);
        }
        Ok(self.script.logs_in && self.polls + 1 == self.script.login_poll)
    }

    fn cookie_names_for_origin(
        &mut self,
        origin: &str,
        _deadline_ms: u64,
    ) -> Result<BTreeSet<String>, CaptureDriveError> {
        self.name_reads += 1;
        self.events.push(format!("cookie_names:{origin}"));
        // The opening read has no session cookie; the login poll adds it.
        if self.script.logs_in && self.name_reads > self.script.login_poll {
            let mut names = BTreeSet::from(["session".to_string()]);
            if self.script.cookie_names_churn {
                names.insert(format!("tracker-{}", self.name_reads));
            }
            Ok(names)
        } else {
            Ok(BTreeSet::new())
        }
    }

    fn cookie_request_header(
        &mut self,
        url: &str,
        _deadline_ms: u64,
    ) -> Result<Result<CookieHeader, CookieHeaderError>, CaptureDriveError> {
        self.events.push(format!("cookie_header:{url}"));
        if let Some(error) = self.script.cookie_read_errors.pop_front() {
            self.failed = true;
            return Err(error.into());
        }
        Ok(CookieHeader::from_pairs(
            self.script
                .cookies
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        ))
    }

    fn verify_session(
        &mut self,
        url: &str,
        _deadline_ms: u64,
    ) -> Result<SessionProbe, CaptureDriveError> {
        let started = Instant::now();
        let running = self.verifications.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.verifications
            .max_in_flight
            .fetch_max(running, Ordering::SeqCst);
        self.events.push(format!("verify:{url}"));
        let scripted = self
            .script
            .verifications
            .get(self.verified)
            .or(self.script.verifications.last())
            .cloned()
            .unwrap_or(ScriptedVerification::DriveFails);
        self.verified += 1;
        // Held open briefly so a second verification started alongside this
        // one would be counted as running at the same time.
        std::thread::sleep(Duration::from_millis(2));
        self.verifications.in_flight.fetch_sub(1, Ordering::SeqCst);
        self.verifications
            .spans
            .lock()
            .unwrap()
            .push((started, Instant::now()));
        match scripted {
            ScriptedVerification::Ends {
                final_url,
                status,
                credential_field,
            } => Ok(SessionProbe {
                final_url: final_url.unwrap_or_else(|| url.to_string()),
                status,
                credential_field,
            }),
            ScriptedVerification::DriveFails => Err(CaptureDriveError::StepFailed),
            ScriptedVerification::Fails(error) => Err(error.into()),
        }
    }

    fn has_open_tab(&mut self, _deadline_ms: u64) -> Result<bool, CaptureDriveError> {
        Ok(self
            .script
            .closes_window_at_poll
            .is_none_or(|poll| self.polls < poll))
    }

    fn liveness(&mut self) -> BrowserProcessLiveness {
        self.polls += 1;
        if self.script.exits_at_poll == Some(self.polls) {
            BrowserProcessLiveness::Gone
        } else if self.script.liveness_unreadable {
            BrowserProcessLiveness::Unreadable
        } else {
            BrowserProcessLiveness::Live
        }
    }

    fn close(&mut self) -> Result<(), CaptureDriveError> {
        if let Some(gate) = &self.close_gate {
            gate.pass();
        }
        assert!(
            !self.script.close_panics,
            "synthetic failure of the browser's close"
        );
        if !self.closed {
            self.closed = true;
            self.events.push("browser_closed");
        }
        if self.script.close_fails {
            Err(CaptureDriveError::StepFailed)
        } else {
            Ok(())
        }
    }
}

/// Every fake, wired into one module.
pub(crate) struct Fixture {
    pub(crate) module: Arc<CaptureModule>,
    pub(crate) fs: Arc<FakeFs>,
    pub(crate) exclusion: Arc<FakeExclusion>,
    pub(crate) launcher: Arc<FakeLauncher>,
    /// The cleanup's evidence. By default every candidate has its intent in
    /// the journal and no browser uses anything.
    pub(crate) evidence: Arc<FakeEvidence>,
    pub(crate) vault: Arc<FakeVault>,
    pub(crate) events: Events,
}

pub(crate) fn fixture() -> Fixture {
    fixture_with(|_| {})
}

pub(crate) fn fixture_with(adjust: impl FnOnce(&mut CaptureEnv)) -> Fixture {
    let fixture = fixture_without_vault_with(adjust);
    fixture
        .module
        .set_vault(Arc::new(SharedFakeVault(Arc::clone(&fixture.vault))));
    fixture
}

/// A module that was never given a vault; its fake vault is unreachable to it.
pub(crate) fn fixture_without_vault() -> Fixture {
    fixture_without_vault_with(|_| {})
}

/// A module with no configured browser executable. Keep the fake browser,
/// filesystem and vault handles so tests can assert zero launches, writes and
/// vault requests.
pub(crate) fn fixture_without_launcher() -> Fixture {
    fixture_configuring_launcher(|_| {}, false)
}

fn fixture_without_vault_with(adjust: impl FnOnce(&mut CaptureEnv)) -> Fixture {
    fixture_configuring_launcher(adjust, true)
}

fn fixture_configuring_launcher(
    adjust: impl FnOnce(&mut CaptureEnv),
    configure_launcher: bool,
) -> Fixture {
    let events = Events::default();
    let fs = Arc::new(FakeFs::new(events.clone()));
    let exclusion = Arc::new(FakeExclusion {
        answer: Mutex::new(Ok(true)),
        answer_after_add: Mutex::new(None),
        added: std::sync::atomic::AtomicBool::new(false),
        add_fails: Mutex::new(None),
        events: events.clone(),
        probe_gate: Mutex::new(None),
    });
    let launcher = Arc::new(FakeLauncher {
        script: Mutex::new(BrowserScript::default()),
        events: events.clone(),
        launches: AtomicUsize::new(0),
        placements: Mutex::new(Vec::new()),
        verifications: Verifications::default(),
        launch_gate: Mutex::new(None),
        close_gate: Mutex::new(None),
        drop_gate: Mutex::new(None),
    });
    let vault = Arc::new(FakeVault {
        open_fails: Mutex::new(None),
        replies: Mutex::new(VecDeque::new()),
        requests: Mutex::new(Vec::new()),
        deposit_gate: Mutex::new(None),
        opens: AtomicUsize::new(0),
        events: events.clone(),
    });
    let mut env = CaptureEnv {
        platform_supported: true,
        root: Some(PathBuf::from(ROOT)),
        exclusion: exclusion.clone(),
        fs: fs.clone(),
        handoff_duration: Duration::from_secs(5),
        poll_interval: Duration::from_millis(1),
        drive_deadline_ms: 100,
        // Short so the re-verification tests run in milliseconds; the tests
        // that measure spacing set their own.
        verification_min_spacing: Duration::from_millis(5),
        verification_retry_interval: Duration::from_millis(10),
        verification_deadline: Duration::from_millis(100),
        deposit_deadline: Duration::from_secs(5),
        // As many retries as production, with waits short enough for tests.
        deposit_backoff: vec![Duration::from_millis(1); super::vault::RETRY_BACKOFF.len()],
    };
    adjust(&mut env);
    let module = Arc::new(CaptureModule::new(env));
    let evidence = Arc::new(FakeEvidence::default());
    module.set_scratch_evidence(evidence.clone());
    if configure_launcher {
        module.set_launcher(launcher.clone());
    }
    Fixture {
        module,
        fs,
        exclusion,
        launcher,
        evidence,
        vault,
        events,
    }
}

/// Whether `haystack` holds `needle` anywhere. The leak tests first prove this
/// finds a planted value before trusting it to report an absence.
pub(crate) fn contains_bytes(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

/// A private directory under `/tmp` with a fresh random name, holding one
/// capture root. Created exclusively, so an existing path is never adopted;
/// on drop it removes its tree only if the directory at its path is still
/// the one it created.
#[cfg(unix)]
pub(crate) struct PrivateTree {
    pub(crate) base: PathBuf,
    pub(crate) root: PathBuf,
    identity: (u64, u64),
}

/// The marker file each synthetic directory holds.
#[cfg(unix)]
pub(crate) const MARKER: &str = "synthetic-marker";

#[cfg(unix)]
impl PrivateTree {
    pub(crate) fn new() -> Self {
        use std::os::unix::fs::MetadataExt;
        for _ in 0..16 {
            let mut random = [0_u8; 12];
            getrandom::getrandom(&mut random).unwrap();
            let name: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
            let base = PathBuf::from(format!("/tmp/ck-capture-cleanup-{name}"));
            match cerebellum_core::private_fs::create_dir(&base) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create {}: {error}", base.display()),
            }
            let metadata = std::fs::symlink_metadata(&base).unwrap();
            let identity = (metadata.dev(), metadata.ino());
            let base = base.canonicalize().unwrap();
            let root = base.join(super::CAPTURE_ROOT_NAME);
            cerebellum_core::private_fs::create_dir(&root).unwrap();
            return Self {
                base,
                root,
                identity,
            };
        }
        panic!("no fresh name for a private test directory");
    }

    /// A private directory at `path` holding one marker file.
    pub(crate) fn directory(path: &Path) -> PathBuf {
        cerebellum_core::private_fs::create_dir(path).unwrap();
        std::fs::write(path.join(MARKER), b"synthetic").unwrap();
        path.to_path_buf()
    }

    /// A private directory named `name` in the capture root.
    pub(crate) fn profile(&self, name: &str) -> PathBuf {
        Self::directory(&self.root.join(name))
    }

    /// The capture root's entries, sorted.
    pub(crate) fn entries(&self) -> Vec<PathBuf> {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&self.root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        entries
    }
}

#[cfg(unix)]
impl Drop for PrivateTree {
    fn drop(&mut self) {
        use std::os::unix::fs::MetadataExt;
        let ours = std::fs::symlink_metadata(&self.base).is_ok_and(|metadata| {
            metadata.file_type().is_dir() && (metadata.dev(), metadata.ino()) == self.identity
        });
        if ours {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }
}
