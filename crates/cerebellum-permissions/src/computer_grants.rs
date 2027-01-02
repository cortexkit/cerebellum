//! Permission for the computer plane: app grants, the takeover grant, and the
//! consent a call waits for.
//!
//! App and whole-computer grants belong to an admitted head or worker holder,
//! not to the conversation that carried the question. Temporary answers last
//! thirty minutes on the wall clock. Each action retains its authorizing row;
//! revoking or narrowing that row stops the action rather than borrowing a
//! different covering grant.
//!
//! A call that needs a grant it does not hold asks the question itself and
//! waits for the answer, up to [`CONSENT_PARK_LIMIT`]. The question outlives
//! that wait: the session's next call drains a late answer and writes the
//! grant, and the caller, told `consent_pending`, retries once woken.
//!
//! The same question registry holds the login consent cards of
//! `browser.capture_login` and `browser.import_login` (see
//! [`ComputerGrants::require_login`]): they park the call the same way, and
//! end with the conversation the same way. A late answer to one is
//! remembered for the agent's retry rather than written as a grant.
//!
//! Granting answers are stored through `AgentGrants`, bound to this machine's
//! hardware identity so that a copy restored elsewhere grants nothing there.
//! An unreadable store withholds authority and is never overwritten.
//!
//! An app grant is also bound to the code-signing identity of the process it
//! was made for. A bundle identity is only what an application says about
//! itself, and any application can say it is `com.hnc.Discord`; a signature
//! that validates can only come from whoever holds the signing key. So when
//! a grant is made, the process's designated requirement is recorded, and
//! every use checks the process in front of it against that requirement. A
//! process that does not satisfy it holds no grant, and the person is asked
//! again, told that the application's signature changed. A process whose
//! signature cannot be read is refused: nothing is admitted unchecked.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use cerebellum_core::consent::OnceDispatchToken;
use cerebellum_core::dispatch::InFlightGuard;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::cingulate_client::answer_time::{applying_recorded, THIRTY_MINUTES_MS};
use crate::cingulate_client::card::{CardKind, CardRequest, GrantCardRequest};
use crate::cingulate_client::desk::{
    Apply, ApplyFailed, ConsentDesk, DeskSession, Ending as CardEnding, InCall, LetGo, NoCard,
    RaisedCard,
};
use crate::cingulate_client::live_call::{LiveCall, NotLive};
use crate::cingulate_client::wire::{Execution, Record};
use crate::consent_card::Fonso;
use crate::consent_drain::{AppliedSettlement, ConsentEffects};
use crate::health_sentences::Sentence;
use crate::permission_scope::ScopeKey;
use crate::CancelHandle;

/// The file name of the "always" grant store, under the journal data home.
pub const GRANT_STORE_FILE: &str = "computer_grants.json";

/// The only store format this build reads or writes.
///
/// Version 2 added the code-signing identity to each record. A version 1
/// file is refused like any other version this build does not read: its
/// records name no signer, so none of them could grant anything.
pub const GRANT_STORE_VERSION: u64 = 2;

/// The grant store's format, as the format floor and staging name it.
pub const GRANT_STORE_FORMAT: cerebellum_core::format_floor::DurableFormat =
    cerebellum_core::format_floor::DurableFormat::new("computer-grants", GRANT_STORE_VERSION);

/// How long a call waits in place for the person's answer before replying
/// `consent_pending`.
///
/// Long enough for a person who is at the desk to read and answer the prompt,
/// so the common case returns the call's real result with no second call; short
/// enough that the agent is not left holding a call open while the person is
/// away. The question itself stays open longer (see the deadlines below).
pub const CONSENT_PARK_LIMIT: Duration = Duration::from_secs(120);

/// Legacy deadline sent only to consent servers without no-expiry support.
///
/// The original thirty-minute lifetime matches browser site cards on those
/// servers, allowing time to notice a phone prompt.
pub const APP_QUESTION_DEADLINE: Duration = Duration::from_secs(30 * 60);

/// Legacy takeover deadline, retained for older consent servers. New servers
/// keep the card open until answered; dispatch still rechecks the live target.
pub const TAKEOVER_QUESTION_DEADLINE: Duration = Duration::from_secs(5 * 60);

const ALLOW_30M: &str = "allow_30m";
const ALLOW_ALWAYS: &str = "allow_always";
const COMPUTER_30M: &str = "computer_30m";
const COMPUTER_ALWAYS: &str = "computer_always";
const ALLOW_ONCE: &str = "allow_once";
const DENY: &str = "deny";

// ---------------------------------------------------------------------------
// The durable store
// ---------------------------------------------------------------------------

/// One "always allow" answer, as written to the store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlwaysGrantRecord {
    /// The daemon-attested durable agent identity the person answered for.
    pub agent_project_id: String,
    pub bundle_identity: String,
    /// The Apple Developer Team ID of the application the person approved.
    /// Absent for Apple's own applications, which are signed by Apple rather
    /// than by a team.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_id: Option<String>,
    /// The designated requirement of the application the person approved, in
    /// its text form. Every use checks the running process against it. A
    /// record without one grants nothing, since there is nothing to check the
    /// process against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub designated_requirement: Option<String>,
    /// The hardware identity of the machine the answer was given on. A record
    /// naming any other machine grants nothing here, so restoring a backup onto
    /// a different machine cannot carry the person's trust across.
    pub machine_uuid: String,
    pub created_at_ms: u64,
}

/// The whole store, loaded and saved in one piece.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantStoreState {
    pub version: u64,
    pub records: Vec<AlwaysGrantRecord>,
}

impl Default for GrantStoreState {
    fn default() -> Self {
        Self {
            version: GRANT_STORE_VERSION,
            records: Vec::new(),
        }
    }
}

/// Why the store could not be read or written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantStoreError {
    /// The file exists and could not be read.
    Unreadable { detail: String },
    /// The file was read and is not a store this build understands.
    Corrupt { detail: String },
    /// The file names a format version this build does not read.
    UnknownVersion { found: u64 },
    /// Writing the file failed; the previous file is left as it was.
    WriteFailed { detail: String },
    /// This host offers no machine identity to bind a record to.
    NoMachineIdentity,
}

impl GrantStoreError {
    /// The one-word code a reply or the health report carries.
    pub fn reason_code(&self) -> &'static str {
        match self {
            Self::Unreadable { .. } => "grant_store_unreadable",
            Self::Corrupt { .. } => "grant_store_corrupt",
            Self::UnknownVersion { .. } => "grant_store_version_unknown",
            Self::WriteFailed { .. } => "grant_store_write_failed",
            Self::NoMachineIdentity => "machine_identity_unavailable",
        }
    }
}

impl std::fmt::Display for GrantStoreError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable { detail } => {
                write!(formatter, "the grant store is unreadable: {detail}")
            }
            Self::Corrupt { detail } => write!(formatter, "the grant store is corrupt: {detail}"),
            Self::UnknownVersion { found } => write!(
                formatter,
                "the grant store is version {found}; this build reads version {GRANT_STORE_VERSION}"
            ),
            Self::WriteFailed { detail } => {
                write!(formatter, "the grant store could not be written: {detail}")
            }
            Self::NoMachineIdentity => {
                write!(
                    formatter,
                    "this host has no machine identity to bind a grant to"
                )
            }
        }
    }
}

/// Where "always" grants are kept.
///
/// Whole-state load and save, the same shape as the audit journal's storage,
/// so the in-memory binding models a restart the same way: a second store
/// opened over the same binding reads what the first one saved.
pub trait GrantStorage: Send + Sync {
    /// Read the whole store. A store that was never written reads as empty.
    fn load(&self) -> Result<GrantStoreState, GrantStoreError>;
    /// Replace the whole store.
    fn save(&self, state: &GrantStoreState) -> Result<(), GrantStoreError>;
}

/// A store held in memory. Clones share state, so a clone models reopening the
/// store after a module restart.
#[derive(Debug, Clone, Default)]
pub struct InMemoryGrantStorage {
    state: Arc<Mutex<GrantStoreState>>,
}

impl InMemoryGrantStorage {
    pub fn new() -> Self {
        Self::default()
    }
}

impl GrantStorage for InMemoryGrantStorage {
    fn load(&self) -> Result<GrantStoreState, GrantStoreError> {
        Ok(self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone())
    }

    fn save(&self, state: &GrantStoreState) -> Result<(), GrantStoreError> {
        *self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = state.clone();
        Ok(())
    }
}

/// The store as a JSON file, replaced atomically on every save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilesystemGrantStorage {
    path: PathBuf,
    floor: cerebellum_core::format_floor::FormatFloor,
}

static TEMPORARY_SEQUENCE: AtomicU64 = AtomicU64::new(1);

impl FilesystemGrantStorage {
    /// A store at `path`, raising the format floor that governs where it is:
    /// the operator's floor under the module's data directory, none for a
    /// store anywhere else.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let floor = cerebellum_core::format_floor::FormatFloor::governing(&path);
        Self { path, floor }
    }

    /// Raise `floor` instead of the one chosen from the store's location.
    pub fn with_format_floor(mut self, floor: cerebellum_core::format_floor::FormatFloor) -> Self {
        self.floor = floor;
        self
    }

    /// The operator's store under the cerebellum data home, beside the audit
    /// journal so it is covered by the same backup enrolment.
    pub fn production() -> Result<Self, GrantStoreError> {
        cerebellum_core::journal::journal_data_path(GRANT_STORE_FILE)
            .map(Self::new)
            .map_err(|error| GrantStoreError::Unreadable {
                detail: format!("{error:?}"),
            })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Decode an existing store snapshot without opening or changing its file.
    pub fn decode_snapshot(bytes: &[u8]) -> Result<GrantStoreState, GrantStoreError> {
        let value: Value =
            serde_json::from_slice(bytes).map_err(|error| GrantStoreError::Corrupt {
                detail: error.to_string(),
            })?;
        // The version is read before the records, so a file from a newer build
        // is reported as a version this build does not read rather than as
        // corruption: the remedy differs (run the newer build, not repair).
        let Some(version) = value.get("version").and_then(Value::as_u64) else {
            return Err(GrantStoreError::Corrupt {
                detail: "version is missing or is not an unsigned integer".to_string(),
            });
        };
        if version != GRANT_STORE_FORMAT.version {
            return Err(GrantStoreError::UnknownVersion { found: version });
        }
        serde_json::from_value(value).map_err(|error| GrantStoreError::Corrupt {
            detail: error.to_string(),
        })
    }
}

impl GrantStorage for FilesystemGrantStorage {
    fn load(&self) -> Result<GrantStoreState, GrantStoreError> {
        let bytes = match crate::permission_files::read(&self.path) {
            Ok(bytes) => bytes,
            // Never written: no "always" answer has been given on this machine.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(GrantStoreState::default())
            }
            Err(error) => {
                return Err(GrantStoreError::Unreadable {
                    detail: error.to_string(),
                })
            }
        };
        Self::decode_snapshot(&bytes)
    }

    fn save(&self, state: &GrantStoreState) -> Result<(), GrantStoreError> {
        let failed = |error: std::io::Error| GrantStoreError::WriteFailed {
            detail: error.to_string(),
        };
        crate::permission_files::check(&self.path).map_err(failed)?;
        // Before anything is written: a store in this format on disk with no
        // floor naming it would let staging pass a build that cannot read it.
        self.floor
            .raise(GRANT_STORE_FORMAT)
            .map_err(|error| GrantStoreError::WriteFailed {
                detail: error.to_string(),
            })?;
        let bytes =
            serde_json::to_vec_pretty(state).map_err(|error| GrantStoreError::WriteFailed {
                detail: error.to_string(),
            })?;
        let directory = self
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        cerebellum_core::private_fs::create_dir_all(&directory).map_err(failed)?;
        let file_name = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| GRANT_STORE_FILE.to_string());
        let temporary = directory.join(format!(
            ".{file_name}.{}.{}.tmp",
            std::process::id(),
            TEMPORARY_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        // Written beside the target and renamed over it, so a crash mid-write
        // leaves either the old store or the new one, never half of one.
        let written = (|| {
            let mut file = cerebellum_core::private_fs::create_new_file(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, &self.path)?;
            if let Ok(directory) = File::open(&directory) {
                let _ = directory.sync_all();
            }
            Ok(())
        })();
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written.map_err(failed)
    }
}

/// This machine's identity, or `None` where none can be read.
///
/// Every saved permission names it, so without one no permission can be given
/// at all, and a permission doesn't travel to another machine with a backup or a
/// copied home folder.
///
/// On macOS this is the IOPlatformUUID, read from the kernel with a bounded
/// wait; it survives a reinstall of the operating system. Linux and Windows
/// give one to each installation, so permissions end with a reinstall there.
/// CortexKit's own `machine-id` file wouldn't do: it lies in the home folder.
pub fn this_machine_uuid() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        cerebellum_macos::hardware_uuid(Duration::from_secs(2))
    }
    #[cfg(target_os = "linux")]
    {
        cerebellum_linux::machine_id().map(|id| installation_identity(&id))
    }
    #[cfg(target_os = "windows")]
    {
        cerebellum_windows::machine_guid()
            .ok()
            .map(|guid| installation_identity(&guid))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

/// What a saved permission names instead of the system's own ID. systemd asks
/// programs not to store that one, and other programs may use it to recognise
/// the computer. Changing this ends every saved permission.
#[cfg(any(target_os = "linux", target_os = "windows", test))]
fn installation_identity(system_id: &str) -> String {
    cerebellum_core::artifact_bytes::sha256_hex(
        format!("cortexkit cerebellum permissions/v1\0{system_id}").as_bytes(),
    )
}

/// Whether the operator's durable store can currently serve grants.
///
/// Process-wide because the health lane reads only atomics; only the
/// filesystem store opened by a running module reports here.
const STORE_STATE_NOT_OPENED: u8 = 0;
const STORE_STATE_LOADED: u8 = 1;
const STORE_STATE_UNREADABLE: u8 = 2;
const STORE_STATE_RECOVERY_REQUIRED: u8 = 3;
const STORE_STATE_CLEANUP_PENDING: u8 = 4;
const STORE_STATE_NO_IDENTITY: u8 = 5;

static DURABLE_STORE_STATE: AtomicU8 = AtomicU8::new(STORE_STATE_NOT_OPENED);

/// The health reply's `computerGrantStore`: whether "always" grants are in
/// force (`loaded`), withheld because the store could not be read or recovered
/// (`unreadable`), or the store has not been opened in this process.
pub fn durable_grant_store_health() -> &'static str {
    durable_grant_store_health_report().0
}

/// The state, and what is wrong: for operators, and for the person if they can do something.
pub fn durable_grant_store_health_report(
) -> (&'static str, Option<(&'static str, Option<Sentence>)>) {
    match DURABLE_STORE_STATE.load(Ordering::Acquire) {
        STORE_STATE_LOADED => ("loaded", None),
        STORE_STATE_UNREADABLE => (
            "unreadable",
            Some((
                "Saved permissions could not be read. They won't be used until the file can be read.",
                Some(Sentence::PermissionsUnreadable),
            )),
        ),
        STORE_STATE_RECOVERY_REQUIRED => (
            "unreadable",
            Some((
                crate::agent_grants::PENDING_GRANT_RECOVERY_REMEDY,
                Some(Sentence::PermissionChangeInterrupted),
            )),
        ),
        // Every permission counts as the person said. Only a file of the last change is still
        // to be removed, which happens by itself.
        STORE_STATE_CLEANUP_PENDING => ("loaded", Some(("grant cleanup pending", None))),
        STORE_STATE_NO_IDENTITY => (
            "unreadable",
            Some((NO_IDENTITY_REMEDY, Some(Sentence::PermissionsCantBeSaved))),
        ),
        _ => ("not_opened", None),
    }
}

/// Without an identity no permission can be saved, although the store itself is
/// fine, so nothing else in the health reply would show it.
const NO_IDENTITY_REMEDY: &str = if cfg!(target_os = "linux") {
    "This computer has no valid ID in /etc/machine-id or /var/lib/dbus/machine-id, so permissions \
     can't be saved. Run systemd-machine-id-setup or dbus-uuidgen --ensure as root, then restart."
} else {
    "This computer's ID can't be read, so permissions can't be saved. Restart to try again."
};

pub(crate) fn note_durable_grant_store_without_identity() {
    DURABLE_STORE_STATE.store(STORE_STATE_NO_IDENTITY, Ordering::Release);
}

pub fn note_durable_grant_store_health(
    available: bool,
    pending: Option<crate::agent_grants::PendingGrantHealth>,
) {
    use crate::agent_grants::PendingGrantHealth;
    let status = match (available, pending) {
        (true, Some(PendingGrantHealth::ConfirmedWideningCleanup)) => STORE_STATE_CLEANUP_PENDING,
        (true, _) => STORE_STATE_LOADED,
        (false, Some(PendingGrantHealth::RecoveryRequired)) => STORE_STATE_RECOVERY_REQUIRED,
        (false, _) => STORE_STATE_UNREADABLE,
    };
    DURABLE_STORE_STATE.store(status, Ordering::Release);
}

#[cfg(all(any(test, permission_fixtures), unix))]
pub fn preserve_durable_grant_store_health_for_test() -> impl Drop {
    static TEST_LOCK: Mutex<()> = Mutex::new(());
    struct RestoreState {
        previous: u8,
        _guard: std::sync::MutexGuard<'static, ()>,
    }
    impl Drop for RestoreState {
        fn drop(&mut self) {
            DURABLE_STORE_STATE.store(self.previous, Ordering::Release);
        }
    }
    let guard = TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    RestoreState {
        previous: DURABLE_STORE_STATE.load(Ordering::Acquire),
        _guard: guard,
    }
}

// ---------------------------------------------------------------------------
// Who is asking, and what they need
// ---------------------------------------------------------------------------

/// The identity a grant is checked against, taken from the route's accepted
/// bind and never from a request body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantCaller {
    pub holder: Option<crate::agent_grants::GrantHolder>,
    pub conversation_key: String,
    /// The caller's accepted session scope, including its epoch.
    pub scope: Option<ScopeKey>,
    pub agent_project_id: String,
    /// Whether the daemon attested both the agent project id and the session
    /// kind, and this is not a worker session. Only then may an "always"
    /// answer be offered or stored:
    /// an unattested project id came from a caller-controlled fallback, and
    /// a durable grant keyed by it would be a permission anyone could claim.
    pub durable_identity_attested: bool,
}

impl GrantCaller {
    /// For trusted embedders that already resolved a head. Routed requests set
    /// `holder` from accepted admission facts instead of using this constructor.
    pub fn new(
        conversation_key: String,
        agent_project_id: String,
        durable_identity_attested: bool,
    ) -> Self {
        Self {
            holder: Some(crate::agent_grants::GrantHolder::Head {
                agent_id: agent_project_id.clone(),
            }),
            conversation_key,
            scope: None,
            agent_project_id,
            durable_identity_attested,
        }
    }
}

/// The code-signing identity of an application's running process, as it is
/// recorded when a grant is made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppIdentity {
    /// The Apple Developer Team ID of the signing certificate. Absent for
    /// ad-hoc code and for Apple's own applications.
    pub team_id: Option<String>,
    /// The rule any process must satisfy to count as this application. For
    /// ad-hoc code it names the exact build by its code hash.
    pub designated_requirement: String,
    /// Signed without a certificate: the signature names one build and no
    /// signer, so the next build of the same application will not satisfy it.
    pub ad_hoc: bool,
    /// The code satisfies the requirement `anchor apple`: Apple signed it.
    pub apple_anchored: bool,
}

impl AppIdentity {
    /// Whether a grant bound to this identity can be offered "always".
    ///
    /// Only for an identity that survives the next installed version: a
    /// verified Linux package, a team's certificate, or Apple's own anchor.
    /// A single-build digest or ad-hoc signature cannot carry a standing answer.
    pub fn names_a_lasting_signer(&self) -> bool {
        #[cfg(target_os = "linux")]
        if !self.ad_hoc
            && cerebellum_linux::identity::is_package_subject(&self.designated_requirement)
        {
            return true;
        }
        // A Windows package that passed the package check (Store or System
        // signed, running a program from its own install folder): the
        // requirement binds its family,
        // application and publisher, which survive the package's updates.
        // Only that check builds a requirement of this shape; classic Windows
        // programs carry no lasting signer.
        #[cfg(any(windows, test, permission_fixtures))]
        if !self.ad_hoc
            && cerebellum_computer::platform::windows_principal::is_package_requirement(
                &self.designated_requirement,
            )
        {
            return true;
        }
        !self.ad_hoc && (self.team_id.is_some() || self.apple_anchored)
    }
}

/// Why an application's code-signing identity could not be read or checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppIdentityUnreadable {
    /// This platform has no reader for code-signing identities.
    NoReader,
    /// The application carries no signature, so there is nothing to bind a
    /// grant to.
    Unsigned,
    /// The reading failed, or took longer than it is allowed to.
    Failed { detail: String },
}

impl AppIdentityUnreadable {
    fn remedy(&self) -> &'static str {
        match self {
            Self::NoReader => {
                "this platform reads no code-signing identity yet, so no application grant can \
                 be bound to the application and nothing was done"
            }
            Self::Unsigned => {
                "the application is not code-signed, so no grant can be bound to it and \
                 nothing was done"
            }
            Self::Failed { .. } => {
                "the application's code-signing identity could not be read, so whether it is \
                 the application that was approved is unknown and nothing was done; retry"
            }
        }
    }

    fn refusal(&self) -> ConsentRefusal {
        ConsentRefusal::Unavailable {
            reason: "app_identity_unreadable",
            remedy: self.remedy(),
        }
    }
}

/// The code-signing identity of one resolved process, read on demand.
///
/// Behind a trait so the grant logic can be exercised with injected
/// identities on every host, while the real reading lives only where the
/// operating system provides one.
pub trait AppCode: Send + Sync {
    /// Read the process's identity, to record with a grant made for it.
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable>;
    /// Whether the process satisfies a designated requirement recorded
    /// earlier: `Ok(false)` when it was read and does not.
    fn satisfies(&self, designated_requirement: &str) -> Result<bool, AppIdentityUnreadable>;

    /// Who published the application and where it comes from, for its card. An
    /// unknown publisher when that can't be read.
    fn provenance(&self) -> AppProvenance {
        AppProvenance::default()
    }

    /// A name of the verified program, for an identity that doesn't say by
    /// itself which app it is: on Linux the name of its file, on Windows the
    /// original file name that it states. `None` if it has none.
    fn program_name(&self) -> Result<Option<String>, AppIdentityUnreadable> {
        Ok(None)
    }

    /// Whether the running program has a console window. What is typed there goes
    /// to whatever runs in it, which can be a shell. Only Windows counts such a
    /// window as one of the program's own.
    fn has_console_window(&self) -> bool {
        false
    }

    /// The exact running process an approval can cover when it cannot outlive
    /// the app. No binding means ordinary signer-based grant policy applies.
    #[cfg(any(windows, test, permission_fixtures))]
    fn process_approval(
        &self,
    ) -> Result<Option<cerebellum_computer::platform::ProcessGrant>, AppIdentityUnreadable> {
        Ok(None)
    }

    /// Why [`Self::process_approval`] limits the approval, for the card.
    #[cfg(any(windows, test, permission_fixtures))]
    fn process_approval_reason(&self) -> ProcessApprovalReason {
        ProcessApprovalReason::default()
    }

    #[cfg(any(windows, test, permission_fixtures))]
    fn approved_process_alive(
        &self,
        expected: &cerebellum_computer::platform::ProcessGrant,
    ) -> bool {
        self.process_approval()
            .is_ok_and(|process| process.as_ref() == Some(expected))
    }
}

/// The identity source for a platform that has no reader: every reading is
/// refused, so no app grant is ever admitted there unchecked.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoIdentityReader;

impl AppCode for NoIdentityReader {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        Err(AppIdentityUnreadable::NoReader)
    }
    fn satisfies(&self, _designated_requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        Err(AppIdentityUnreadable::NoReader)
    }
}

/// A process signed by one fixed team, for this crate's own tests of paths
/// that hold an app grant but are not about signatures.
#[cfg(any(test, permission_fixtures))]
pub struct SignedByFixtureTeam;

#[cfg(any(test, permission_fixtures))]
impl AppCode for SignedByFixtureTeam {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        Ok(AppIdentity {
            team_id: Some("FIXTURE001".to_string()),
            designated_requirement: "certificate leaf[subject.OU] = \"FIXTURE001\"".to_string(),
            ad_hoc: false,
            apple_anchored: false,
        })
    }
    fn satisfies(&self, designated_requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        Ok(designated_requirement == self.identity()?.designated_requirement)
    }
    fn provenance(&self) -> AppProvenance {
        AppProvenance {
            publisher: Some("Fixture Publisher".into()),
            identifier: None,
        }
    }
}

/// Which grant a call needs.
#[derive(Clone)]
pub enum GrantNeed {
    /// The app grant for one application.
    App {
        bundle_identity: String,
        /// What the person sees the application called: its running name, or
        /// the bundle identity when no name could be read. The application
        /// chooses its name, so this is always the cleaned one, without
        /// anything added to it.
        display_name: String,
        /// The code of the process the call resolved, which a grant is
        /// recorded against and checked against.
        code: Arc<dyn AppCode>,
    },
    /// The conversation's takeover grant.
    Takeover,
}

impl std::fmt::Debug for GrantNeed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::App {
                bundle_identity,
                display_name,
                ..
            } => formatter
                .debug_struct("App")
                .field("bundle_identity", bundle_identity)
                .field("display_name", display_name)
                .finish_non_exhaustive(),
            Self::Takeover => formatter.write_str("Takeover"),
        }
    }
}

impl GrantNeed {
    /// Whether this is about a terminal, which no lasting yes covers.
    fn is_terminal(&self) -> bool {
        match self {
            Self::App {
                bundle_identity,
                code,
                ..
            } => terminal_apps::is_terminal(bundle_identity, code.as_ref()),
            Self::Takeover => false,
        }
    }

    fn is_chat_app(&self) -> bool {
        matches!(self, Self::App { bundle_identity, code, .. }
            if crate::chat_services::of_app(bundle_identity, code.as_ref()))
    }

    /// Whether this is about a program that different apps run in.
    fn is_shared_runtime(&self) -> bool {
        match self {
            Self::App {
                bundle_identity, ..
            } => shared_runtimes::names_shared_runtime(bundle_identity),
            Self::Takeover => false,
        }
    }

    fn grant_kind(&self) -> &'static str {
        match self {
            Self::App { .. } => "app",
            Self::Takeover => "takeover",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Subject {
    App {
        conversation_key: String,
        bundle_identity: String,
    },
    #[cfg(any(windows, test, permission_fixtures))]
    AppProcess {
        conversation_key: String,
        process: process_approval::ProcessScope,
        scope: ScopeKey,
        holder: Option<crate::agent_grants::GrantHolder>,
    },
    Takeover {
        conversation_key: String,
    },
    #[cfg(takeover_timed_approval_reviewed)]
    TimedTakeover {
        id: String,
        scope: crate::cingulate_client::live_call::SessionKey,
        conversation_key: String,
    },
    /// One login consent card: a login capability called with exactly these
    /// parameters in this conversation.
    Login {
        conversation_key: String,
        capability: LoginCapability,
        parameters: String,
    },
}

impl Subject {
    #[cfg(any(windows, test, permission_fixtures))]
    fn process_scope(&self) -> Option<&ScopeKey> {
        self.process_asker().map(|(scope, _)| scope)
    }

    /// The scope and the holder that ask about one running process.
    #[cfg(any(windows, test, permission_fixtures))]
    fn process_asker(&self) -> Option<(&ScopeKey, Option<&crate::agent_grants::GrantHolder>)> {
        match self {
            Self::AppProcess { scope, holder, .. } => Some((scope, holder.as_ref())),
            _ => None,
        }
    }

    fn ends_with_conversation(&self, conversation_key: &str) -> bool {
        #[cfg(any(windows, test, permission_fixtures))]
        if self.process_scope().is_some() {
            return false;
        }
        self.conversation_key() == conversation_key
    }

    fn desk_subject(&self) -> String {
        use crate::cingulate_client::subject;
        match self {
            Self::App {
                conversation_key,
                bundle_identity,
            } => subject::app_control(conversation_key, bundle_identity),
            #[cfg(any(windows, test, permission_fixtures))]
            Self::AppProcess {
                conversation_key,
                process,
                ..
            } => subject::app_control(conversation_key, &process.card_target()),
            Self::Takeover { conversation_key } => subject::takeover(conversation_key),
            #[cfg(takeover_timed_approval_reviewed)]
            Self::TimedTakeover { id, .. } => subject::timed_takeover(id),
            Self::Login {
                conversation_key,
                capability,
                parameters,
            } => match capability {
                LoginCapability::ImportLogin => subject::login_import(conversation_key, parameters),
                LoginCapability::CaptureLogin => {
                    subject::login_capture(conversation_key, parameters)
                }
            },
        }
    }
    fn of(caller: &GrantCaller, need: &GrantNeed) -> Self {
        match need {
            GrantNeed::App {
                bundle_identity, ..
            } => Self::App {
                conversation_key: caller.conversation_key.clone(),
                bundle_identity: bundle_identity.clone(),
            },
            GrantNeed::Takeover => Self::Takeover {
                conversation_key: caller.conversation_key.clone(),
            },
        }
    }

    fn conversation_key(&self) -> &str {
        match self {
            #[cfg(any(windows, test, permission_fixtures))]
            Self::AppProcess {
                conversation_key, ..
            } => conversation_key,
            #[cfg(takeover_timed_approval_reviewed)]
            Self::TimedTakeover {
                conversation_key, ..
            } => conversation_key,
            Self::App {
                conversation_key, ..
            }
            | Self::Takeover { conversation_key }
            | Self::Login {
                conversation_key, ..
            } => conversation_key,
        }
    }
}

// ---------------------------------------------------------------------------
// The carrier and the route a call arrived on
// ---------------------------------------------------------------------------

/// The desk and live inbound call under which a permission card may be raised.
pub trait QuestionCarrier: Send + Sync {
    fn desk(&self) -> Arc<ConsentDesk>;
    fn live(&self) -> Result<LiveCall, NotLive>;
    fn requester_ref(&self) -> Option<String> {
        None
    }
}

/// What a waiting call needs to know about the route it arrived on.
pub trait RouteLiveness: Send + Sync {
    /// Whether the route the call arrived on is still bound.
    fn route_open(&self) -> bool;
    /// Whether any bound route still carries the call's conversation.
    fn conversation_open(&self) -> bool;
}

/// A route that never closes, for callers with no route of their own.
#[derive(Debug, Clone, Copy, Default)]
pub struct AlwaysOpenRoute;

impl RouteLiveness for AlwaysOpenRoute {
    fn route_open(&self) -> bool {
        true
    }
    fn conversation_open(&self) -> bool {
        true
    }
}

/// Identity resolved before an ability block enters the computer plane.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExpectedApp {
    Process(cerebellum_computer::platform::ProcessGrant),
    Installed {
        path: std::path::PathBuf,
        bundle_identity: String,
        signer: InstalledSigner,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstalledSigner {
    pub signed: bool,
    pub ad_hoc: bool,
    pub team_id: Option<String>,
    pub designated_requirement: Option<String>,
    pub apple_anchored: bool,
}

/// Everything a call needs to ask for a grant and wait for the answer.
#[derive(Clone)]
pub struct ConsentContext {
    pub caller: GrantCaller,
    pub expected_app: Option<crate::ability_grants::invocation::AppCall<ExpectedApp>>,
    pub ability_apps: Option<Vec<crate::ability_grants::AppReach>>,
    #[cfg(takeover_timed_approval_reviewed)]
    pub timed_worker_scopes: Option<Arc<dyn TimedScopeLiveness>>,
    /// The chat of the Fonso that runs the calling program, if the program runs
    /// in the Fonso's own chat. `None` for every other call, so also for an
    /// automation, an ability, a worker and their programs.
    #[cfg(takeover_timed_approval_reviewed)]
    pub program_chat: Option<ScopeKey>,
    pub approvals: ApprovalSettings,
    /// Reads the asking Fonso's name for a card that says what it could do.
    pub agent_names: Option<Arc<crate::ability_grants::card_text::FleetIdentity>>,
    /// A flow (see `AcceptedBindFacts::flow_id`) has no person to ask: it may use
    /// its owner's persistent app grants, but never raises a consent question.
    pub unattended: bool,
    /// True for older runs without a provider-resolved head route: they may
    /// use existing permissions, but cannot ask a person. False for codemode
    /// runs admitted through a head route, which can ask that head's person
    /// without waiting for the answer inside the call.
    pub agent_run: bool,
    /// The admitted live session, or `None` when no agent session can ask.
    pub carrier: Option<Arc<dyn QuestionCarrier>>,
    pub route: Arc<dyn RouteLiveness>,
    /// Becomes `true` when the module starts draining for a restart.
    pub drain: watch::Receiver<bool>,
    /// The request's in-flight guard, parked while the call waits on a person
    /// so the wait is not counted as busy or aged as a stuck action.
    pub park_guard: Option<Arc<InFlightGuard>>,
    /// How long the call waits in place. [`CONSENT_PARK_LIMIT`] in production.
    pub park_limit: Duration,
}

impl ConsentContext {
    #[cfg(target_os = "linux")]
    pub fn can_ask_for_grants(&self) -> bool {
        !self.unattended && !self.agent_run && self.carrier.is_some()
    }

    pub fn check_expected_app(&self, observed: Option<&ExpectedApp>) -> Result<(), ConsentRefusal> {
        let Some(expected) = &self.expected_app else {
            return Ok(());
        };
        expected.check(observed).map_err(|refusal| {
            crate::ability_grants::invocation::commit::current()
                .record_before_input(refusal);
            ConsentRefusal::Unavailable {
                reason: "app_identity_unreadable",
                remedy: "The app restarted or changed just before the action, so nothing was sent. Call read_state, then try again with its new ids.",
            }
        })
    }

    pub fn check_process(
        &self,
        observed: Option<&cerebellum_computer::platform::ProcessGrant>,
    ) -> Result<(), ConsentRefusal> {
        if self.expected_app.is_none() {
            return Ok(());
        }
        self.check_expected_app(observed.cloned().map(ExpectedApp::Process).as_ref())
    }

    pub fn expects_process(&self) -> bool {
        self.expected_app
            .as_ref()
            .is_some_and(|app| matches!(app.expected(), ExpectedApp::Process(_)))
    }

    pub fn new(
        caller: GrantCaller,
        carrier: Option<Arc<dyn QuestionCarrier>>,
        route: Arc<dyn RouteLiveness>,
        drain: watch::Receiver<bool>,
        park_guard: Option<Arc<InFlightGuard>>,
    ) -> Self {
        Self {
            caller,
            expected_app: None,
            ability_apps: None,
            #[cfg(takeover_timed_approval_reviewed)]
            timed_worker_scopes: None,
            #[cfg(takeover_timed_approval_reviewed)]
            program_chat: None,
            approvals: Default::default(),
            agent_names: None,
            carrier,
            route,
            drain,
            park_guard,
            park_limit: CONSENT_PARK_LIMIT,
            unattended: false,
            agent_run: false,
        }
    }

    /// A context whose route cannot relay a question and never drains, for a
    /// caller that holds grants already or expects none to be asked.
    pub fn without_carrier(caller: GrantCaller) -> Self {
        let (_never, drain) = watch::channel(false);
        Self::new(caller, None, Arc::new(AlwaysOpenRoute), drain, None)
    }

    /// The fixture-free integration test builds this library as a normal
    /// dependency and uses this setter only to shorten the wait.
    pub fn with_park_limit(mut self, park_limit: Duration) -> Self {
        self.park_limit = park_limit;
        self
    }
}

// ---------------------------------------------------------------------------
// What a call gets back
// ---------------------------------------------------------------------------

/// A grant that admitted the call.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GrantAdmission {
    row: Option<crate::agent_grants::GrantUse>,
    #[cfg(any(windows, test, permission_fixtures))]
    process: Option<process_approval::ProcessApprovalUse>,
    /// Set when the answer allows this call only.
    once: Option<once::OnceUse>,
    #[cfg(takeover_timed_approval_reviewed)]
    timed_takeover: bool,
    /// Whether the call had to wait for an answer. A call that waited must
    /// re-resolve its target: the process may have changed while it waited.
    pub waited: bool,
    /// Set when the answer this call waited on was `allow_always`: whether it
    /// was written to the store, or why not.
    pub persisted: Option<Result<(), String>>,
    #[cfg(target_os = "linux")]
    pub accessibility: Option<linux_accessibility::Attempt>,
}

impl GrantAdmission {
    pub fn commit(&self) -> bool {
        #[cfg(any(windows, test, permission_fixtures))]
        if let Some(process) = &self.process {
            return process.is_live();
        }
        if let Some(once) = &self.once {
            return once.is_live();
        }
        self.row
            .as_ref()
            .is_none_or(crate::agent_grants::GrantUse::is_live)
    }

    #[cfg(windows)]
    pub fn is_process_bound(&self) -> bool {
        self.process.is_some()
    }
    /// Add the durable-write disclosure to a call's real reply.
    ///
    /// The reason goes into `reason` only when the reply does not already
    /// carry one of its own, which would otherwise be overwritten.
    pub fn decorate(&self, reply: &mut Value) {
        let (Some(persisted), Some(object)) = (self.persisted.as_ref(), reply.as_object_mut())
        else {
            return;
        };
        object.insert("grant_persisted".into(), Value::Bool(persisted.is_ok()));
        if let Err(reason) = persisted {
            object
                .entry("reason")
                .or_insert_with(|| Value::String(reason.clone()));
        }
    }
}

/// One real-pointer dispatch the takeover grant admitted.
///
/// Its fields are private so nothing outside this module can build one: the
/// token inside is the dispatch path's proof that the person agreed, and it
/// is reachable only through ComputerGrants' takeover admission methods.
#[derive(Debug)]
pub struct TakeoverDispatch {
    admission: GrantAdmission,
    token: OnceDispatchToken,
    #[cfg(takeover_timed_approval_reviewed)]
    timed: Option<Box<timed_takeover::Approval>>,
}

impl TakeoverDispatch {
    /// Whether the call waited for the person, and what became of an
    /// "always" answer, as for any other grant.
    pub fn admission(&self) -> &GrantAdmission {
        &self.admission
    }

    /// Hand the token to the one dispatch it was minted for.
    pub fn into_token(self) -> OnceDispatchToken {
        self.token
    }

    #[cfg(takeover_timed_approval_reviewed)]
    pub fn timed(&self) -> bool {
        self.timed.is_some()
    }

    #[cfg(takeover_timed_approval_reviewed)]
    pub fn into_timed_parts(self) -> (OnceDispatchToken, Option<Box<timed_takeover::Approval>>) {
        (self.token, self.timed)
    }
}

/// Why a call is not admitted, each with the reply the caller acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsentRefusal {
    /// The person has been asked and has not answered yet.
    Pending {
        ask_id: String,
    },
    /// The person declined, now or earlier in this conversation.
    Denied {
        grant_kind: &'static str,
        remembered: bool,
    },
    /// The person allowed it while several calls waited; another of them
    /// acted, and this one did not run.
    GrantedNotExecuted,
    OnceNotExecuted,
    /// Nobody could be asked, or the question ended with no usable answer.
    Unavailable {
        reason: &'static str,
        remedy: &'static str,
    },
    /// A flow needs a durable application permission.
    MissingFlowGrant {
        detail: Value,
    },
    /// The module began draining while the call waited.
    Draining,
    /// The call's route unbound while it waited; nobody is left to answer.
    RouteClosed,
    /// The caller cancelled the request while it waited.
    Cancelled,
    /// An earlier call still owns the queue; this call never dispatched.
    QueueWaitExpired,
}

impl ConsentRefusal {
    /// The reply for this refusal, in the envelope every consent-capable row
    /// declares. For `Cancelled` this is only a bare fallback: the serving rows
    /// answer a cancel in their own existing cancel shape instead.
    pub fn reply(&self, bundle_identity: Option<&str>) -> Value {
        let mut reply = match self {
            Self::Pending { ask_id } => json!({
                "outcome": "consent_pending",
                "ask_id": ask_id,
                "remedy": "The person has been asked. You will be woken when they answer; \
                           then retry this call.",
            }),
            Self::Denied {
                grant_kind,
                remembered,
            } => {
                let remedy = if *grant_kind == "takeover" {
                    "The person declined the takeover for this conversation. Ask them in chat \
                     before trying to use the pointer again."
                } else {
                    "The person declined access to this application for this conversation. \
                     Ask them in chat before trying this application again."
                };
                let mut reply = json!({"outcome": "consent_denied", "remedy": remedy});
                if *remembered {
                    reply["reason"] = json!("denied_earlier_in_this_conversation");
                }
                reply
            }
            Self::GrantedNotExecuted => json!({
                "outcome": "consent_granted_not_executed",
                "remedy": "The person allowed it while several calls waited and another one \
                           ran. The grant is held: retry this call now.",
            }),
            Self::OnceNotExecuted => json!({
                "outcome": "consent_granted_not_executed",
                "remedy": "The person allowed one call, but this call did not run and no grant was saved. A new call needs its own approval.",
            }),
            Self::Unavailable { reason, remedy } => json!({
                "outcome": "consent_unavailable",
                "reason": reason,
                "remedy": remedy,
            }),
            Self::MissingFlowGrant { detail } => {
                json!({"outcome":"consent_unavailable", "reason":"unattended_flow", "detail":detail, "remedy":"This runs without a person, so nobody can be asked. Stop here and report that a lasting permission for this app is missing: the person can give it in the settings of Browser and Computer Use."})
            }
            Self::Draining => json!({
                "outcome": "module_draining",
                "remedy": "This tool is restarting, so nothing was done. Wait a few seconds, then call again.",
            }),
            Self::RouteClosed => json!({"outcome": "route_closed"}),
            Self::Cancelled => json!({"outcome": "cancelled"}),
            Self::QueueWaitExpired => json!({
                "outcome": "queue_wait_expired",
                "remedy": "An earlier action in this conversation is still running, so this call wasn't started. Wait a few seconds, then call again.",
            }),
        };
        if let (Some(bundle_identity), Self::Denied { grant_kind, .. }) = (bundle_identity, self) {
            if *grant_kind == "app" {
                reply["bundle_identity"] = json!(bundle_identity);
            }
        }
        reply
    }
}

// ---------------------------------------------------------------------------
// Login consent cards
// ---------------------------------------------------------------------------

/// The login capabilities that ask the person through a consent card held
/// here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LoginCapability {
    /// `browser.capture_login`.
    CaptureLogin,
    /// `browser.import_login`.
    ImportLogin,
}

/// One login call's need for the person's consent.
pub struct LoginConsentRequest {
    /// The conversation and exact parameters the card is about. Detached
    /// answers remain usable until the session scope ends.
    pub conversation_key: String,
    pub capability: LoginCapability,
    /// Everything the answer is about, in one string compared exactly: a
    /// remembered answer is used only by a retry with the same parameters.
    pub parameters: String,
    /// How to reach the person.
    pub carrier: Arc<dyn QuestionCarrier>,
    pub cancel: Option<CancelHandle>,
    pub drain: watch::Receiver<bool>,
    pub route: Arc<dyn RouteLiveness>,
    /// The request's in-flight guard, parked while the call waits on the
    /// person, as for a computer grant.
    pub park_guard: Option<Arc<InFlightGuard>>,
}

/// How a login call's wait for consent ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginConsent {
    /// The ending of the card this call waited on, or an answer the person
    /// gave to an earlier card for the same parameters after its call had
    /// returned. Each capability reads it exactly as it reads an answer that
    /// arrived in the call.
    Ended(LoginAnswer),
    /// The person has not answered within the call's wait. The card stays
    /// open, and an answer that arrives later is remembered for a retry.
    Pending { ask_id: String },
}

/// A login ending and its card. After using a late approval, the retry tells
/// Cingulate, the consent service, whether the approved action actually ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginAnswer {
    pub ending: CardEnding,
    pub elicitation_id: Option<String>,
    pub taken_approval: bool,
}

/// The remedy a login call gives with `consent_pending`. The calling session
/// is woken when the card settles, and the late answer is used only by a
/// call with the same arguments.
pub const LOGIN_CONSENT_PENDING_REMEDY: &str = "The person hasn't answered yet; you'll be woken \
     when they do. Then call this again with the same arguments.";

// ---------------------------------------------------------------------------
// The grants
// ---------------------------------------------------------------------------

/// How a question ended, as its waiters see it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Settlement {
    Once {
        /// The answer's time, for the approval of a takeover for 30 minutes. It
        /// is written by the waiting call, after the answer was applied.
        #[cfg(takeover_timed_approval_reviewed)]
        answered: Option<crate::cingulate_client::answer_time::Applying>,
    },
    #[cfg(any(windows, test, permission_fixtures))]
    ProcessApproved,
    Allowed {
        persisted: Option<Result<(), String>>,
    },
    Denied,
    Ended {
        reason: &'static str,
        remedy: &'static str,
    },
    /// Nothing was written, because the removals in the queue aren't known yet. The
    /// question stays open, and the next call applies its answer.
    NotYet,
    /// How a login card ended, handed to the calls waiting on it unread: each
    /// login capability turns the ending into its own reply. `allows` says
    /// the answer was one of the card's granting options, which only one
    /// waiting call may act on.
    Login {
        outcome: LoginAnswer,
        allows: bool,
    },
}

/// How a question ended and the elected holder's id, or `None` when another
/// session call applied a late answer. The watch remains empty until the
/// permission or remembered login refusal is stored.
type Settled = Option<(Settlement, Option<u64>)>;
type SettledSignal = watch::Sender<Settled>;
type SettledWatch = watch::Receiver<Settled>;

/// A question put to the person and not yet answered.
struct OpenQuestion {
    device_check: bool,
    #[cfg(any(windows, test, permission_fixtures))]
    process_code: Option<Arc<dyn AppCode>>,
    holder: Option<crate::agent_grants::GrantHolder>,
    subject: Subject,
    /// The decisions the question offered. An answer outside them grants
    /// nothing.
    offered: Vec<&'static str>,
    /// For an app question, the signing identity of the process the question
    /// was raised for. An allowing answer is bound to it.
    identity: Option<AppIdentity>,
    /// Calls parked on this question, by the order they joined.
    parked: BTreeSet<u64>,
    next_waiter: u64,
    settled: SettledSignal,
    completion: Arc<watch::Sender<bool>>,
    /// Set only for a login card: what its answers mean.
    login: Option<LoginCard>,
    /// An earlier run of the module raised the card.
    restored: bool,
}

/// What settling a login card needs to know about it.
struct LoginCard {
    /// The option id whose effect is to decline.
    decline: Option<String>,
}

/// The card's explicit login refusal, kept until the session ends so a
/// retry does not prompt again for a decision the person already declined.
struct RememberedLoginAnswer {
    answer: LoginAnswer,
}

#[derive(Default)]
struct GrantState {
    #[cfg(takeover_timed_approval_reviewed)]
    timed_takeover: timed_takeover::Approvals,
    conversation_app_denies: HashSet<(String, String)>,
    /// For each conversation and app that a call uses, or no app for the mouse and
    /// keyboard: what ends that call once the person refuses it there. See
    /// [`ComputerGrants::refusal`].
    in_use: HashMap<(String, Option<String>), Weak<AtomicBool>>,
    #[cfg(any(windows, test, permission_fixtures))]
    process_approvals: HashMap<(ScopeKey, String, String), Arc<process_approval::ProcessApproval>>,
    takeover_denies: HashSet<String>,
    creating: HashSet<String>,
    /// There is only one raise at a time under `creation`. Clearing this
    /// marker under the state mutex prevents a late receipt from opening a
    /// process question after its scope or its agent ended.
    #[cfg(any(windows, test, permission_fixtures))]
    raising_process: Option<Subject>,
    questions: HashMap<String, OpenQuestion>,
    /// Removed pending records stay available to joining callers while their
    /// elected caller stores the grant and marks the desk record applied.
    applying: HashMap<String, OpenQuestion>,
    open_by_subject: HashMap<(Subject, bool), String>,
    /// Late answers to login cards, by the card's subject.
    login_answers: HashMap<Subject, RememberedLoginAnswer>,
    /// How long a login call waits in place; [`CONSENT_PARK_LIMIT`] unless a
    /// test shortened it.
    login_park_limit: Option<Duration>,
}

enum Standing {
    Granted(crate::agent_grants::GrantUse),
    #[cfg(any(windows, test, permission_fixtures))]
    ProcessApproved(process_approval::ProcessApprovalUse),
    Denied,
    Asking,
    Unasked,
    /// A grant exists for the application's bundle identity, and the process
    /// answering to it now does not satisfy the signature it was made for.
    /// Carries this conversation's grant when it was one of those that
    /// failed, so it can be dropped; `None` when only "always" records failed.
    SignatureChanged,
    /// The process's signature could not be read, so no grant can be applied
    /// to it.
    IdentityUnreadable(AppIdentityUnreadable),
}

/// Every computer grant this module holds, and the questions it is waiting on.
#[cfg_attr(
    not(takeover_timed_approval_reviewed),
    doc = r#"
Without the takeover review key, the timed approval module does not
compile into the build. Its settings entry point is not available:

```compile_fail,E0599
use cerebellum::computer_grants::ComputerGrants;
ComputerGrants::in_memory().set_takeover_timed(true);
```
"#
)]
pub struct ComputerGrants {
    agent_grants: Arc<crate::agent_grants::AgentGrants>,
    machine_uuid: Option<String>,
    state: Mutex<GrantState>,
    /// Held across a read-modify-write of the store, so two concurrent writes
    /// cannot each save a copy missing the other's record.
    creation: tokio::sync::Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl ComputerGrants {
    /// Open the grants over a store, reading it once.
    ///
    /// A store that cannot be read leaves "always" grants withheld for the
    /// life of this module, and is never saved over: a corrupt file is
    /// evidence, and treating it as empty would erase the person's answers the
    /// next time anyone answered "always".
    pub fn open(storage: Arc<dyn GrantStorage>, machine_uuid: Option<String>) -> Self {
        let legacy = crate::agent_grants::LegacyGrantStores {
            apps: Arc::clone(&storage),
            browser: Arc::new(crate::browser_standing_grants::InMemoryStandingGrantStorage::new()),
            user_browser: Arc::new(
                crate::browser_standing_grants::InMemoryStandingGrantStorage::new(),
            ),
        };
        let agent_grants = crate::agent_grants::AgentGrants::open(
            Arc::new(crate::agent_grants::InMemoryAgentGrantStorage::default()),
            &legacy,
            Some(machine_uuid.clone().unwrap_or_else(|| "isolated".into())),
        );
        // Without a clock a yes for 30 minutes grants nothing. The running
        // module replaces this store by one on its own clock. In a unit test the
        // store already has a clock that stands still.
        #[cfg(not(any(test, permission_fixtures)))]
        let agent_grants = {
            let lease_clock = Arc::new(cerebellum_core::clock::SystemClock::new());
            agent_grants.with_lease_clock(lease_clock)
        };
        let agent_grants = Arc::new(agent_grants);
        Self {
            agent_grants,
            machine_uuid,
            state: Mutex::new(GrantState::default()),
            creation: tokio::sync::Mutex::new(()),
        }
    }

    /// Open the unified durable store without consulting migrated legacy files.
    pub fn open_durable(machine_uuid: Option<String>) -> Self {
        let grants = Arc::new(
            crate::agent_grants::AgentGrants::open_durable(machine_uuid)
                .unwrap_or_else(crate::agent_grants::AgentGrants::unavailable),
        );
        grants.note_durable_store_health();
        Self::in_memory().with_agent_grants(grants)
    }

    /// Grants held only in memory, with no machine identity, so "always" is
    /// never offered. For tests and isolated planes.
    pub fn in_memory() -> Self {
        Self::open(Arc::new(InMemoryGrantStorage::new()), None)
    }

    pub fn with_agent_grants(mut self, grants: Arc<crate::agent_grants::AgentGrants>) -> Self {
        self.machine_uuid = grants.machine_uuid().map(str::to_owned);
        self.agent_grants = grants;
        self
    }

    pub fn agent_grants(&self) -> &Arc<crate::agent_grants::AgentGrants> {
        &self.agent_grants
    }

    fn authorizing_row(
        &self,
        caller: &GrantCaller,
        need: &GrantNeed,
    ) -> Option<crate::agent_grants::GrantUse> {
        self.agent_grants.authorize_until_refused(
            caller.holder.as_ref()?,
            crate::agent_grants::GrantDemand::computer(need),
            |_| true,
            self.refusal(caller, need),
        )
    }

    /// What turns true when the person refuses this app, or the mouse and
    /// keyboard, in the caller's conversation. A call can use them under a wider
    /// yes, such as one for the whole computer, when the person answers an older
    /// card with "Don't allow". That refusal removes no row, so the call checks
    /// this before each step.
    ///
    /// It is a flag, not a question to the grants, because the check also runs
    /// where their lock is held and at a launch's last step, which can't wait.
    fn refusal(&self, caller: &GrantCaller, need: &GrantNeed) -> Option<Arc<AtomicBool>> {
        if caller.conversation_key.is_empty() {
            return None;
        }
        let mut state = lock(&self.state);
        if state.refuses(caller, need) {
            return Some(Arc::new(AtomicBool::new(true)));
        }
        let app = match need {
            GrantNeed::App {
                bundle_identity, ..
            } => Some(bundle_identity.clone()),
            GrantNeed::Takeover => None,
        };
        let key = (caller.conversation_key.clone(), app);
        state.in_use.retain(|_, used| used.strong_count() > 0);
        if let Some(used) = state.in_use.get(&key).and_then(Weak::upgrade) {
            return Some(used);
        }
        let used = Arc::new(AtomicBool::new(false));
        state.in_use.insert(key, Arc::downgrade(&used));
        Some(used)
    }

    pub fn store_error(&self) -> Option<GrantStoreError> {
        self.agent_grants
            .store_error()
            .map(|error| GrantStoreError::Unreadable {
                detail: error.to_string(),
            })
    }

    /// Whether a question to this caller about this process may offer
    /// `allow_always`.
    ///
    /// All five must hold: a daemon-attested identity to key the record by, a
    /// machine identity to bind it to, a store that was read, so that writing
    /// does not overwrite one that could not be, an app identity that
    /// lasts beyond this one build, and an app that is neither a terminal nor a
    /// program that different apps run in.
    fn offers_always(
        &self,
        caller: &GrantCaller,
        need: &GrantNeed,
        identity: Option<&AppIdentity>,
    ) -> bool {
        matches!(
            caller.holder,
            Some(crate::agent_grants::GrantHolder::Head { .. })
        ) && caller.durable_identity_attested
            && self.agent_grants.can_record()
            && self.machine_uuid.is_some()
            && identity.is_some_and(AppIdentity::names_a_lasting_signer)
            && !need.is_terminal()
            && !need.is_shared_runtime()
    }

    /// Used by flow installation to predict whether an app action would ask.
    /// Dispatch separately verifies the running application's code signature.
    pub fn has_standing_app_grant(&self, agent_project_id: &str, bundle: &str) -> bool {
        self.has_standing_app_grant_matching(agent_project_id, bundle, |signer| !signer.is_empty())
    }

    pub fn has_exact_standing_app_grant(&self, agent: &str, bundle: &str, signer: &str) -> bool {
        self.has_standing_app_grant_matching(agent, bundle, |requirement| requirement == signer)
    }

    fn has_standing_app_grant_matching(
        &self,
        agent: &str,
        bundle: &str,
        accepts_signer: impl Fn(&str) -> bool,
    ) -> bool {
        use crate::agent_grants::{GrantHolder, GrantSubject};
        // A flow never uses a terminal, whatever its Fonso may do: see `standing`.
        if terminal_apps::names_terminal(bundle) {
            return false;
        }
        let chat = crate::chat_services::named_app(bundle);
        self.agent_grants
            .live_rows(Some(agent), self.agent_grants.now_ms())
            .is_ok_and(|rows| {
                rows.iter().any(|row| {
                    !row.setting_issued()
                        && self.agent_grants.reusable(row)
                        && matches!(row.holder, GrantHolder::Head { .. })
                        && match &row.subject {
                            GrantSubject::WholeComputer => row.may_cover(|| chat),
                            GrantSubject::App(granted) => {
                                granted == bundle
                                    && row
                                        .designated_requirement
                                        .as_deref()
                                        .is_some_and(&accepts_signer)
                            }
                            _ => false,
                        }
                })
            })
    }

    fn standing(&self, caller: &GrantCaller, need: &GrantNeed, unattended: bool) -> Standing {
        // A deny given in this conversation holds even over an older standing
        // answer: the person said no to this conversation.
        if lock(&self.state).refuses(caller, need) {
            return Standing::Denied;
        }
        #[cfg(any(windows, test, permission_fixtures))]
        match process_approval::read(need) {
            Ok(Some(process)) => {
                return self
                    .process_approval(caller, &process)
                    .map_or(Standing::Unasked, Standing::ProcessApproved);
            }
            Err(error) => return Standing::IdentityUnreadable(error),
            Ok(None) => {}
        }
        // A flow has nobody to ask, so it can't use a terminal at all, not even
        // while a 30-minute yes for its Fonso still runs.
        let excluded = unattended && need.is_terminal();
        if let Some(used) = caller
            .holder
            .as_ref()
            .filter(|_| !excluded)
            .and_then(|holder| {
                self.agent_grants.authorize_until_refused(
                    holder,
                    crate::agent_grants::GrantDemand::computer(need),
                    |row| !unattended || !row.setting_issued(),
                    self.refusal(caller, need),
                )
            })
        {
            return Standing::Granted(used);
        }
        let subject = Subject::of(caller, need);
        let state = lock(&self.state);
        match need {
            GrantNeed::App {
                bundle_identity,
                code,
                ..
            } => {
                // Released before the signature checks, which read the
                // process and must not hold every other call up meanwhile.
                drop(state);
                let mut recorded = false;
                let rows = self
                    .agent_grants
                    .live_rows(Some(&caller.agent_project_id), self.agent_grants.now_ms())
                    .unwrap_or_default();
                // An old lasting yes for such an app counts for nothing. It
                // doesn't mean that the app's signature has changed.
                let never_lasting = need.is_terminal() || need.is_shared_runtime();
                for row in rows.iter().filter(|row| {
                    caller.holder.as_ref() == Some(&row.holder)
                        && (row.expires_at_ms.is_some() || !never_lasting)
                        && self.agent_grants.reusable(row)
                        && row.subject
                            == crate::agent_grants::GrantSubject::App(bundle_identity.clone())
                }) {
                    let requirement = row.designated_requirement.as_deref();
                    // A record that names no signature grants nothing, the
                    // same as a record from another machine: there is nothing
                    // to check the process against.
                    let Some(requirement) = requirement else {
                        continue;
                    };
                    recorded = true;
                    match code.satisfies(requirement) {
                        Ok(true) | Ok(false) => {}
                        Err(unreadable) => return Standing::IdentityUnreadable(unreadable),
                    }
                }
                if recorded {
                    return Standing::SignatureChanged;
                }
                let state = lock(&self.state);
                match state
                    .open_by_subject
                    .get(&(subject.clone(), false))
                    .or_else(|| state.open_by_subject.get(&(subject, true)))
                {
                    Some(_) => Standing::Asking,
                    None => Standing::Unasked,
                }
            }
            // Only a takeover answer admits a takeover. An app grant says the
            // person trusts the agent inside one application; it says nothing
            // about handing over the pointer they are using.
            GrantNeed::Takeover => {
                match state
                    .open_by_subject
                    .get(&(subject.clone(), false))
                    .or_else(|| state.open_by_subject.get(&(subject, true)))
                {
                    Some(_) => Standing::Asking,
                    None => Standing::Unasked,
                }
            }
        }
    }

    /// Whether the caller holds the grant now, without asking anyone.
    pub fn holds(&self, caller: &GrantCaller, need: &GrantNeed) -> bool {
        self.holds_for(caller, need, false)
    }

    /// Check a standing app grant without asking, and carry it into the routed
    /// call's dispatch gate, so that the call ends when the person removes it or
    /// refuses the app.
    pub fn holds_for_pointer_dispatch(&self, caller: &GrantCaller, need: &GrantNeed) -> bool {
        self.holds_for(caller, need, true)
    }

    fn holds_for(&self, caller: &GrantCaller, need: &GrantNeed, track: bool) -> bool {
        match self.standing(caller, need, false) {
            Standing::Granted(used) => {
                if track {
                    crate::grant_enforcement::track(&used);
                }
                true
            }
            #[cfg(any(windows, test, permission_fixtures))]
            Standing::ProcessApproved(process) if process.is_live() => {
                if track {
                    crate::grant_enforcement::track_process(&process);
                }
                true
            }
            _ => false,
        }
    }

    /// Admit one call under an existing grant or a card answered while held.
    pub async fn require_process(
        self: &Arc<Self>,
        process: &cerebellum_computer::platform::ProcessGrant,
        need: &GrantNeed,
        context: &ConsentContext,
        cancel: &CancelHandle,
    ) -> Result<GrantAdmission, ConsentRefusal> {
        context.check_process(Some(process))?;
        Box::pin(self.require(need, context, cancel)).await
    }

    pub async fn require(
        self: &Arc<Self>,
        need: &GrantNeed,
        context: &ConsentContext,
        cancel: &CancelHandle,
    ) -> Result<GrantAdmission, ConsentRefusal> {
        self.require_inner(
            need,
            context,
            cancel,
            #[cfg(takeover_timed_approval_reviewed)]
            None,
        )
        .await
    }

    async fn require_inner(
        self: &Arc<Self>,
        need: &GrantNeed,
        context: &ConsentContext,
        cancel: &CancelHandle,
        #[cfg(takeover_timed_approval_reviewed)] timed_takeover: Option<&timed_takeover::Question>,
    ) -> Result<GrantAdmission, ConsentRefusal> {
        if context.agent_run && matches!(need, GrantNeed::Takeover) {
            return Err(ConsentRefusal::Unavailable {
                reason: "agent_run",
                remedy: "takeover requires an attended session",
            });
        }
        if context.unattended && matches!(need, GrantNeed::Takeover) {
            return Err(ConsentRefusal::Unavailable {
                reason: "takeover_not_for_flows",
                remedy: "takeover requires an attended session",
            });
        }
        let caller = &context.caller;
        let mut signature_changed = false;
        let mut standing = self.standing(caller, need, context.unattended);
        if matches!(standing, Standing::Unasked | Standing::Asking)
            && caller.holder.as_ref().is_some_and(|holder| {
                self.agent_grants.covered_while_draining(
                    holder,
                    &crate::agent_grants::GrantDemand::computer(need),
                )
            })
        {
            self.agent_grants.revoke_drain.wait().await;
            standing = self.standing(caller, need, context.unattended);
        }
        match standing {
            #[cfg(any(windows, test, permission_fixtures))]
            Standing::ProcessApproved(process) if !context.unattended => {
                if let (Some(carrier), Some(terminal)) =
                    (&context.carrier, crate::grant_enforcement::current_call())
                {
                    terminal.track_consent(carrier.desk(), process.card_ref());
                }
                crate::grant_enforcement::track_process(&process);
                return Ok(GrantAdmission {
                    process: Some(process),
                    ..GrantAdmission::default()
                });
            }
            #[cfg(any(windows, test, permission_fixtures))]
            Standing::ProcessApproved(_) => {}
            Standing::Granted(used) => {
                if let (Some(carrier), Some(id), Some(terminal)) = (
                    &context.carrier,
                    used.row().elicitation_ref(),
                    crate::grant_enforcement::current_call(),
                ) {
                    terminal.track_consent(carrier.desk(), id);
                }
                crate::grant_enforcement::track(&used);
                return Ok(GrantAdmission {
                    row: Some(used),
                    ..GrantAdmission::default()
                });
            }
            Standing::Denied => {
                return Err(ConsentRefusal::Denied {
                    grant_kind: need.grant_kind(),
                    remembered: true,
                })
            }
            Standing::IdentityUnreadable(unreadable) => return Err(unreadable.refusal()),
            Standing::Unasked
                if context.approvals.signed_apps && !context.unattended && !context.agent_run =>
            {
                if let Some(admission) =
                    Box::pin(self.admit_signed_app(context, need, cancel)).await
                {
                    return Ok(admission);
                }
            }
            Standing::Asking | Standing::Unasked => {}
            Standing::SignatureChanged => {
                signature_changed = true;
            }
        }
        if context.agent_run {
            return Err(ConsentRefusal::Unavailable {
                reason: "agent_run",
                remedy: "This run can't ask the person. Stop here and report which permission is missing, so that the person can give it beforehand.",
            });
        }
        if context.unattended {
            if let GrantNeed::App {
                bundle_identity,
                display_name,
                code,
            } = need
            {
                let identity = code.identity().map_err(|unreadable| unreadable.refusal())?;
                return Err(ConsentRefusal::MissingFlowGrant {
                    detail: json!({"reason":"unattended_flow", "grant":crate::consent_card::offer::encode_grant(json!({"tool":"computer_use", "target":bundle_identity, "signer":identity.designated_requirement, "level":4})), "grant_label":format!("control of {display_name}")}),
                });
            }
        }
        let carrier = context
            .carrier
            .as_ref()
            .ok_or_else(|| no_card(NoCard::NoAgentSession))?;
        // Read before the session opens, so that a slow answer can't outlast it.
        let agent_name = match (&context.agent_names, &caller.holder) {
            (Some(names), Some(holder)) => Box::pin(names.name(holder.agent_id())).await,
            _ => None,
        };
        let live = carrier
            .live()
            .map_err(|why| no_card(NoCard::of_not_live(why)))?;
        let desk = carrier.desk();
        let mut session = desk
            .session(&live)
            .await
            .map_err(|error| card_refusal(&CardEnding::of_refusal(&error)))?;
        session
            .everyday_device_check(context.approvals.device_check)
            .map_err(|ending| card_refusal(&ending))?;
        #[cfg(takeover_timed_approval_reviewed)]
        let timed_takeover = timed_takeover.filter(|_| {
            session
                .features()
                .is_some_and(|features| features.answer_uptime)
        });
        let identity = match need {
            GrantNeed::App { code, .. } => {
                Some(code.identity().map_err(|unreadable| unreadable.refusal())?)
            }
            GrantNeed::Takeover => None,
        };
        let serialization = desk.settlement_lock(live.session());
        let settlement = if crate::cingulate_client::desk::program::accepts_held() {
            Some(serialization.lock().await)
        } else {
            None
        };
        let (waiter, settled, completion) = self
            .join_or_ask(
                caller,
                need,
                carrier,
                &live,
                &mut session,
                identity,
                signature_changed,
                agent_name.as_deref(),
                context.approvals.device_check,
                #[cfg(takeover_timed_approval_reviewed)]
                timed_takeover,
            )
            .await?;
        if crate::cingulate_client::desk::program::active() {
            let kind = match need {
                GrantNeed::App { .. } => CardKind::AppControl,
                GrantNeed::Takeover => CardKind::Takeover,
            };
            // Remember that a program asked with this card while the call still has
            // the session's settlement lock, so that no answer is applied earlier.
            #[cfg(takeover_timed_approval_reviewed)]
            if let Some(question) = timed_takeover {
                question.keep_late_answer(&mut lock(&self.state), &waiter.ask_id);
            }
            session
                .hold_for_program(&waiter.ask_id, kind)
                .await
                .map_err(|ending| card_refusal(&ending))?;
            crate::cingulate_client::desk::program::app(match need {
                GrantNeed::App {
                    bundle_identity, ..
                } => bundle_identity,
                GrantNeed::Takeover => "whole_computer",
            });
            return Err(ConsentRefusal::Pending {
                ask_id: waiter.ask_id.clone(),
            });
        }
        drop(settlement);
        let parked = context
            .park_guard
            .as_ref()
            .map(|guard| guard.park_on_consent());
        let _park_clock = cerebellum_core::runtime::clock::park_clock();
        let mut drain = context.drain.clone();
        let cancelled = async {
            tokio::select! {
                _ = drain.wait_for(|value| *value) => LetGo::Stopping,
                _ = cancel.cancelled() => if context.route.route_open() && context.route.conversation_open() { LetGo::Detach } else { LetGo::Withdraw },
            }
        };
        #[cfg(target_os = "linux")]
        let mut accessibility = None;
        let result = self
            .wait_on_card(
                &desk,
                &mut session,
                &waiter,
                settled,
                completion,
                context.park_limit,
                cancelled,
                #[cfg(target_os = "linux")]
                &mut accessibility,
            )
            .await;
        drop(parked);
        let result = if *context.drain.borrow() && matches!(result, Ending::Cancelled) {
            Ending::Draining
        } else {
            result
        };
        match result {
            Ending::Settled(
                Settlement::Once {
                    #[cfg(takeover_timed_approval_reviewed)]
                    answered,
                },
                executor,
            ) if executor == Some(waiter.id) => {
                if let Some(terminal) = crate::grant_enforcement::current_call() {
                    terminal.track_consent(Arc::clone(&desk), &waiter.ask_id);
                }
                let holder = caller.holder.clone();
                let once = holder.map(|holder| {
                    let refused = self.refusal(caller, need);
                    once::OnceUse::new(
                        holder,
                        &self.agent_grants,
                        refused,
                        #[cfg(takeover_timed_approval_reviewed)]
                        answered,
                    )
                });
                if let Some(once) = &once {
                    crate::grant_enforcement::track_once(once);
                }
                Ok(GrantAdmission {
                    once,
                    #[cfg(target_os = "linux")]
                    accessibility,
                    #[cfg(takeover_timed_approval_reviewed)]
                    timed_takeover: timed_takeover.is_some(),
                    waited: true,
                    ..GrantAdmission::default()
                })
            }
            Ending::Settled(Settlement::Once { .. }, _) => Err(ConsentRefusal::OnceNotExecuted),
            #[cfg(any(windows, test, permission_fixtures))]
            Ending::Settled(Settlement::ProcessApproved, executor) => {
                if executor != Some(waiter.id) {
                    return Err(ConsentRefusal::GrantedNotExecuted);
                }
                let approved = process_approval::read(need)
                    .ok()
                    .flatten()
                    .and_then(|process| self.process_approval(caller, &process))
                    .filter(|process| process.card_ref() == waiter.ask_id);
                let Some(process) = approved else {
                    let _ = desk.finish_execution(
                        &waiter.ask_id,
                        Execution::ApprovedNotExecuted,
                        Some(crate::cingulate_client::wire::ExecutionReason::TargetGone),
                    );
                    return Err(ConsentRefusal::GrantedNotExecuted);
                };
                crate::grant_enforcement::track_process(&process);
                if let Some(terminal) = crate::grant_enforcement::current_call() {
                    terminal.track_consent(Arc::clone(&desk), &waiter.ask_id);
                }
                Ok(GrantAdmission {
                    process: Some(process),
                    waited: true,
                    ..GrantAdmission::default()
                })
            }
            Ending::Settled(Settlement::Allowed { persisted }, executor) => {
                if executor != Some(waiter.id) {
                    return Err(ConsentRefusal::GrantedNotExecuted);
                }
                let used = crate::grant_revokes::IN_CALL_ANSWER
                    .sync_scope(waiter.ask_id.clone(), || self.authorizing_row(caller, need));
                let Some(used) = used else {
                    let _ = desk.finish_execution(
                        &waiter.ask_id,
                        Execution::ApprovedNotExecuted,
                        Some(crate::cingulate_client::wire::ExecutionReason::GrantStoreUnavailable),
                    );
                    return Err(ConsentRefusal::Unavailable {
                        reason: "grant_not_recorded",
                        remedy: ANSWER_NOT_SAVED,
                    });
                };
                crate::grant_enforcement::track(&used);
                if let Some(terminal) = crate::grant_enforcement::current_call() {
                    terminal.track_consent(Arc::clone(&desk), &waiter.ask_id);
                }
                Ok(GrantAdmission {
                    row: Some(used),
                    #[cfg(any(windows, test, permission_fixtures))]
                    process: None,
                    once: None,
                    #[cfg(takeover_timed_approval_reviewed)]
                    timed_takeover: false,
                    waited: true,
                    persisted,
                    #[cfg(target_os = "linux")]
                    accessibility,
                })
            }
            Ending::Settled(Settlement::Denied, _) => Err(ConsentRefusal::Denied {
                grant_kind: need.grant_kind(),
                remembered: false,
            }),
            Ending::Settled(Settlement::Ended { reason, remedy }, _) => {
                Err(ConsentRefusal::Unavailable { reason, remedy })
            }
            Ending::Settled(Settlement::NotYet, _) => Err(ConsentRefusal::Unavailable {
                reason: "grant_not_recorded",
                remedy: ANSWER_NOT_SAVED,
            }),
            Ending::Settled(Settlement::Login { .. }, _) | Ending::Withdrawn => {
                Err(ConsentRefusal::Unavailable {
                    reason: "question_withdrawn",
                    remedy: ASK_AGAIN,
                })
            }
            Ending::TimedOut => Err(ConsentRefusal::Pending {
                ask_id: waiter.ask_id.clone(),
            }),
            Ending::LeftToProgram(ending) => Err(card_refusal(&ending)),
            Ending::Draining => {
                self.leave(waiter, true);
                Err(ConsentRefusal::Draining)
            }
            Ending::Cancelled => {
                let route_open = context.route.route_open();
                self.leave(
                    waiter,
                    !context.route.route_open() || !context.route.conversation_open(),
                );
                if route_open {
                    Err(ConsentRefusal::Cancelled)
                } else {
                    Err(ConsentRefusal::RouteClosed)
                }
            }
        }
    }

    /// Admit a real-pointer dispatch under a whole-computer row, asking and
    /// waiting for its answer when the caller holds no covering row.
    ///
    /// The global dispatch path refuses to post without a [`OnceDispatchToken`].
    /// The ordinary takeover check can use a whole-computer permission or an
    /// answer to this call's card; an app grant alone never admits takeover.
    pub async fn require_takeover_dispatch(
        self: &Arc<Self>,
        action: cerebellum_core::consent::TakeoverAction,
        context: &ConsentContext,
        cancel: &CancelHandle,
    ) -> Result<TakeoverDispatch, ConsentRefusal> {
        self.require_takeover_dispatch_inner(
            action,
            context,
            cancel,
            #[cfg(takeover_timed_approval_reviewed)]
            None,
        )
        .await
    }

    async fn require_takeover_dispatch_inner(
        self: &Arc<Self>,
        action: cerebellum_core::consent::TakeoverAction,
        context: &ConsentContext,
        cancel: &CancelHandle,
        #[cfg(takeover_timed_approval_reviewed)] timed_takeover: Option<&timed_takeover::Question>,
    ) -> Result<TakeoverDispatch, ConsentRefusal> {
        let admission = self
            .require_inner(
                &GrantNeed::Takeover,
                context,
                cancel,
                #[cfg(takeover_timed_approval_reviewed)]
                timed_takeover,
            )
            .await?;
        Ok(TakeoverDispatch {
            #[cfg(takeover_timed_approval_reviewed)]
            timed: timed_takeover
                .filter(|_| admission.timed_takeover)
                .map(timed_takeover::Question::approval),
            admission,
            token: OnceDispatchToken::admitted_by_takeover_grant(action),
        })
    }

    /// Join the open login card or take a late approval, under one park deadline.
    pub async fn require_login(
        self: &Arc<Self>,
        request: LoginConsentRequest,
        mut new_card: impl FnMut() -> Value,
    ) -> LoginConsent {
        let failed = |ending| {
            LoginConsent::Ended(LoginAnswer {
                ending,
                elicitation_id: None,
                taken_approval: false,
            })
        };
        let live = match request.carrier.live() {
            Ok(live) => live,
            Err(why) => return failed(CardEnding::NoCard(NoCard::of_not_live(why))),
        };
        let desk = request.carrier.desk();
        let mut session = match desk.session(&live).await {
            Ok(session) => session,
            Err(error) => return failed(CardEnding::of_refusal(&error)),
        };
        let subject = Subject::Login {
            conversation_key: request.conversation_key.clone(),
            capability: request.capability,
            parameters: request.parameters.clone(),
        };
        let key = subject.desk_subject();
        if desk.take_lost_answer(live.session(), &key) {
            return failed(CardEnding::NoAnswer);
        }
        let park_end = tokio::time::Instant::now() + self.login_park_limit();
        loop {
            let serialization = desk.settlement_lock(live.session());
            let settlement = if crate::cingulate_client::desk::program::accepts_held() {
                Some(serialization.lock().await)
            } else {
                None
            };
            let _creation = self.creation.lock().await;
            if let Some((ask_id, choice_id)) = desk.take_single_use_approval(live.session(), &key) {
                // A session call already read the late answer, stored this
                // approval, and acknowledged the answer feed.
                return LoginConsent::Ended(LoginAnswer {
                    ending: CardEnding::Granted { choice_id },
                    elicitation_id: Some(ask_id),
                    taken_approval: true,
                });
            }
            let joined = {
                let mut state = lock(&self.state);
                if let Some(answer) = state.login_answers.get(&subject) {
                    return LoginConsent::Ended(answer.answer.clone());
                }
                let key = (subject.clone(), false);
                if state
                    .open_by_subject
                    .get(&key)
                    .is_some_and(|id| !desk.can_join(id, live.session()))
                {
                    state.open_by_subject.remove(&key);
                }
                join_open(&mut state, &key)
            };
            let (ask_id, id, settled, completion) = match joined {
                Some(joined) => joined,
                None => {
                    lock(&self.state).creating.insert(key.clone());
                    let _raising = Raising {
                        grants: self,
                        subject: key.clone(),
                    };
                    let body = new_card();
                    let build = match request.capability {
                        LoginCapability::ImportLogin => CardRequest::login_import,
                        LoginCapability::CaptureLogin => CardRequest::login_capture,
                    };
                    let card = match build(
                        &body,
                        crate::consent_card::LOGIN_CARD_LIFETIME,
                        request.carrier.requester_ref().as_deref(),
                        None,
                    ) {
                        Ok(card) => card,
                        Err(_) => return failed(CardEnding::DeliveryFailed),
                    };
                    let decline = Some(card.decline_id.clone());
                    let ask_id = match desk.open_card_for(live.session(), &key) {
                        Some(card) => card.elicitation_id,
                        None => match if crate::cingulate_client::desk::program::ends_on_card() {
                            session.raise_detached(card, &key).await
                        } else {
                            session.raise(card, &key).await
                        } {
                            Ok(id) => id,
                            Err(ending) => return failed(ending),
                        },
                    };
                    let (settled_tx, settled) = watch::channel(None);
                    let (completion_tx, completion) = watch::channel(false);
                    let mut state = lock(&self.state);
                    state.questions.insert(
                        ask_id.clone(),
                        OpenQuestion {
                            device_check: false,
                            #[cfg(any(windows, test, permission_fixtures))]
                            process_code: None,
                            subject: subject.clone(),
                            offered: Vec::new(),
                            holder: None,
                            identity: None,
                            parked: BTreeSet::from([0]),
                            next_waiter: 1,
                            settled: settled_tx,
                            completion: Arc::new(completion_tx),
                            login: Some(LoginCard { decline }),
                            restored: false,
                        },
                    );
                    state
                        .open_by_subject
                        .insert((subject.clone(), false), ask_id.clone());
                    (ask_id, 0, settled, completion)
                }
            };
            drop(_creation);
            let waiter = Waiter {
                grants: self,
                ask_id,
                id,
            };
            if crate::cingulate_client::desk::program::active() {
                let kind = match request.capability {
                    LoginCapability::ImportLogin => CardKind::LoginImport,
                    LoginCapability::CaptureLogin => CardKind::LoginCapture,
                };
                if let Err(ending) = session.hold_for_program(&waiter.ask_id, kind).await {
                    return failed(ending);
                }
                return LoginConsent::Pending {
                    ask_id: waiter.ask_id.clone(),
                };
            }
            drop(settlement);
            let parked = request
                .park_guard
                .as_ref()
                .map(|guard| guard.park_on_consent());
            let _park_clock = cerebellum_core::runtime::clock::park_clock();
            let mut drain = request.drain.clone();
            let cancelled = async {
                tokio::select! {
                    _ = drain.wait_for(|value| *value) => LetGo::Withdraw,
                    _ = async { match &request.cancel { Some(cancel) => cancel.cancelled().await, None => std::future::pending().await } } => {
                        if request.route.route_open() && request.route.conversation_open() { LetGo::Detach } else { LetGo::Withdraw }
                    }
                }
            };
            let result = self
                .wait_on_card(
                    &desk,
                    &mut session,
                    &waiter,
                    settled,
                    completion,
                    park_end.saturating_duration_since(tokio::time::Instant::now()),
                    cancelled,
                    #[cfg(target_os = "linux")]
                    &mut None,
                )
                .await;
            drop(parked);
            match result {
                Ending::Settled(Settlement::Login { allows: true, .. }, executor)
                    if executor != Some(id) =>
                {
                    continue
                }
                Ending::Settled(
                    Settlement::Login {
                        mut outcome,
                        allows,
                    },
                    _,
                ) => {
                    if allows {
                        if let Some(id) = outcome.elicitation_id.as_deref() {
                            if desk.claim_execution(id).is_err() {
                                let _ = desk.finish_execution(id, Execution::ApprovedNotExecuted, Some(crate::cingulate_client::wire::ExecutionReason::GrantStoreUnavailable));
                                return failed(CardEnding::DeliveryFailed);
                            }
                        }
                        outcome.taken_approval = true;
                    }
                    return LoginConsent::Ended(outcome);
                }
                Ending::LeftToProgram(ending) => return failed(ending),
                Ending::TimedOut => {
                    return LoginConsent::Pending {
                        ask_id: waiter.ask_id.clone(),
                    }
                }
                _ => {
                    if *request.drain.borrow()
                        || !request.route.route_open()
                        || !request.route.conversation_open()
                    {
                        self.leave(waiter, true);
                    }
                    return failed(CardEnding::Withdrawn);
                }
            }
        }
    }

    /// Shorten how long a login call waits in place, for tests that cannot
    /// wait the production two minutes. The card's own lifetime is unchanged.
    #[doc(hidden)]
    pub fn set_login_park_limit(&self, park_limit: Duration) {
        lock(&self.state).login_park_limit = Some(park_limit);
    }

    /// How long a login call waits in place before `consent_pending`.
    pub fn login_park_limit(&self) -> Duration {
        lock(&self.state)
            .login_park_limit
            .unwrap_or(CONSENT_PARK_LIMIT)
    }

    /// Whether an answer to a login card is remembered for a retry, for
    /// tests of when one is dropped.
    #[doc(hidden)]
    pub fn remembers_login_answer(&self) -> bool {
        !lock(&self.state).login_answers.is_empty()
    }

    /// Remember that the person refused `bundle` for `conversation_key`, as a
    /// "deny for this conversation" answer would. For test fixtures.
    #[doc(hidden)]
    #[cfg(any(test, permission_fixtures))]
    pub fn remember_conversation_app_deny_for_test(&self, conversation_key: &str, bundle: &str) {
        lock(&self.state)
            .conversation_app_denies
            .insert((conversation_key.to_owned(), bundle.to_owned()));
    }

    /// Whether a refusal of `bundle` is remembered for `conversation_key`.
    /// For tests.
    #[doc(hidden)]
    #[cfg(any(test, permission_fixtures))]
    pub fn remembers_conversation_app_deny_for_test(
        &self,
        conversation_key: &str,
        bundle: &str,
    ) -> bool {
        lock(&self.state)
            .conversation_app_denies
            .contains(&(conversation_key.to_owned(), bundle.to_owned()))
    }

    /// Wait for the desk's answer or the elected caller's stored effect.
    #[allow(clippy::too_many_arguments)]
    async fn wait_on_card(
        &self,
        desk: &ConsentDesk,
        session: &mut DeskSession<'_>,
        waiter: &Waiter<'_>,
        settled: SettledWatch,
        mut completion: watch::Receiver<bool>,
        park: Duration,
        cancelled: impl std::future::Future<Output = LetGo>,
        #[cfg(target_os = "linux")] accessibility: &mut Option<linux_accessibility::Attempt>,
    ) -> Ending {
        let park_end = tokio::time::Instant::now() + park;
        // Longer than the wait itself: the module's reader leaves the answer to this
        // call until it is settled below.
        let _waiting = desk.wait_in_place(&waiter.ask_id);
        let raised_at_ms = desk
            .raised(&waiter.ask_id)
            .and_then(|card| card.lifecycle.raised_at_ms);
        let result = tokio::select! {
            result = session.park_recording(&waiter.ask_id, park, cancelled) => Some(result),
            completed = async { completion.wait_for(|done| *done).await.is_ok() } => {
                if !completed {
                    if desk.raised(&waiter.ask_id).is_some() { let _ = session.withdraw(&waiter.ask_id).await; }
                    return Ending::Withdrawn;
                }
                None
            }
        };
        match result {
            Some((InCall::Settled(ending), record)) => {
                self.agent_grants.revoke_drain.wait().await;
                let settle = || self.settle(&waiter.ask_id, &ending, Some(waiter.id));
                // The computer can have slept since the person answered, so 30
                // minutes don't start now.
                let settled = match record {
                    Some(record) => applying_recorded(&record, raised_at_ms, settle),
                    None => settle(),
                };
                if let Ok(Some(signal)) = settled {
                    // No waiting call may use the grant before the desk knows it was applied.
                    #[cfg(target_os = "linux")]
                    let offer = desk
                        .raised(&waiter.ask_id)
                        .is_some_and(|card| linux_accessibility::approves_switch(&card, &ending));
                    let marked = desk.mark_applied(&waiter.ask_id);
                    #[cfg(not(target_os = "linux"))]
                    let _ = marked;
                    #[cfg(target_os = "linux")]
                    if offer && matches!(marked, Ok(true)) {
                        *accessibility = Some(linux_accessibility::apply().await);
                    }
                    signal.send_replace(true);
                } else if settled.is_err() && !self.agent_grants.revoke_drain.ready() {
                    return Ending::Settled(Settlement::NotYet, None);
                }
                if !*completion.borrow()
                    && tokio::time::timeout_at(park_end, completion.wait_for(|done| *done))
                        .await
                        .is_err()
                {
                    let _ = session.detach(&waiter.ask_id).await;
                    return Ending::TimedOut;
                }
            }
            Some((InCall::Pending { .. }, _)) => return Ending::TimedOut,
            Some((InCall::Cancelled, _)) => return Ending::Cancelled,
            Some((InCall::RouteClosed, _)) => return Ending::Cancelled,
            Some((InCall::LeftToProgram(ending), _)) => return Ending::LeftToProgram(ending),
            None => {}
        }
        let result = settled.borrow().clone();
        result.map_or(Ending::Withdrawn, |(settlement, executor)| {
            Ending::Settled(settlement, executor)
        })
    }

    /// Join a card or raise it once, recording its returned id before awaiting.
    #[allow(clippy::too_many_arguments)]
    async fn join_or_ask(
        self: &Arc<Self>,
        caller: &GrantCaller,
        need: &GrantNeed,
        carrier: &Arc<dyn QuestionCarrier>,
        live: &LiveCall,
        session: &mut DeskSession<'_>,
        identity: Option<AppIdentity>,
        signature_changed: bool,
        agent_name: Option<&str>,
        device_check_setting: bool,
        #[cfg(takeover_timed_approval_reviewed)] timed_takeover: Option<&timed_takeover::Question>,
    ) -> Result<(Waiter<'_>, SettledWatch, watch::Receiver<bool>), ConsentRefusal> {
        let _creation = self.creation.lock().await;
        let subject = Subject::of(caller, need);
        #[cfg(takeover_timed_approval_reviewed)]
        let subject = timed_takeover.map_or(subject, |question| question.subject());
        #[cfg(any(windows, test, permission_fixtures))]
        let (subject, process_code) =
            match process_approval::read(need).map_err(|why| why.refusal())? {
                Some(process) => {
                    let GrantNeed::App { code, .. } = need else {
                        unreachable!()
                    };
                    let scope = caller
                        .scope
                        .clone()
                        .ok_or_else(|| no_card(NoCard::NoAgentSession))?;
                    (
                        Subject::AppProcess {
                            conversation_key: caller.conversation_key.clone(),
                            process,
                            scope,
                            holder: caller.holder.clone(),
                        },
                        Some(Arc::clone(code)),
                    )
                }
                None => (subject, None),
            };
        let device_check = session
            .everyday_device_check(device_check_setting)
            .map_err(|ending| card_refusal(&ending))?;
        let subject_key = (subject.clone(), device_check);
        {
            // An earlier chat with the same conversation can have an open card. Only
            // that chat could wait on it.
            let mut state = lock(&self.state);
            let open = state.open_by_subject.get(&subject_key);
            if open.is_some_and(|id| !carrier.desk().can_join(id, live.session())) {
                state.open_by_subject.remove(&subject_key);
            }
        }
        if let Some((ask_id, id, settled, completion)) =
            join_open(&mut lock(&self.state), &subject_key)
        {
            return Ok((
                Waiter {
                    grants: self,
                    ask_id,
                    id,
                },
                settled,
                completion,
            ));
        }
        let mut offered = self.offered_choices(caller, need, identity.as_ref());
        if matches!(need, GrantNeed::Takeover)
            && !session
                .features()
                .is_some_and(|features| features.answer_uptime)
        {
            offered.retain(|choice| *choice != COMPUTER_30M);
        }
        #[cfg(any(windows, test, permission_fixtures))]
        let offered = if matches!(subject, Subject::AppProcess { .. }) {
            if caller.holder.is_some() && !caller.conversation_key.is_empty() {
                vec![process_approval::ALLOW_RUNNING_APP, DENY]
            } else {
                vec![DENY]
            }
        } else {
            offered
        };
        let fonso = caller
            .holder
            .as_ref()
            .zip(agent_name)
            .and_then(|(holder, name)| Fonso::named(holder.agent_id(), name));
        let body = question_body_for_scope(
            need,
            &offered,
            signature_changed,
            identity.as_ref(),
            fonso.as_ref(),
            #[cfg(takeover_timed_approval_reviewed)]
            timed_takeover,
        );
        crate::permission_cards::require_grant_choice(&body, caller.holder.as_ref()).map_err(
            |error| ConsentRefusal::Unavailable {
                reason: error.reason(),
                remedy: error.remedy(Some(&self.agent_grants)),
            },
        )?;
        let build = match need {
            GrantNeed::App { .. } => GrantCardRequest::app_control,
            GrantNeed::Takeover => GrantCardRequest::takeover,
        };
        let deadline = match need {
            GrantNeed::App { .. } => APP_QUESTION_DEADLINE,
            GrantNeed::Takeover => TAKEOVER_QUESTION_DEADLINE,
        };
        let desk = carrier.desk();
        let key = crate::cingulate_client::subject::with_device_check(
            subject.desk_subject(),
            device_check,
        );
        {
            let mut state = lock(&self.state);
            state.creating.insert(key.clone());
            #[cfg(any(windows, test, permission_fixtures))]
            {
                state.raising_process = process_code.is_some().then(|| subject.clone());
            }
        }
        let _raising = Raising {
            grants: self,
            subject: key.clone(),
        };
        // A process card requires the in-memory scope binding. A registry
        // entry left by a previous module instance cannot recreate it.
        #[cfg(any(windows, test, permission_fixtures))]
        let reusable = process_code.is_none();
        #[cfg(not(any(windows, test, permission_fixtures)))]
        let reusable = true;
        #[cfg(takeover_timed_approval_reviewed)]
        let reusable = reusable && timed_takeover.is_none();
        let ask_id = if let Some(card) = reusable
            .then(|| desk.open_card_for(live.session(), &key))
            .flatten()
        {
            card.elicitation_id
        } else {
            #[cfg(target_os = "linux")]
            let body = if offered.iter().any(|choice| *choice != DENY) {
                Box::pin(linux_accessibility::disclose(body)).await
            } else {
                body
            };
            let card = build(&body, deadline, carrier.requester_ref().as_deref(), None)
                .map_err(|_| card_refusal(&CardEnding::DeliveryFailed))?
                .everyday(device_check_setting);
            #[cfg(takeover_timed_approval_reviewed)]
            if let Some(question) = timed_takeover {
                if session.approvals_decides_device_check() {
                    question.leave_device_check_to_approvals(&mut lock(&self.state));
                }
            }
            session
                .raise_grant(
                    card,
                    &key,
                    &self.agent_grants,
                    crate::cingulate_client::desk::program::ends_on_card(),
                )
                .await
                .map_err(|ending| card_refusal(&ending))?
        };
        let (settled_tx, settled) = watch::channel(None);
        let (completion_tx, completion) = watch::channel(false);
        let mut state = lock(&self.state);
        #[cfg(any(windows, test, permission_fixtures))]
        if process_code.is_some() && state.raising_process.as_ref() != Some(&subject) {
            drop(state);
            desk.forget(std::slice::from_ref(&ask_id));
            return Err(no_card(NoCard::ScopeEnded));
        }
        state.questions.insert(
            ask_id.clone(),
            OpenQuestion {
                device_check,
                #[cfg(any(windows, test, permission_fixtures))]
                process_code,
                holder: caller.holder.clone(),
                subject: subject.clone(),
                offered,
                identity,
                parked: BTreeSet::from([0]),
                next_waiter: 1,
                settled: settled_tx,
                completion: Arc::new(completion_tx),
                login: None,
                restored: false,
            },
        );
        state.open_by_subject.insert(subject_key, ask_id.clone());
        drop(state);
        self.save_app_write(&desk, &ask_id);
        Ok((
            Waiter {
                grants: self,
                ask_id,
                id: 0,
            },
            settled,
            completion,
        ))
    }

    /// Elect the holder or drain by removing the pending record before writing.
    fn settle(
        &self,
        ask_id: &str,
        ending: &CardEnding,
        executor: Option<u64>,
    ) -> Result<Option<Arc<watch::Sender<bool>>>, ApplyFailed> {
        let open = {
            let mut state = lock(&self.state);
            if state
                .applying
                .get(ask_id)
                .is_some_and(|question| !*question.completion.borrow())
            {
                return Err(ApplyFailed(
                    "the elected caller is still storing the effect".into(),
                ));
            }
            let Some(question) = state.questions.remove(ask_id) else {
                return Ok(None);
            };
            let open = AnsweredQuestion {
                #[cfg(any(windows, test, permission_fixtures))]
                process_code: question.process_code.clone(),
                holder: question.holder.clone(),
                card_ref: ask_id.to_string(),
                subject: question.subject.clone(),
                offered: question.offered.clone(),
                identity: question.identity.clone(),
                restored: question.restored,
            };
            state.applying.insert(ask_id.to_string(), question);
            open
        };
        let settlement = if matches!(open.subject, Subject::Login { .. }) {
            Settlement::Login {
                outcome: LoginAnswer {
                    ending: ending.clone(),
                    elicitation_id: Some(ask_id.to_string()),
                    taken_approval: false,
                },
                allows: matches!(ending, CardEnding::Granted { .. }),
            }
        } else {
            let settlement = self.apply_answer(&open, ending);
            if settlement == Settlement::NotYet {
                let mut state = lock(&self.state);
                if let Some(question) = state.applying.remove(ask_id) {
                    state.questions.insert(ask_id.to_string(), question);
                }
                return Err(ApplyFailed(
                    "the removals in the queue aren't known yet".into(),
                ));
            }
            #[cfg(takeover_timed_approval_reviewed)]
            if executor.is_none() && matches!(settlement, Settlement::Once { .. }) {
                self.keep_program_takeover(&open);
            }
            settlement
        };
        let mut state = lock(&self.state);
        let Some(question) = state.applying.get(ask_id) else {
            return Ok(None);
        };
        let completion = Arc::clone(&question.completion);
        if let (Some(card), CardEnding::Declined { choice_id }) = (&question.login, ending) {
            if card.decline.as_deref() == Some(choice_id) {
                state.login_answers.insert(
                    open.subject.clone(),
                    RememberedLoginAnswer {
                        answer: LoginAnswer {
                            ending: ending.clone(),
                            elicitation_id: Some(ask_id.to_string()),
                            taken_approval: false,
                        },
                    },
                );
            }
        }
        state
            .applying
            .get(ask_id)
            .unwrap()
            .settled
            .send_replace(Some((settlement, executor)));
        Ok(Some(completion))
    }

    fn apply_answer(&self, open: &AnsweredQuestion, outcome: &CardEnding) -> Settlement {
        let choice_id = match outcome {
            CardEnding::Granted { choice_id } => choice_id,
            CardEnding::Declined { choice_id } if choice_id == DENY => choice_id,
            CardEnding::Declined { .. } => {
                return Settlement::Ended {
                    reason: "unrecognized_answer",
                    remedy: "The answer did not name an offered granting option; retry this call.",
                }
            }
            CardEnding::NoAnswer => {
                return Settlement::Ended {
                    reason: "no_answer",
                    remedy: "The person didn't answer in time, so nothing was done. Call again to ask once more when they are available.",
                }
            }
            CardEnding::NotPutToAnyone => {
                return Settlement::Ended {
                    reason: "not_put_to_anyone",
                    // Not "retry": the question reached no person, and the
                    // next one goes the same way until the consent route can
                    // reach someone, so a retry loops.
                    remedy: "Nobody could be asked: the question was shown to no one, and the next call's question reaches no one either until the caller's consent route can put it to a person.",
                };
            }
            CardEnding::DeliveryFailed => {
                return Settlement::Ended {
                    reason: "undeliverable",
                    remedy: "The question could not be sent; retry this call.",
                }
            }
            CardEnding::Withdrawn => {
                return Settlement::Ended {
                    reason: "question_withdrawn",
                    remedy: ASK_AGAIN,
                }
            }
            CardEnding::NoCard(why) => {
                return Settlement::Ended {
                    reason: why.reason().unwrap_or("cancelled"),
                    remedy: why.remedy().unwrap_or(NOT_ASKED),
                }
            }
        };
        // A choice not offered on the consent card is not consent,
        // including a forged permanent choice in a worker's answer.
        let decision = open
            .offered
            .iter()
            .copied()
            .find(|offered| *offered == choice_id);
        // A session can outlive its deleted agent, and so can its open card.
        let agent_ended = || {
            open.holder
                .as_ref()
                .is_some_and(|holder| self.agent_grants.has_ended(holder.agent_id()))
        };
        match decision {
            #[cfg(any(windows, test, permission_fixtures))]
            _ if matches!(open.subject, Subject::AppProcess { .. }) => match decision {
                Some(process_approval::ALLOW_RUNNING_APP) if self.remember_process_approval(open) => {
                    Settlement::ProcessApproved
                }
                // Like an answer that would be saved for such an agent. For a
                // terminal the answer's 30 minutes may also have passed.
                Some(process_approval::ALLOW_RUNNING_APP)
                    if agent_ended() || process_approval::ends_by_itself(open) =>
                {
                    self.grant_not_recorded()
                }
                Some(DENY) => {
                    self.remember_deny(&open.subject);
                    Settlement::Denied
                }
                _ => Settlement::Ended {
                    reason: "unrecognized_answer",
                    remedy: "The person's answer couldn't be read, so it doesn't count as a yes. Call again to ask once more. If it happens again, tell the person.",
                },
            },
            Some(ALLOW_ONCE) if agent_ended() => self.grant_not_recorded(),
            Some(ALLOW_ONCE) => Settlement::Once {
                #[cfg(takeover_timed_approval_reviewed)]
                answered: crate::cingulate_client::answer_time::current(),
            },
            Some(ALLOW_30M) | Some(ALLOW_ALWAYS) | Some(COMPUTER_30M) | Some(COMPUTER_ALWAYS) => match self
                .write_card_answer(open, choice_id)
            {
                Ok(()) => Settlement::Allowed {
                    persisted: matches!(choice_id.as_str(), ALLOW_ALWAYS | COMPUTER_ALWAYS).then_some(Ok(())),
                },
                Err(crate::agent_grants::AgentGrantStoreError::RemovalsUnread) => {
                    Settlement::NotYet
                }
                Err(_) => self.grant_not_recorded(),
            },
            Some(DENY) => {
                self.remember_deny(&open.subject);
                Settlement::Denied
            }
            _ => Settlement::Ended {
                reason: "unrecognized_answer",
                remedy: "The person's answer couldn't be read, so it doesn't count as a yes. Call again to ask once more. If it happens again, tell the person.",
            },
        }
    }

    fn grant_not_recorded(&self) -> Settlement {
        Settlement::Ended {
            reason: "grant_not_recorded",
            remedy: self.agent_grants.pending_recovery_remedy().unwrap_or(
                "the permission could not be stored; retry after repairing the grant store",
            ),
        }
    }

    /// A refusal suppresses repeated questions in this conversation, without
    /// changing the holder's independently revocable grants. A call that uses what
    /// was refused in this conversation ends as if its grant had been removed.
    fn remember_deny(&self, subject: &Subject) {
        let mut state = lock(&self.state);
        match subject {
            #[cfg(any(windows, test, permission_fixtures))]
            Subject::AppProcess {
                conversation_key,
                process,
                ..
            } => state.refuse_app(conversation_key, process.bundle()),
            Subject::App {
                conversation_key,
                bundle_identity,
            } => state.refuse_app(conversation_key, bundle_identity),
            Subject::Takeover { conversation_key } => state.refuse_takeover(conversation_key),
            #[cfg(takeover_timed_approval_reviewed)]
            Subject::TimedTakeover {
                conversation_key, ..
            } => state.refuse_takeover(conversation_key),
            Subject::Login { .. } => {}
        }
        drop(state);
        self.agent_grants.wake_running_uses();
    }

    /// Take a waiting call off its question, and withdraw the question when
    /// asked to and no other call is waiting on it, in place or suspended.
    fn leave(&self, waiter: Waiter<'_>, withdraw: bool) {
        let ask_id = waiter.ask_id.clone();
        drop(waiter);
        if !withdraw || crate::cingulate_client::desk::program::program_holds(&ask_id) {
            return;
        }
        let mut state = lock(&self.state);
        let still_wanted = state
            .questions
            .get(&ask_id)
            .is_some_and(|question| !question.parked.is_empty());
        if still_wanted {
            return;
        }
        if let Some(question) = state.questions.remove(&ask_id) {
            withdraw_question(&mut state, &ask_id, question);
        }
    }

    /// Forget everything held for a conversation whose last route unbound.
    ///
    /// Remembered refusals are cleared; agent grants are unchanged. Held cards
    /// are withdrawn by their callers; detached cards stay answerable until scope revocation.
    pub fn end_conversation(&self, conversation_key: &str) {
        let mut state = lock(&self.state);
        state
            .conversation_app_denies
            .retain(|(conversation, _)| conversation != conversation_key);
        state.takeover_denies.remove(conversation_key);
        state
            .login_answers
            .retain(|subject, _| subject.conversation_key() != conversation_key);
        let asked: Vec<String> = state
            .questions
            .iter()
            .filter(|(_, question)| {
                question.subject.ends_with_conversation(conversation_key)
                    && !question.parked.is_empty()
            })
            .map(|(ask_id, _)| ask_id.clone())
            .collect();
        for ask_id in asked {
            if let Some(question) = state.questions.remove(&ask_id) {
                withdraw_question(&mut state, &ask_id, question);
            }
        }
    }

    /// Forget pending memory records when the session scope is revoked.
    pub fn forget_conversation_questions(&self, conversation_key: &str) {
        let mut state = lock(&self.state);
        state
            .questions
            .retain(|_, question| !question.subject.ends_with_conversation(conversation_key));
        state
            .applying
            .retain(|_, question| !question.subject.ends_with_conversation(conversation_key));
        state
            .open_by_subject
            .retain(|(subject, _), _| !subject.ends_with_conversation(conversation_key));
    }

    /// Process cards and approvals end with the exact scope, not with any
    /// other scope that happens to carry the same conversation key.
    #[cfg(any(windows, test, permission_fixtures))]
    pub fn revoke_process_scopes(&self, matches: impl Fn(&ScopeKey) -> bool) {
        process_approval::revoke_matching(&mut lock(&self.state), |scope, _| matches(scope));
    }

    /// Close one open question, so an answer that arrives afterwards grants
    /// nothing. Returns whether it was open.
    ///
    /// For a call that already replied `consent_pending` and is being
    /// withdrawn: no call waits on the question any more, so closing it strands
    /// nobody.
    pub fn withdraw_question_by_id(&self, ask_id: &str) -> bool {
        let mut state = lock(&self.state);
        let Some(question) = state.questions.remove(ask_id) else {
            return false;
        };
        withdraw_question(&mut state, ask_id, question);
        true
    }

    /// Whether a question is still open, for callers and tests that need to
    /// know if a late answer would still be applied.
    pub fn question_open(&self, ask_id: &str) -> bool {
        lock(&self.state).questions.contains_key(ask_id)
    }

    /// List local, unexpired permanent app rows held by heads. Temporary and
    /// worker rows belong to the unified permissions inventory instead.
    pub fn list(&self) -> Value {
        self.list_agent_app_grants()
    }

    /// A dry run and a real revoke use the same local permanent-app predicate.
    pub fn revoke(&self, grantee: &str, bundle_identity: &str, dry_run: bool) -> Value {
        self.revoke_agent_app_grants(grantee, bundle_identity, dry_run)
    }
}

impl GrantState {
    /// Whether the person refused this in the caller's conversation.
    fn refuses(&self, caller: &GrantCaller, need: &GrantNeed) -> bool {
        let conversation = &caller.conversation_key;
        match need {
            GrantNeed::App {
                bundle_identity, ..
            } => {
                !conversation.is_empty()
                    && self
                        .conversation_app_denies
                        .contains(&(conversation.clone(), bundle_identity.clone()))
            }
            GrantNeed::Takeover => self.takeover_denies.contains(conversation),
        }
    }

    /// Refuse the app for the conversation and end what uses it there now.
    fn refuse_app(&mut self, conversation: &str, app: &str) {
        self.end_uses(conversation, Some(app));
        #[cfg(any(windows, test, permission_fixtures))]
        self.process_approvals
            .retain(|(_, of, approved), approval| {
                let refused = of == conversation && approved == app;
                if refused {
                    approval.revoke();
                }
                !refused
            });
        self.conversation_app_denies
            .insert((conversation.to_owned(), app.to_owned()));
    }

    /// The same for the mouse and keyboard.
    fn refuse_takeover(&mut self, conversation: &str) {
        self.end_uses(conversation, None);
        self.takeover_denies.insert(conversation.to_owned());
    }

    fn end_uses(&mut self, conversation: &str, app: Option<&str>) {
        let key = (conversation.to_owned(), app.map(str::to_owned));
        if let Some(used) = self.in_use.remove(&key).and_then(|used| used.upgrade()) {
            used.store(true, Ordering::Release);
        }
    }
}

/// Subscribe before awaiting so a competing holder or drain can finish first.
fn join_open(
    state: &mut GrantState,
    subject: &(Subject, bool),
) -> Option<(String, u64, SettledWatch, watch::Receiver<bool>)> {
    let ask_id = state.open_by_subject.get(subject).cloned()?;
    if state
        .applying
        .get(&ask_id)
        .is_some_and(|question| *question.completion.borrow())
    {
        state.applying.remove(&ask_id);
        state.open_by_subject.remove(subject);
        return None;
    }
    let question = match state.questions.get_mut(&ask_id) {
        Some(question) => question,
        None => state.applying.get_mut(&ask_id)?,
    };
    let id = question.next_waiter;
    question.next_waiter += 1;
    question.parked.insert(id);
    Some((
        ask_id,
        id,
        question.settled.subscribe(),
        question.completion.subscribe(),
    ))
}

fn withdraw_question(state: &mut GrantState, ask_id: &str, question: OpenQuestion) {
    let subject = (question.subject, question.device_check);
    if state.open_by_subject.get(&subject).map(String::as_str) == Some(ask_id) {
        state.open_by_subject.remove(&subject);
    }
}

/// Display effects describe consent; settlement still validates the original offered words.
///
/// `identity` is the code-signing identity the grant will be recorded
/// against, read for the process the call resolved.
#[cfg(any(test, permission_fixtures))]
pub fn question_body(
    need: &GrantNeed,
    offered: &[&'static str],
    signature_changed: bool,
    identity: Option<&AppIdentity>,
) -> Value {
    question_body_for_scope(
        need,
        offered,
        signature_changed,
        identity,
        None,
        #[cfg(takeover_timed_approval_reviewed)]
        None,
    )
}

/// The card that production makes for a Fonso with this name, for tests of cards.
#[cfg(any(test, permission_fixtures))]
pub fn sample_question(
    need: &GrantNeed,
    offered: &[&'static str],
    signature_changed: bool,
    fonso: Option<&str>,
) -> Value {
    let fonso = fonso.and_then(|name| Fonso::named("agent-cedar", name));
    question_body_for_scope(
        need,
        offered,
        signature_changed,
        None,
        fonso.as_ref(),
        #[cfg(takeover_timed_approval_reviewed)]
        None,
    )
}

/// The same for the mouse in one app for 30 minutes.
#[cfg(all(any(test, permission_fixtures), takeover_timed_approval_reviewed))]
pub fn sample_timed_question(app: &str, bundle: &str, offered: &[&'static str]) -> Value {
    let question = timed_takeover::Question::sample(app, bundle);
    let need = GrantNeed::Takeover;
    question_body_for_scope(&need, offered, false, None, None, Some(&question))
}

/// The time of every choice on these cards that isn't for good or for one call.
const THIRTY_MINUTES: Duration = Duration::from_millis(THIRTY_MINUTES_MS);

fn question_body_for_scope(
    need: &GrantNeed,
    offered: &[&'static str],
    signature_changed: bool,
    identity: Option<&AppIdentity>,
    fonso: Option<&Fonso>,
    #[cfg(takeover_timed_approval_reviewed)] timed_takeover: Option<&timed_takeover::Question>,
) -> Value {
    use crate::consent_card::*;
    let (title, target, deadline) = match need {
        GrantNeed::App { display_name, .. } => (
            Phrase::CardAppQuestion {
                fonso: fonso.cloned(),
                app: Name::of_app(display_name),
            },
            Target {
                kind: TargetKind::App,
                label: Said::app(display_name),
            },
            APP_QUESTION_DEADLINE,
        ),
        GrantNeed::Takeover => (
            Phrase::CardMouseKeyboardQuestion {
                fonso: fonso.cloned(),
            },
            Target {
                kind: TargetKind::Machine,
                label: Phrase::YourMouseAndKeyboard.into(),
            },
            TAKEOVER_QUESTION_DEADLINE,
        ),
    };
    let scope = grant_scope(need, identity);
    #[cfg(takeover_timed_approval_reviewed)]
    let (title, target, scope) = match timed_takeover {
        Some(question) => question.card_fields(fonso),
        None => (title, target, scope),
    };
    let grants = cards::render_options(
        need,
        offered,
        #[cfg(takeover_timed_approval_reviewed)]
        timed_takeover.is_some(),
    );
    let mut facts = Vec::new();
    let mut prompt = Vec::new();
    if signature_changed {
        prompt.push(Phrase::CardAppSignatureChanged);
    }
    match need {
        GrantNeed::App {
            bundle_identity,
            display_name,
            code,
        } => {
            facts.extend(code.provenance().facts(bundle_identity));
            prompt.push(if signature_changed {
                // After the sentence about the signature, "it" would mean the app.
                Phrase::CardAppAccessNamed {
                    fonso: fonso.cloned(),
                }
            } else {
                Phrase::CardAppAccess
            });
            if need.is_chat_app() {
                prompt.push(Phrase::CardChatWriteAsYou);
            }
            if need.is_terminal() {
                prompt.push(Phrase::CardTerminalAccess);
            }
            #[cfg(any(windows, test, permission_fixtures))]
            let reason = offered
                .contains(&process_approval::ALLOW_RUNNING_APP)
                .then(|| code.process_approval_reason());
            #[cfg(any(windows, test, permission_fixtures))]
            if reason == Some(process_approval::ProcessApprovalReason::FilesCanChange) {
                prompt.push(Phrase::CardAppFilesCanChange);
            }
            let runtime = offered.contains(&ALLOW_30M) && need.is_shared_runtime();
            #[cfg(any(windows, test, permission_fixtures))]
            let runtime =
                runtime || reason == Some(process_approval::ProcessApprovalReason::SharedRuntime);
            if runtime {
                prompt.push(Phrase::CardSharedRuntime {
                    app: Name::of_app(display_name),
                });
            }
        }
        GrantNeed::Takeover => {
            #[cfg(not(takeover_timed_approval_reviewed))]
            let covers = Phrase::CardMouseKeyboardAccess;
            #[cfg(takeover_timed_approval_reviewed)]
            facts.extend(
                timed_takeover
                    .into_iter()
                    .flat_map(timed_takeover::Question::provenance),
            );
            #[cfg(takeover_timed_approval_reviewed)]
            let covers = timed_takeover
                .map(timed_takeover::Question::disclosure)
                .unwrap_or(Phrase::CardMouseKeyboardAccess);
            prompt.extend([covers, Phrase::CardMouseStop]);
        }
    }
    ConsentCard {
        title: title.into(),
        prompt: Said::sentences(prompt.into_iter().map(Said::from)),
        target,
        facts,
        grants,
        decline: ConsentOption::decline(DENY, Phrase::DontAllow),
        expires_in: deadline,
        material_damage: true,
        late_execution: match need {
            GrantNeed::App { .. } => LateExecution::Execute,
            // Timed and standing takeover grants survive a late answer. The
            // allow_once option is the exception: apply_answer returns Once,
            // but the drain's apply settles without an executor, so no grant
            // is stored and execution is reported as approved_not_executed.
            // Only a program's card for 30 minutes in one app starts its
            // approval then (`keep_program_takeover`).
            GrantNeed::Takeover => LateExecution::Execute,
        },
        // Both kinds hold the call that needs the grant open while the person
        // decides (up to CONSENT_PARK_LIMIT), so the agent is blocked on it.
        urgency: Urgency::High,
        scope,
    }
    .render()
}

/// What an answer grants, named by the values the grant is recorded under.
///
/// An app grant is keyed on the bundle identity and is only honoured for a
/// process that still satisfies the signing identity read at ask time, so the
/// signer is named too: `team_id` as an "always" record stores it, or
/// `apple_anchored: true` for Apple's own applications, which have no Team ID.
/// The display name stays in the card's label, and the publisher in a fact.
/// A takeover grant hands over the machine's real pointer and keyboard.
fn grant_scope(need: &GrantNeed, identity: Option<&AppIdentity>) -> crate::consent_card::Scope {
    use crate::consent_card::Scope;
    match need {
        GrantNeed::App {
            bundle_identity, ..
        } => {
            let scope = Scope::new().with("app", bundle_identity.as_str());
            match identity {
                Some(AppIdentity {
                    team_id: Some(team_id),
                    ..
                }) => scope.with("team_id", team_id.as_str()),
                Some(identity) if identity.apple_anchored => scope.with("apple_anchored", true),
                _ => scope,
            }
        }
        GrantNeed::Takeover => Scope::new().with("takeover", "machine"),
    }
}

/// What the answer to a question is applied against, copied out so the store
/// can be written without holding the grant state.
struct AnsweredQuestion {
    #[cfg(any(windows, test, permission_fixtures))]
    process_code: Option<Arc<dyn AppCode>>,
    holder: Option<crate::agent_grants::GrantHolder>,
    card_ref: String,
    subject: Subject,
    offered: Vec<&'static str>,
    identity: Option<AppIdentity>,
    restored: bool,
}

/// A call parked on a question. Dropping it takes the call off the question.
struct Waiter<'a> {
    grants: &'a ComputerGrants,
    ask_id: String,
    id: u64,
}

impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        if let Some(question) = lock(&self.grants.state).questions.get_mut(&self.ask_id) {
            question.parked.remove(&self.id);
        }
    }
}

enum Ending {
    Settled(Settlement, Option<u64>),
    Withdrawn,
    TimedOut,
    Draining,
    Cancelled,
    /// This call ends unanswered. The question stays, since a program's call
    /// is still suspended on it.
    LeftToProgram(CardEnding),
}

#[cfg(test)]
mod installation_identity_tests {
    /// The value is in people's saved permissions, so it may never change.
    #[test]
    fn an_installation_keeps_its_identity_and_hides_the_systems_own_id() {
        let system_id = "0123456789abcdef0123456789abcdef";
        let identity = super::installation_identity(system_id);
        assert_eq!(
            identity,
            "3e66b96848077c8370b00cd1cd41affd9b12458215116e0bcbd45fbd4c6a4aee"
        );
        assert_ne!(
            identity,
            super::installation_identity("0123456789abcdef0123456789abcdee")
        );
    }
}

#[cfg(test)]
mod consent_card_tests {
    use super::*;

    #[test]
    fn takeover_card_has_a_decline_and_no_conversation_duration() {
        let body = question_body(
            &GrantNeed::Takeover,
            &[ALLOW_ONCE, COMPUTER_30M, COMPUTER_ALWAYS, DENY],
            false,
            None,
        );
        crate::consent_card::assert_contract(
            &body,
            &["allow_once", "computer_30m", "computer_always", "deny"],
            "deny",
        );
        assert!(body["params"].get("duration").is_none());
        assert_eq!(body["params"]["expires_in_ms"], 300_000);
        assert_eq!(body["params"]["urgency"], "high");
        assert_eq!(body["params"]["scope"], json!({"takeover": "machine"}));
        assert_eq!(
            body["params"].to_string(),
            concat!(
                r#"{"default":"deny","expires_in_ms":300000,"facts":[],"kind":"consent","late_execution":"execute","material_damage":true,"on_expiry":"deny","options":["#,
                r#"{"effect":"grant","id":"allow_once","label":"Allow once"},"#,
                r#"{"detail":"Every app, with your mouse and keyboard. In a terminal it can run any command as you.","effect":"grant","group":"danger","id":"computer_30m","label":"Allow the whole computer for 30 minutes"},"#,
                r#"{"detail":"Every app, with your mouse and keyboard. It still asks you for terminals, Slack, Discord and Telegram.","effect":"grant","group":"danger","id":"computer_always","label":"Always allow the whole computer, with exceptions"},"#,
                r#"{"effect":"decline","id":"deny","label":"Don't allow"}],"prompt":"It can bring any app to the front, type, and move your pointer. Move the mouse or press a key to stop it.","scope":{"takeover":"machine"},"#,
                r#""target":{"kind":"machine","label":"your mouse and keyboard"},"title":"Let this Fonso use your mouse and keyboard?","urgency":"high"}"#,
            ),
        );
    }
}

impl ConsentEffects for ComputerGrants {
    fn has_pending(&self, card: &RaisedCard) -> bool {
        let state = lock(&self.state);
        state.creating.contains(&card.subject)
            || state.questions.contains_key(&card.elicitation_id)
            || state.applying.contains_key(&card.elicitation_id)
    }

    fn restore(&self, card: &RaisedCard) -> bool {
        self.restore_question(card)
    }

    fn apply(
        &self,
        card: &RaisedCard,
        _record: &Record,
        ending: &CardEnding,
    ) -> Result<AppliedSettlement, ApplyFailed> {
        if lock(&self.state).creating.contains(&card.subject) {
            return Err(ApplyFailed(
                "the raising call is still recording the question".into(),
            ));
        }
        let completion = self.settle(&card.elicitation_id, ending, None)?;
        #[cfg(takeover_timed_approval_reviewed)]
        if completion.is_some() && self.keeps_program_takeover(&card.elicitation_id) {
            return Ok(AppliedSettlement {
                effect: Apply::KeptForLaterCalls,
                completion,
            });
        }
        Ok(AppliedSettlement {
            // A late login answer can be recorded from its durable card subject
            // even when the in-memory question was lost on restart.
            effect: if completion.is_some() || card.kind.single_use() {
                Apply::Applied
            } else {
                Apply::NoRecord
            },
            completion,
        })
    }
}

const ASK_AGAIN: &str = "The question to the person was taken back before they answered, so nothing was done. Call again to ask once more.";
/// For an answer that granted nothing: the permission couldn't be written, or its
/// 30 minutes were over before the answer could be applied.
pub const ANSWER_NOT_SAVED: &str = "The person's answer couldn't be saved, so nothing was done. Call again to ask once more. If it happens again, tell the person.";
const NOT_ASKED: &str = "The person couldn't be asked, so nothing was done. Call again once. If it's refused again, tell the person what you need.";

fn no_card(why: NoCard) -> ConsentRefusal {
    ConsentRefusal::Unavailable {
        reason: why.reason().unwrap_or("cancelled"),
        remedy: why.remedy().unwrap_or(NOT_ASKED),
    }
}

fn card_refusal(ending: &CardEnding) -> ConsentRefusal {
    let (reason, remedy) = match ending {
        CardEnding::NoCard(why) => return no_card(*why),
        CardEnding::NoAnswer => (
            "no_answer",
            "The person didn't answer in time, so nothing was done. Call again to ask once more when they are available.",
        ),
        CardEnding::NotPutToAnyone => (
            "not_put_to_anyone",
            "Nobody could be asked, and asking again reaches no one either. Don't repeat the call. Tell the person what you need.",
        ),
        CardEnding::DeliveryFailed => (
            "undeliverable",
            "The question could not be sent; retry this call.",
        ),
        CardEnding::Withdrawn => ("question_withdrawn", ASK_AGAIN),
        CardEnding::Granted { .. } | CardEnding::Declined { .. } => (
            "unrecognized_answer",
            "The person's answer couldn't be read, so it doesn't count as a yes. Call again to ask once more. If it happens again, tell the person.",
        ),
    };
    ConsentRefusal::Unavailable { reason, remedy }
}

impl ComputerGrants {
    pub fn register_drain(self: &Arc<Self>, drain: &crate::consent_drain::ConsentDrain) {
        for kind in [
            CardKind::AppControl,
            CardKind::Takeover,
            CardKind::LoginImport,
            CardKind::LoginCapture,
        ] {
            drain.register(kind, Arc::clone(self) as Arc<dyn ConsentEffects>);
        }
    }
}

pub fn admits_consent(facts: &crate::AcceptedBindFacts) -> bool {
    facts.admits_session_calls()
        && facts.agent_project_id_attested
        && facts.flow_id.is_none()
        && facts.scope.is_some()
}

pub async fn report_login_execution(
    carrier: &Arc<dyn QuestionCarrier>,
    answer: &LoginAnswer,
    reply: &Value,
    success: &str,
) {
    if !answer.taken_approval {
        return;
    }
    let Some(id) = answer.elicitation_id.as_deref() else {
        return;
    };
    let desk = carrier.desk();
    let (execution, reason) = login_execution_outcome(reply, success);
    if desk.finish_execution(id, execution, reason).is_err() {
        return;
    }
    let Ok(live) = carrier.live() else {
        return;
    };
    // Opening the live route retries the durable report, including a send whose
    // previous response was lost. No autonomous route is opened after a call ends.
    let _ = desk.session(&live).await;
}

pub fn execution_refusal_reason(
    reply: &Value,
) -> Option<crate::cingulate_client::wire::ExecutionReason> {
    use crate::cingulate_client::wire::ExecutionReason;
    let reason = reply["reason"]
        .as_str()
        .or_else(|| reply["detail"]["reason"].as_str())
        .unwrap_or_default();
    let outcome = reply["outcome"].as_str().unwrap_or_default();
    Some(
        if matches!(reason, "session_ended" | "scope_ended")
            || matches!(outcome, "session_ended" | "route_closed" | "cancelled")
        {
            ExecutionReason::SessionEnded
        } else if matches!(
            reason,
            "target_gone" | "app_not_found" | "profile_not_found"
        ) || matches!(
            outcome,
            "target_gone" | "app_not_found" | "profile_not_found"
        ) {
            ExecutionReason::TargetGone
        } else if reason.starts_with("grant_store_")
            || matches!(
                reason,
                "grant_not_recorded" | "vault_unreachable" | "vault_store_unavailable"
            )
        {
            ExecutionReason::GrantStoreUnavailable
        } else {
            ExecutionReason::RefusedAtDispatch
        },
    )
}

pub fn login_execution_outcome(
    reply: &Value,
    success: &str,
) -> (
    Execution,
    Option<crate::cingulate_client::wire::ExecutionReason>,
) {
    let outcome = reply["outcome"].as_str().unwrap_or_default();
    let reason = reply["reason"].as_str().unwrap_or_default();
    let execution = if outcome == success {
        Execution::Executed
    } else if matches!(outcome, "transfer_failed" | "internal_failure")
        || reason == "vault_call_failed"
        || (reason == "vault_deadline_exceeded"
            && reply["remedy"]
                .as_str()
                .is_some_and(|text| text.contains("may or may not")))
    {
        Execution::OutcomeUnknown
    } else {
        Execution::ApprovedNotExecuted
    };
    (
        execution,
        (execution == Execution::ApprovedNotExecuted)
            .then(|| execution_refusal_reason(reply))
            .flatten(),
    )
}

#[cfg(any(test, permission_fixtures))]
#[cfg_attr(
    not(test),
    allow(dead_code, unused_imports, reason = "only the tests here use the rest")
)]
pub mod tests;

mod agent_enforcement;
mod approval_settings;
pub use approval_settings::ApprovalSettings;
mod cards;
pub(crate) mod once;
mod saved_cards;
pub use cards::AppProvenance;
pub(crate) use saved_cards::app_writes;
#[cfg(any(windows, test, permission_fixtures))]
pub(crate) mod process_approval;
#[cfg(any(windows, test, permission_fixtures))]
pub use process_approval::ProcessApprovalReason;
#[cfg(target_os = "linux")]
pub mod linux_accessibility;
pub(crate) mod shared_runtimes;
pub mod terminal_apps;
#[cfg(any(test, permission_fixtures))]
pub use crate::chat_services::FIXTURE as CHAT_APP_FIXTURE;
#[cfg(takeover_timed_approval_reviewed)]
mod timed_takeover;

#[cfg(takeover_timed_approval_reviewed)]
pub trait TimedScopeLiveness: Send + Sync {
    fn timed_scope_ended(&self, key: &ScopeKey) -> bool;
}
#[cfg(takeover_timed_approval_reviewed)]
pub use timed_takeover::TimedApp;

/// While a newly raised card is being added to the in-memory pending map,
/// a concurrent answer drain must not mistake it for a record lost on restart.
struct Raising<'a> {
    grants: &'a ComputerGrants,
    subject: String,
}
impl Drop for Raising<'_> {
    fn drop(&mut self) {
        let mut state = lock(&self.grants.state);
        state.creating.remove(&self.subject);
        #[cfg(any(windows, test, permission_fixtures))]
        {
            state.raising_process = None;
        }
    }
}
