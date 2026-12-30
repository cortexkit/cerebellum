//! One record per tool call that arrived with a `call_key`, so a resent call is
//! answered from what the first one did instead of running again, and so
//! `tool.withdraw` can say what became of a call.
//!
//! # Why this exists
//!
//! A relay that loses a reply cannot tell whether the call ran. Without a
//! record, resending a keystroke or a click types or clicks twice. So every
//! caller that mints a `call_key` (the key is opaque here: the model-call broker's
//! `<lineage_id>:<wal_seq>`, Claude Code's `cc:<tool_use id>`, the supervising module's
//! `pf:<relay record id>`) gets one record per `(route principal, call_key)`.
//! The principal is part of the key because two callers can mint the same
//! string, and one caller's key must never answer for another's call. The
//! model's own `tool_call_id` is display-only and is never stored or used as a
//! key.
//!
//! # What is durable and what is not
//!
//! The durable file (`call_records.jsonl` beside the audit journal) holds only
//! closed, text-free facts: principal, call_key, the scope identity (from the
//! daemon's stamp on the call's route, see [`ScopeIdentity`]), the state, the outcome code, a
//! refusal reason code, `effect_status`, `posts_returned` and timestamps. Login
//! handoffs also keep a canonical origin, scope and closed settlement codes,
//! never the observations used to recognize login. It
//! never holds arguments, element ids, labels, typed text or reply bodies: a
//! reply to a read or a typing call can carry screen text, and this directory is
//! backed up. The full reply is held only in a bounded in-memory cache
//! ([`CACHE_MAX_REPLIES`], [`CACHE_MAX_BYTES`], [`CACHE_MAX_AGE`]), dropped when
//! the conversation ends. Once it is gone, or after a restart, a resend or
//! withdraw is answered from the durable facts, saying the body is no longer
//! retained. A resent call is never run again.
//!
//! # Ordering
//!
//! The `started` record is written and synced before the call does anything
//! with an effect (before any grant question, journal reservation or input).
//! Its settled state is written when the call's reply is sent, which is after
//! the call's own audit entry finalized, so this file never says a call replied
//! while its audit entry is still open. A process that died between the two
//! leaves `started` on disk; the next start reads it as `unknown`: the call may
//! or may not have run.
//!
//! # Bounds
//!
//! Records are kept for [`RETENTION`] (48 hours, longer than a runner's restart
//! sweep) and at most [`MAX_RECORDS`]. A key that aged out answers
//! `unknown_call`, exactly as one never seen does. That is the one way
//! `unknown_call` can be said of a key this module once accepted.
//!
//! # Calls without a key
//!
//! Run exactly as before, with no record, so they cannot be deduplicated or
//! withdrawn. The reply does not yet say so: every reply body is a capability
//! result validated against a closed, published schema, and a field saying it
//! would need a new vocabulary version.

use std::collections::{HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use cerebellum_core::journal::CallOriginRecord;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use subc_protocol::{Frame, FrameType, Principal};

use crate::ability_grants::mail_limit::{RecordedMail, ReplayHold, SafeReply};
use crate::ability_use::release::mail::Policy as MailReplyPolicy;
use crate::ability_use::KeptGrant;
#[cfg(test)]
mod mail_reply_tests;

mod browser_resume;
mod late;
mod recovery;
pub(crate) use browser_resume::{BrowserHold, BrowserResume};
pub use late::{ConsentEnding, HandoffEnding, HeldHandoff};

/// The file name under the journal data home.
pub const CALL_RECORD_FILE: &str = "call_records.jsonl";

/// The highest file version this build writes, and the newest it reads.
///
/// Version 3 adds text-free login handoff state and acknowledgements. Older
/// files advance to version 3 only when a handoff is recorded; ordinary calls
/// still use the version 2 format so placing a build does not close rollback.
/// Version 4 adds capture handoffs and their closed settlement vocabulary.
/// Only the first capture handoff requires reader 4; `browser.present` handoffs
/// remain readable by reader 3.
/// Version 5 adds consent custody. Only a held consent reply requires reader 5.
/// Version 6 adds scope-ended and unobserved-deposit settlements. Only the first
/// entry of either kind requires reader 6; startup and ordinary late-result pulls
/// do not raise the file's minimum reader version.
pub const CALL_RECORD_VERSION: u64 = 6;

const ORDINARY_CALL_RECORD_VERSION: u64 = 2;
const HANDOFF_CALL_RECORD_VERSION: u64 = 3;

/// The oldest file version this build reads.
const OLDEST_READ_CALL_RECORD_VERSION: u64 = 1;

/// The file's format, as the format floor and staging name it.
pub const CALL_RECORD_FORMAT: cerebellum_core::format_floor::DurableFormat =
    cerebellum_core::format_floor::DurableFormat::new("call-records", CALL_RECORD_VERSION);

/// The name `tool.withdraw` arrives under on a tool route.
pub const WITHDRAW_OPERATION: &str = "tool.withdraw";

/// How long a record is kept after it was last written.
pub const RETENTION: Duration = Duration::from_secs(48 * 60 * 60);

/// The most records kept. The oldest settled ones go first; a call still
/// running is never dropped.
pub const MAX_RECORDS: usize = 20_000;

/// The most reply bodies held in memory for resends.
pub const CACHE_MAX_REPLIES: usize = 256;

/// The most reply bytes held in memory for resends, all replies together.
pub const CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;

/// A single reply larger than this is not held at all: one screenshot must not
/// push every other reply out.
pub const CACHE_MAX_REPLY_BYTES: usize = 4 * 1024 * 1024;

/// How long a reply body is held for resends.
pub const CACHE_MAX_AGE: Duration = Duration::from_secs(30 * 60);

/// Whether `key` is an acceptable `call_key`, by the shared wire crate's own
/// rule (1 to 256 printable ASCII characters, 0x21 to 0x7E, no space), so every
/// provider and carrier agrees on the same bound.
pub fn valid_call_key(key: &str) -> bool {
    subc_protocol::tool_call::validate_call_key(key).is_ok()
}

/// The label a record stores for the route's verified principal.
pub fn principal_label(principal: Option<&Principal>) -> String {
    match principal {
        Some(Principal::Reserved { module_id }) => format!("reserved:{module_id}"),
        Some(Principal::Direct) => "direct".to_string(),
        Some(Principal::Unverified) => "unverified".to_string(),
        None => "absent".to_string(),
    }
}

/// The scope a call ran under: `(owner, ref, scope_epoch)`.
///
/// Taken only from the scope stamp the daemon put on the call's route bind,
/// never from a request body: a scope named in a request is caller-chosen, so
/// recording it would put an identity nobody verified into an audit record.
/// Absent for a call on a route opened without a scope.
///
/// These are identifiers (a principal label, the owner's opaque session ref,
/// a number), not screen text. The field has been part of this file's format
/// since its first version, so recording it changes no format version.
#[derive(Debug, Clone, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopeIdentity {
    pub owner: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub scope_epoch: u64,
}

impl ScopeIdentity {
    pub(crate) fn owner_key(&self) -> String {
        self.projection().0
    }

    fn projection(&self) -> (String, &str, u64) {
        let owner = self.owner.strip_prefix("reserved:").map_or_else(
            || self.owner.clone(),
            |module_id| {
                principal_label(Some(&cerebellum_core::principal::read_legacy_scope_owner(
                    &Principal::Reserved {
                        module_id: module_id.into(),
                    },
                )))
            },
        );
        (owner, &self.reference, self.scope_epoch)
    }

    /// The identity a daemon scope stamp names.
    pub fn from_stamp(stamp: &subc_protocol::scope::ScopeStamp) -> Self {
        Self {
            owner: principal_label(Some(&stamp.owner)),
            reference: stamp.scope_ref.clone(),
            scope_epoch: stamp.scope_epoch,
        }
    }
}

impl PartialEq for ScopeIdentity {
    fn eq(&self, other: &Self) -> bool {
        self.projection() == other.projection()
    }
}

impl std::hash::Hash for ScopeIdentity {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.projection().hash(state);
    }
}

#[cfg(test)]
mod rename_tests {
    use super::*;
    use std::hash::{Hash, Hasher};

    #[test]
    fn prefrontal_rename_call_scope_identity_preserves_bytes_and_keys() {
        for (before, after) in [
            ("prefrontal-core", "prefrontal"),
            ("prefrontal", "prefrontal-core"),
        ] {
            let make = |owner: &str, reference: &str, scope_epoch| ScopeIdentity {
                owner: format!("reserved:{owner}"),
                reference: reference.into(),
                scope_epoch,
            };
            let old = make(before, "head", 7);
            let new = make(after, "head", 7);
            let bytes = serde_json::to_vec(&old).unwrap();
            let loaded: ScopeIdentity = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(serde_json::to_vec(&loaded).unwrap(), bytes);
            assert_eq!(loaded.owner, format!("reserved:{before}"));
            assert_eq!(loaded, new);
            let hash = |key: &ScopeIdentity| {
                let mut state = std::collections::hash_map::DefaultHasher::new();
                key.hash(&mut state);
                state.finish()
            };
            assert_eq!(hash(&loaded), hash(&new));
            assert_ne!(loaded, make(after, "other", 7));
            assert_ne!(loaded, make(after, "head", 8));
            assert_ne!(loaded, make("aft", "head", 7));
            assert_ne!(loaded, make("prefrontal-corex", "head", 7));
            let entries = std::collections::HashMap::from([(loaded, "held-call")]);
            assert_eq!(entries.get(&new), Some(&"held-call"));
            let calls = CallRecords::in_memory();
            assert!(matches!(
                calls.begin_scoped("reserved:basal", "call", "conversation", Some(old), 1),
                Begin::Execute(_)
            ));
            calls
                .hold_consent("reserved:basal", "call", "card", 2)
                .unwrap();
            let different = make(after, "different", 7);
            calls.end_held_scope(&different, 3).unwrap();
            assert!(calls.has_pending_scope(&new));
            calls.end_held_scope(&new, 4).unwrap();
            assert!(!calls.has_pending_scope(&new));
            assert!(calls.held_scope_ended(&make(before, "head", 7)));
        }
    }
}

/// Where a recorded call stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallState {
    /// Accepted and running, or waiting for a login handoff to finish.
    Started,
    /// A dispatch was committed and the reply is final: the action ran.
    Replied,
    /// Nothing was dispatched, and that is proven (see [`DispatchEvidence`]):
    /// the action never ran.
    Refused,
    /// The call stopped to ask a person without dispatching. A held browser
    /// call may resume after approval; an ordinary consent reply cannot.
    Asked,
    /// It may or may not have run: a dispatch was committed and its effect is
    /// indeterminate, or nothing proves that no dispatch was committed, or no
    /// reply was recorded (the module stopped, or the route closed, first).
    Unknown,
}

/// One call, as written to the durable file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallRecord {
    pub principal: String,
    /// Opaque caller identity, not a page address: preserve even URL-shaped
    /// keys exactly for idempotency after restart and for echoing in late_results.
    /// URL projection or hashing would change the caller's wire identity.
    pub call_key: String,
    #[serde(default)]
    pub scope: Option<ScopeIdentity>,
    pub state: CallState,
    /// The reply's `outcome`, the error frame's code, or the held call's status.
    #[serde(default)]
    pub outcome: Option<String>,
    /// Why a refused call was refused, as `tool.withdraw` reports it.
    #[serde(default)]
    pub refusal_reason: Option<String>,
    #[serde(default)]
    pub effect_status: Option<String>,
    #[serde(default)]
    pub posts_returned: Option<u64>,
    /// The caller behind a relayed call, as the first call with this key
    /// named it. Attribution only: the record is found by `principal` and
    /// `call_key` alone, so a resend naming another origin is still the same
    /// call. Omitted when the call named no origin.
    #[serde(default, skip_serializing_if = "CallOriginRecord::is_absent")]
    pub origin: CallOriginRecord,
    pub started_at_ms: u64,
    #[serde(default)]
    pub settled_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<HeldHandoff>,
}

impl CallRecord {
    fn set_pending_handoff(&mut self, held: HeldHandoff) {
        let (state, outcome) = held.pending_call().expect("a new hold is pending");
        self.state = state;
        self.outcome = Some(outcome.into());
        self.refusal_reason = None;
        self.handoff = Some(held);
    }

    fn required_version(&self) -> u64 {
        match &self.handoff {
            Some(handoff) if handoff.requires_reader_6() => CALL_RECORD_VERSION,
            Some(handoff) if handoff.is_consent() => 5,
            Some(handoff) if handoff.is_capture() => 4,
            Some(_) => HANDOFF_CALL_RECORD_VERSION,
            None => ORDINARY_CALL_RECORD_VERSION,
        }
    }

    fn last_written_ms(&self) -> u64 {
        self.settled_at_ms.unwrap_or(self.started_at_ms)
    }
}

/// Why the durable file could not be read or written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallRecordError {
    Unreadable(String),
    Corrupt(String),
    /// Written by a newer build: this one does not read it and must not
    /// overwrite it.
    UnknownVersion(u64),
    /// The minimum reader version could not be recorded before writing.
    FormatFloorFailed(String),
    WriteFailed(String),
    /// The caller stopped waiting for its record to be saved.
    AdmissionTimedOut(String),
}

impl CallRecordError {
    pub fn reason_code(&self) -> &'static str {
        match self {
            Self::Unreadable(_) => "call_records_unreadable",
            Self::Corrupt(_) => "call_records_corrupt",
            Self::UnknownVersion(_) => "call_records_version_unknown",
            Self::FormatFloorFailed(_) | Self::WriteFailed(_) | Self::AdmissionTimedOut(_) => {
                "call_records_write_failed"
            }
        }
    }
}

impl std::fmt::Display for CallRecordError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(detail) => write!(formatter, "call records unreadable: {detail}"),
            Self::Corrupt(detail) => write!(formatter, "call records corrupt: {detail}"),
            Self::UnknownVersion(found) => write!(
                formatter,
                "call records are version {found}; this build reads version {CALL_RECORD_VERSION}"
            ),
            Self::FormatFloorFailed(detail)
            | Self::WriteFailed(detail)
            | Self::AdmissionTimedOut(detail) => {
                write!(formatter, "call records could not be written: {detail}")
            }
        }
    }
}

/// Where the durable file lives.
///
/// Filesystem storage records the minimum reader version in a format-floor
/// file before writing data. Staging checks that file and rejects a build
/// whose reader is too old; the bytes must never get ahead of that safeguard.
pub trait CallRecordStorage: Send + Sync {
    /// The whole file, or `None` if it was never written.
    fn load(&self) -> Result<Option<Vec<u8>>, CallRecordError>;
    /// Append and sync bytes after recording `version` as the minimum reader.
    /// `version` is the log header's version, not this build's reader maximum.
    fn append(&self, bytes: &[u8], version: u64) -> Result<(), CallRecordError>;
    /// Replace the file atomically after recording its minimum reader `version`.
    fn replace(&self, bytes: &[u8], version: u64) -> Result<(), CallRecordError>;
    /// Durably discard an incomplete append, preserving the complete prefix.
    fn truncate_tail(&self, complete: &[u8], version: u64) -> Result<(), CallRecordError> {
        self.replace(complete, version)
    }
}

/// The file held in memory. Clones share it, so opening a second
/// [`CallRecords`] over a clone models a restart.
#[derive(Debug, Clone, Default)]
pub struct InMemoryCallRecordStorage {
    bytes: Arc<Mutex<Option<Vec<u8>>>>,
}

impl InMemoryCallRecordStorage {
    pub fn new() -> Self {
        Self::default()
    }

    /// What a durable file would hold now, for tests that check it.
    pub fn contents(&self) -> Option<Vec<u8>> {
        self.bytes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl CallRecordStorage for InMemoryCallRecordStorage {
    fn load(&self) -> Result<Option<Vec<u8>>, CallRecordError> {
        Ok(self.contents())
    }

    fn append(&self, bytes: &[u8], _version: u64) -> Result<(), CallRecordError> {
        self.bytes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_with(Vec::new)
            .extend_from_slice(bytes);
        Ok(())
    }

    fn replace(&self, bytes: &[u8], _version: u64) -> Result<(), CallRecordError> {
        *self.bytes.lock().unwrap_or_else(PoisonError::into_inner) = Some(bytes.to_vec());
        Ok(())
    }
}

/// The file on disk.
#[derive(Debug, Clone)]
pub struct FilesystemCallRecordStorage {
    path: PathBuf,
    floor: cerebellum_core::format_floor::FormatFloor,
}

static TEMPORARY_SEQUENCE: AtomicU64 = AtomicU64::new(1);

impl FilesystemCallRecordStorage {
    /// A file at `path`, raising the format floor that governs that location:
    /// the operator's floor inside the module's data directory, none elsewhere.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let floor = cerebellum_core::format_floor::FormatFloor::governing(&path);
        Self { path, floor }
    }

    /// Raise `floor` instead of the one chosen from the file's location.
    pub fn with_format_floor(mut self, floor: cerebellum_core::format_floor::FormatFloor) -> Self {
        self.floor = floor;
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn raise_floor(&self, version: u64) -> Result<(), CallRecordError> {
        // Before anything is written: a file in this format with no floor
        // naming it would let staging pass a build that cannot read it.
        self.floor
            .raise(cerebellum_core::format_floor::DurableFormat::new(
                CALL_RECORD_FORMAT.name,
                version,
            ))
            .map_err(|error| CallRecordError::FormatFloorFailed(error.to_string()))
    }

    fn directory(&self) -> PathBuf {
        self.path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    }
}

impl CallRecordStorage for FilesystemCallRecordStorage {
    fn load(&self) -> Result<Option<Vec<u8>>, CallRecordError> {
        match File::open(&self.path) {
            Ok(mut file) => {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes)
                    .map_err(|error| CallRecordError::Unreadable(error.to_string()))?;
                Ok(Some(bytes))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(CallRecordError::Unreadable(error.to_string())),
        }
    }

    fn append(&self, bytes: &[u8], version: u64) -> Result<(), CallRecordError> {
        self.raise_floor(version)?;
        let failed = |error: std::io::Error| CallRecordError::WriteFailed(error.to_string());
        let mut file = cerebellum_core::private_fs::open_append(&self.path).map_err(failed)?;
        file.write_all(bytes).map_err(failed)?;
        file.sync_data().map_err(failed)
    }

    fn truncate_tail(&self, complete: &[u8], _version: u64) -> Result<(), CallRecordError> {
        let failed = |error: std::io::Error| CallRecordError::WriteFailed(error.to_string());
        let file = cerebellum_core::private_fs::open_lock(&self.path).map_err(failed)?;
        let len = complete.len() as u64;
        if file.metadata().map_err(failed)?.len() <= len {
            return Err(CallRecordError::WriteFailed(
                "the call journal changed before truncation".to_owned(),
            ));
        }
        file.set_len(len).map_err(failed)?;
        file.sync_all().map_err(failed)
    }

    fn replace(&self, bytes: &[u8], version: u64) -> Result<(), CallRecordError> {
        self.raise_floor(version)?;
        let failed = |error: std::io::Error| CallRecordError::WriteFailed(error.to_string());
        let directory = self.directory();
        cerebellum_core::private_fs::create_dir_all(&directory).map_err(failed)?;
        let temporary = directory.join(format!(
            ".{CALL_RECORD_FILE}.{}.{}.tmp",
            std::process::id(),
            TEMPORARY_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        // Written beside the target and renamed over it, so a crash mid-write
        // leaves the old file or the new one, never half of one.
        let written = (|| {
            let mut file = cerebellum_core::private_fs::create_new_file(&temporary)?;
            file.write_all(bytes)?;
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

/// A terminal reply held in memory so a resend gets the same bytes.
#[derive(Debug, Clone)]
pub struct CachedReply(Arc<RetainedReply>);

#[derive(Debug, Clone)]
struct RetainedReply {
    frame: Frame,
    action: Option<ReplayAction>,
    release: crate::grant_enforcement::reply_release::Release,
    outcome: Option<String>,
    /// What the call posted with the keyboard. The reply body cannot say so, and
    /// another reader's format words an unconfirmed `keys` or `type` reply by it.
    /// Never written to disk.
    input_posted: Option<crate::tool_result::Posted>,
    /// Length of the state text before recognised picture text was appended.
    #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
    picture_text_original_len: Option<usize>,
}

impl CachedReply {
    fn for_mail(template: Frame, safe: &SafeReply, outcome: Option<String>) -> Self {
        let mut frame = template;
        frame.header.ty = FrameType::Response;
        crate::egress::replace_body(
            &mut frame,
            serde_json::to_vec(safe.body()).expect("typed reply"),
        );
        Self(Arc::new(RetainedReply {
            frame,
            action: None,
            release: crate::grant_enforcement::reply_release::Release::ProviderMetadata,
            outcome,
            input_posted: None,
            #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
            picture_text_original_len: None,
        }))
    }

    pub(crate) fn action(&self) -> Option<&ReplayAction> {
        self.0.action.as_ref()
    }

    pub(crate) fn outcome(&self) -> Option<&str> {
        self.0.outcome.as_deref()
    }

    pub(crate) fn input_posted(&self) -> crate::tool_result::InputPosted {
        let posted = std::sync::OnceLock::new();
        if let Some(what) = self.0.input_posted {
            let _ = posted.set(what);
        }
        Arc::new(posted)
    }

    pub(crate) fn permits_disclosure(&self) -> bool {
        !matches!(self.action(), Some(ReplayAction::UserBrowser { .. }))
            || self.0.release.permits_disclosure()
    }

    pub(crate) fn page_proof(&self) -> Option<crate::grant_enforcement::reply_release::PageProof> {
        match (self.action(), &self.0.release) {
            (
                Some(ReplayAction::UserBrowser { .. }),
                crate::grant_enforcement::reply_release::Release::Page(proof),
            ) => Some(proof.clone()),
            _ => None,
        }
    }

    fn replace_result(&mut self, result: &Value, outcome: Option<String>) {
        // Snapshots may still share the old reply. Build the replacement from
        // its header and action so neither copies nor keeps the old body.
        self.0 = Arc::new(RetainedReply {
            frame: Frame {
                header: self.0.frame.header,
                body: serde_json::to_vec(result).expect("result serializes"),
            },
            action: self.0.action.clone(),
            release: crate::grant_enforcement::reply_release::Release::ProviderMetadata,
            outcome,
            input_posted: None,
            #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
            picture_text_original_len: None,
        });
    }

    fn withhold_ability(&mut self) {
        let outcome = self.0.outcome.clone();
        self.replace_result(&json!({"outcome": "ability_grant_required"}), outcome);
    }

    /// The recorded reply, readdressed to the request now being answered.
    pub fn readdressed(&self, ver: u8, channel: u16, epoch: u32, corr: u64) -> Frame {
        let mut frame = self.0.frame.clone();
        frame.header.ver = ver;
        frame.header.channel = channel;
        frame.header.epoch = epoch;
        frame.header.corr = corr;
        frame
    }

    /// The reply body as JSON, when it is a result rather than an error.
    pub fn result(&self) -> Option<Value> {
        (self.0.frame.header.ty == FrameType::Response)
            .then(|| serde_json::from_slice(&self.0.frame.body).ok())
            .flatten()
    }

    #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
    pub(crate) fn picture_text_original_len(&self) -> Option<usize> {
        self.0.picture_text_original_len
    }
}

/// What the call's reply said, reduced to what may be recorded.
#[derive(Debug, Clone)]
pub struct Settlement {
    state: CallState,
    outcome: Option<String>,
    refusal_reason: Option<String>,
    effect_status: Option<String>,
    posts_returned: Option<u64>,
    /// The id of the consent question a `consent_pending` reply left open, so
    /// a withdrawal can close it. Kept in memory only: a module restart closes
    /// every open consent question, so after one there is nothing to close.
    ask_id: Option<String>,
    reply: Option<CachedReply>,
}

/// What the handler observed while the call ran, beside its reply.
///
/// `refused` needs positive evidence that nothing was dispatched: a runner
/// reads `refused` as "never ran" and may run the action again, so a wrong
/// `refused` is a double execution. Everything ambiguous settles as unknown.
#[derive(Debug, Clone, Copy, Default)]
pub struct DispatchEvidence {
    /// The terminal arbiter observed the dispatch gate's sticky dispatch bit.
    /// It can be set before the witness is committed, so either bit rules out
    /// proof that the call never dispatched.
    pub gate_dispatched: bool,
    /// The request's witness was marked at a plane's dispatch commitment.
    pub committed: bool,
    /// The call reached a plane every one of whose dispatches passes a
    /// commitment that marks the witness, so an unmarked witness means none
    /// was made.
    pub commit_point: bool,
    /// A commitment no request could claim happened while the call ran. It
    /// might have been this call's, so the call's unmarked witness proves
    /// nothing.
    pub unattributed_commit: bool,
    /// The reply is one the tool handler sends from its checks before any
    /// plane is reached (a malformed request, an unbound route, a refused
    /// caller or capability).
    pub refused_before_dispatch: bool,
}

impl Settlement {
    /// Read the facts to record from the call's terminal frame and what the
    /// handler observed.
    ///
    /// Only closed codes are taken, each checked to look like one, so a reply
    /// that put text where a code belongs records nothing for it.
    pub fn from_reply(frame: &Frame, evidence: DispatchEvidence) -> Self {
        Self::from_reply_with_release(frame, evidence, Default::default())
    }

    pub(crate) fn from_reply_with_release(
        frame: &Frame,
        evidence: DispatchEvidence,
        release: crate::grant_enforcement::reply_release::Release,
    ) -> Self {
        Self::from_reply_inner(
            frame,
            evidence,
            release,
            #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
            None,
        )
    }

    /// Record a reply that must pass both checks to be kept: the page
    /// permission rule in `release` and the picture-text rule in `receipt`.
    #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
    pub(crate) fn from_reply_with_picture_text(
        frame: &Frame,
        evidence: DispatchEvidence,
        release: crate::grant_enforcement::reply_release::Release,
        receipt: Option<&crate::tool_result::PictureTextReceipt>,
    ) -> Self {
        Self::from_reply_inner(frame, evidence, release, receipt)
    }

    fn from_reply_inner(
        frame: &Frame,
        evidence: DispatchEvidence,
        release: crate::grant_enforcement::reply_release::Release,
        #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))] receipt: Option<
            &crate::tool_result::PictureTextReceipt,
        >,
    ) -> Self {
        use crate::grant_enforcement::reply_release::Release;

        let covered_picture = matches!(release, Release::CoveredPicture);
        let parsed = serde_json::from_slice::<Value>(&frame.body);
        let body = parsed.as_ref().unwrap_or(&Value::Null);
        let retain = release.retain_body();
        #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
        let retention = picture_text_retention(frame.header.ty, parsed.as_ref().ok(), receipt);
        #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
        let retain = retain && retention.is_some();
        let reply = retain.then(|| {
            CachedReply(Arc::new(RetainedReply {
                frame: frame.clone(),
                action: None,
                release,
                outcome: None,
                input_posted: None,
                #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
                picture_text_original_len: retention.flatten(),
            }))
        });
        let is_error = frame.header.ty == FrameType::Error;
        let structured = body.get("structuredContent").unwrap_or(body);
        let outcome = if is_error {
            code(body.get("code"))
        } else {
            code(structured.get("outcome"))
        };
        let effect_status = code(structured.get("effect_status"));
        let indeterminate = is_error
            || matches!(
                outcome.as_deref(),
                Some("dispatch_outcome_unknown" | "outcome_unknown")
            )
            || effect_status.as_deref() == Some("effect_indeterminate");
        let never_dispatched = !evidence.gate_dispatched
            && !evidence.committed
            && !evidence.unattributed_commit
            && (evidence.refused_before_dispatch || evidence.commit_point);
        let state = if evidence.committed {
            if indeterminate {
                CallState::Unknown
            } else {
                CallState::Replied
            }
        } else if !never_dispatched {
            CallState::Unknown
        } else if outcome.as_deref() == Some("consent_pending") {
            CallState::Asked
        } else {
            CallState::Refused
        };
        // A person's denial, as the computer plane words it and as the browser
        // plane words it (a refused authorization whose question was declined).
        let denied = outcome.as_deref() == Some("consent_denied")
            || (outcome.as_deref() == Some("authorization_denied")
                && structured
                    .pointer("/detail/decision")
                    .and_then(Value::as_str)
                    == Some("declined"));
        let refusal_reason = (state == CallState::Refused).then(|| {
            if denied {
                "denied".to_string()
            } else {
                outcome
                    .as_deref()
                    .filter(|outcome| *outcome != "ok")
                    .map(str::to_owned)
                    .unwrap_or_else(|| "not_dispatched".to_string())
            }
        });
        let ask_id = (state == CallState::Asked)
            .then(|| {
                structured
                    .get("ask_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .flatten();
        let mut settlement = Self {
            state,
            refusal_reason,
            outcome,
            effect_status,
            posts_returned: structured.get("posts_returned").and_then(Value::as_u64),
            ask_id,
            reply,
        };
        // A successful covered read has completed even though it neither
        // committed a mutation nor leaves a body that could attest to it later.
        if covered_picture
            && frame.header.ty == FrameType::Response
            && !indeterminate
            && settlement.outcome.as_deref() == Some("ok")
        {
            settlement.state = CallState::Replied;
            settlement.refusal_reason = None;
        }
        settlement
    }

    /// Keep with the held reply what the call posted, so a repeat of the call in
    /// another task can word it as the first answer was.
    pub(crate) fn with_input_posted(mut self, posted: Option<crate::tool_result::Posted>) -> Self {
        if let Some(reply) = &mut self.reply {
            Arc::make_mut(&mut reply.0).input_posted = posted;
        }
        self
    }

    /// An admission that finished after its caller stopped waiting must never
    /// authorize execution. Keep the unavailable frame for replay, with the
    /// durable reason distinguishing this refusal from a store write failure.
    pub fn admission_timeout(frame: &Frame) -> Self {
        let mut settlement = Self::from_reply(
            frame,
            DispatchEvidence {
                refused_before_dispatch: true,
                ..DispatchEvidence::default()
            },
        );
        settlement.refusal_reason = Some("call_record_admission_timeout".to_string());
        settlement
    }
}

/// Withhold replies that fail the receipt's picture-and-text checks but still
/// carry a picture descriptor or the committed text. Keep the original length
/// only for the matching supplement, so a replay without the picture can
/// restore the original text.
#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
fn picture_text_retention(
    ty: FrameType,
    body: Option<&Value>,
    receipt: Option<&crate::tool_result::PictureTextReceipt>,
) -> Option<Option<usize>> {
    let Some(receipt) = receipt else {
        return Some(None);
    };
    let body = body?;
    if receipt.matches_removed_projection(ty, body) {
        Some(None)
    } else if receipt.matches_committed_projection(ty, body) {
        Some(Some(receipt.original_len))
    } else if receipt.contains_committed_text(body)
        || body["structuredContent"].get("image").is_some()
    {
        None
    } else {
        Some(None)
    }
}

/// A value read as a code only if it looks like one: a short run of lowercase
/// letters, digits and underscores.
fn code(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?;
    let shaped = !text.is_empty()
        && text.len() <= 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
    shaped.then(|| text.to_string())
}

/// Permission to run a call, handed out once per `(principal, call_key)`.
#[must_use = "a started call must be settled"]
#[derive(Debug)]
pub struct CallTicket {
    key: Key,
    started: std::sync::Arc<CallSnapshot>,
    mail_admission: MailAdmission,
}

impl CallTicket {
    pub(crate) fn identity(&self) -> &(String, String) {
        &self.key
    }

    pub(crate) fn started(&self) -> &std::sync::Arc<CallSnapshot> {
        &self.started
    }
}

/// What to do with a keyed call.
#[derive(Debug)]
pub enum Begin {
    /// First time seen, and recorded durably: run it.
    Execute(CallTicket),
    /// The first call with this key is still running.
    InFlight,
    /// The first call replied, and its reply is held: send it again.
    Replay(CachedReply),
    AbilityReplay(CachedReply, Option<KeptGrant>),
    MailReplay(Box<MailReplay>),
    /// The recorded call does not belong to this caller and tool.
    ReplayRefused,
    /// The first call replied, and its body is no longer held.
    NotRetained {
        outcome: Option<String>,
    },
    /// The first call started and never recorded a reply.
    OutcomeUnknown,
    /// A runner head has no call with this key in its stamped scope.
    ScopeMismatch,
    /// No record can be written, so the call is not run: it could not be
    /// protected against a resend.
    Unavailable(CallRecordError),
}

/// No payload is returned by `begin_tool` for an admitted Mail call.
#[derive(Debug)]
pub struct MailReplay {
    pub(crate) mail: RecordedMail,
    pub(crate) action: ReplayAction,
    pub(crate) outcome: Option<String>,
    pub(crate) kept: Option<KeptGrant>,
    pub(crate) policy: MailReplyPolicy,
    pub(crate) found_at: tokio::time::Instant,
}

pub(crate) enum MailPayload {
    Full(CachedReply),
    Safe(SafeReply),
    Missing,
}

pub(crate) enum CallScope {
    Recorded(Option<ScopeIdentity>),
    RunnerHead(ScopeIdentity),
}

/// Authorization data for the in-memory reply cache. Durable rows do not
/// restore cached replies, so they do not need to store this identity.
#[derive(Debug)]
pub(crate) struct ReplayTool {
    pub name: Option<String>,
    pub agent: Option<String>,
    pub action: ReplayAction,
}

/// Route admission for the original action, not the action named on a retry.
#[derive(Debug, Clone)]
pub(crate) enum ReplayAction {
    /// There is no separate route admission for ability actions or for a
    /// flat request that could not be translated into an action.
    NoDispatch,
    Plane(String),
    UserBrowser {
        action: String,
        capability: Option<String>,
    },
    Management(&'static str),
}

impl ReplayTool {
    fn runs_under_grant(&self) -> bool {
        crate::ability_use::runs_under_grant(self.name.as_deref())
    }

    fn is_mail_notice(&self) -> bool {
        self.name.as_deref() == Some(crate::mail_address::tool::NAME)
    }
}

/// What is known about a call, for `tool.withdraw`.
#[derive(Debug, Clone)]
pub struct CallSnapshot {
    /// The scope the call was recorded under, which decides whether a scope's
    /// owner may withdraw it.
    pub scope: Option<ScopeIdentity>,
    pub state: CallState,
    pub outcome: Option<String>,
    pub refusal_reason: Option<String>,
    pub ask_id: Option<String>,
    pub reply: Option<CachedReply>,
}

/// The result of looking a key up for `tool.withdraw`.
#[derive(Debug)]
pub enum Lookup {
    /// The caller raised this call.
    Own(CallSnapshot),
    /// Another principal raised a call with this key; this caller may not
    /// withdraw it.
    OtherPrincipal,
    /// No record has this key.
    Unknown,
    Unavailable(CallRecordError),
}

/// The `tool.withdraw` answer for a recorded call.
///
/// A completed Your Chrome call keeps its outcome even if its original
/// permissions no longer allow the result body to be disclosed.
pub fn withdraw_answer(snapshot: &CallSnapshot) -> Value {
    match snapshot.state {
        CallState::Started | CallState::Unknown => {
            json!({"answer": "already_started", "outcome": "unknown"})
        }
        CallState::Refused => json!({
            "answer": "refused",
            "reason": snapshot
                .refusal_reason
                .clone()
                .or_else(|| snapshot.outcome.clone())
                .unwrap_or_else(|| "refused".to_string()),
        }),
        // The call only asked a person. The withdrawal handler releases any
        // pending browser continuation before returning this answer.
        CallState::Asked => json!({"answer": "withdrawn"}),
        CallState::Replied => match snapshot
            .reply
            .as_ref()
            .filter(|reply| reply.permits_disclosure())
            .and_then(CachedReply::result)
        {
            Some(result) => {
                json!({"answer": "completed", "result": result, "result_retained": true})
            }
            None => json!({
                "answer": "completed",
                "outcome": snapshot.outcome,
                "result_retained": false,
            }),
        },
    }
}

type Key = (String, String);
type MailAdmission = Arc<std::sync::OnceLock<RecordedMail>>;

#[derive(Debug)]
struct Entry {
    replay_tool: Option<ReplayTool>,
    ability_grant: Option<KeptGrant>,
    mail_admission: MailAdmission,
    mail_reply_policy: Option<MailReplyPolicy>,
    mail_unheld_success: bool,
    /// See [`CallRecords::never_hold_success`].
    success_unheld: bool,
    /// The permission of an ability call ended before its reply left.
    ability_withheld: bool,
    browser_resume: Option<BrowserResume>,
    browser_hold: Option<BrowserHold>,
    resumed_result: bool,
    consent_ended: bool,
    // Capture can start depositing after its held reply. Process-local only:
    // pending captures restart as handoff_interrupted, without a dispatch mark.
    held_dispatched: bool,
    record: CallRecord,
    conversation_key: String,
    ask_id: Option<String>,
    reply: Option<CachedReply>,
    reply_bytes: usize,
    cached_at: Option<Instant>,
    late_seq: Option<u64>,
}

impl Entry {
    fn snapshot(&self) -> CallSnapshot {
        // A delivery can withhold the reading after the terminal write. Report
        // the chosen refusal without rewriting that durable record or changing
        // an issued command's outcome.
        let withheld = self
            .record
            .settled_at_ms
            .and(self.mail_admission.get())
            .and_then(RecordedMail::safe_reply)
            .and_then(|safe| match safe {
                SafeReply::Withheld(body) => body["outcome"].as_str().map(str::to_owned),
                SafeReply::Redacted(_) => None,
            });
        CallSnapshot {
            scope: self.record.scope.clone(),
            state: self.record.state,
            outcome: withheld.or_else(|| self.record.outcome.clone()),
            refusal_reason: self.record.refusal_reason.clone(),
            ask_id: self.ask_id.clone(),
            // Withdraw has its own admission and does not check ability grants.
            reply: (!self
                .replay_tool
                .as_ref()
                .is_some_and(ReplayTool::runs_under_grant))
            .then(|| self.reply.clone())
            .flatten(),
        }
    }
}

#[derive(Debug)]
struct Inner {
    /// Why the durable file cannot be used, if it cannot. Keyed calls are then
    /// refused rather than run unprotected.
    broken: Option<CallRecordError>,
    recovery: Option<recovery::Recovery>,
    retry_after: Option<Instant>,
    retention_start_ms: u64,
    /// The header actually written, not the highest version this build reads.
    /// It increases only when a record needs newer fields, and never decreases.
    file_version: u64,
    appended_since_compaction: usize,
    entries: HashMap<Key, Entry>,
    cached: VecDeque<Key>,
    cached_bytes: usize,
    incarnation: String,
    late_heads: HashMap<String, u64>,
    handoffs: HashMap<String, Key>,
    ended_scopes: std::collections::HashSet<ScopeIdentity>,
}

/// The call records of one module process.
pub struct CallRecords {
    pub(crate) display: std::sync::OnceLock<crate::tool_display::WeakRecords>,
    pub(crate) events: Arc<crate::event_publish::Publisher>,
    storage: Box<dyn CallRecordStorage>,
    inner: Mutex<Inner>,
    latch: browser_resume::WithdrawLatch,
    broken: AtomicBool,
}

impl std::fmt::Debug for CallRecords {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CallRecords")
            .finish_non_exhaustive()
    }
}

fn header(version: u64) -> Vec<u8> {
    let mut line = serde_json::to_vec(&json!({
        "format": CALL_RECORD_FORMAT.name,
        "version": version,
    }))
    .expect("the header serializes");
    line.push(b'\n');
    line
}

fn line(record: &CallRecord) -> Result<Vec<u8>, CallRecordError> {
    let mut line = serde_json::to_vec(record)
        .map_err(|error| CallRecordError::WriteFailed(error.to_string()))?;
    line.push(b'\n');
    Ok(line)
}

/// Decode the complete, newline-terminated prefix and read its header version.
fn parse_versioned(bytes: &[u8]) -> Result<(u64, Vec<CallRecord>), CallRecordError> {
    let text =
        std::str::from_utf8(bytes).map_err(|error| CallRecordError::Corrupt(error.to_string()))?;
    let mut lines = text.split_terminator('\n');
    let Some(first) = lines.next() else {
        return Ok((ORDINARY_CALL_RECORD_VERSION, Vec::new()));
    };
    let header: Value =
        serde_json::from_str(first).map_err(|error| CallRecordError::Corrupt(error.to_string()))?;
    // Read before the records, so a file from a newer build is reported as a
    // version this build does not read rather than as corruption: the remedy
    // differs (run the newer build, not repair).
    let Some(version) = header.get("version").and_then(Value::as_u64) else {
        return Err(CallRecordError::Corrupt(
            "the header names no version".to_string(),
        ));
    };
    if !(OLDEST_READ_CALL_RECORD_VERSION..=CALL_RECORD_VERSION).contains(&version) {
        return Err(CallRecordError::UnknownVersion(version));
    }
    if header.get("format").and_then(Value::as_str) != Some(CALL_RECORD_FORMAT.name) {
        return Err(CallRecordError::Corrupt(
            "the header names another format".to_string(),
        ));
    }
    lines
        .filter(|line| !line.is_empty())
        .map(|line| {
            serde_json::from_str(line).map_err(|error| CallRecordError::Corrupt(error.to_string()))
        })
        .collect::<Result<_, _>>()
        .map(|records| (version, records))
}

#[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
pub(crate) fn validate_call_record_snapshot(bytes: &[u8]) -> Result<(), CallRecordError> {
    // Opening the live store tolerates a torn final row by leaving it untouched
    // until a later write; validate the same complete prefix without truncating it.
    let end = bytes
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |index| index + 1);
    parse_versioned(&bytes[..end]).map(drop)
}

impl CallRecords {
    /// Keep the call's original Mail identity even if no grant was retained.
    /// A replay will need it before taking a body out of this record.
    pub(crate) fn bind_mail_admission(
        &self,
        principal: String,
        key: String,
        mail: crate::ability_grants::mail_limit::RecordedMail,
    ) {
        if let Some(entry) = self.lock().entries.get_mut(&(principal, key)) {
            if entry
                .replay_tool
                .as_ref()
                .is_some_and(ReplayTool::runs_under_grant)
                && entry.record.state == CallState::Started
            {
                let _ = entry.mail_admission.set(mail);
            }
        }
    }

    pub(crate) fn bind_mail_reply_policy(
        &self,
        key: &Key,
        mail: &RecordedMail,
        policy: MailReplyPolicy,
    ) {
        if let Some(entry) = self.lock().entries.get_mut(key) {
            if entry
                .mail_admission
                .get()
                .is_some_and(|original| original.same_call(mail))
            {
                entry.mail_reply_policy = Some(policy);
            }
        }
    }

    /// Fetch only after acquiring a replay hold, or when the choice is known
    /// to be safe. Key reuse and reply eviction can happen after lookup.
    pub(crate) fn mail_payload(
        &self,
        key: &Key,
        mail: &RecordedMail,
        hold: Option<&ReplayHold>,
    ) -> MailPayload {
        let mut inner = self.lock();
        Self::expire_reply(&mut inner, key);
        let Some(entry) = inner.entries.get(key).filter(|entry| {
            entry
                .mail_admission
                .get()
                .is_some_and(|original| original.same_call(mail))
        }) else {
            return MailPayload::Missing;
        };
        if entry.reply.is_some() || entry.mail_unheld_success {
            if let Some(safe) = mail.safe_reply() {
                return MailPayload::Safe(safe);
            }
        }
        match (&entry.reply, hold.is_some_and(|hold| hold.matches(mail))) {
            (Some(full), true) => MailPayload::Full(full.clone()),
            _ => MailPayload::Missing,
        }
    }

    pub(crate) fn keep_safe_mail_reply(&self, key: &Key, mail: &RecordedMail, template: Frame) {
        let Some(safe) = mail.safe_reply() else {
            return;
        };
        let mut inner = self.lock();
        Self::expire_reply(&mut inner, key);
        let Some(entry) = inner.entries.get_mut(key).filter(|entry| {
            entry.record.settled_at_ms.is_some()
                && entry
                    .mail_admission
                    .get()
                    .is_some_and(|original| original.same_call(mail))
        }) else {
            // Settlement reads the call's choice as well. If the key was reused,
            // nothing about the old delivery belongs to the newer entry.
            return;
        };
        let had_reply = entry.reply.is_some();
        if !had_reply && !std::mem::take(&mut entry.mail_unheld_success) {
            return;
        }
        let mut safe = CachedReply::for_mail(template, &safe, entry.record.outcome.clone());
        Arc::make_mut(&mut safe.0).action =
            entry.replay_tool.as_ref().map(|tool| tool.action.clone());
        let size = safe.0.frame.body.len();
        entry.reply = None;
        let freed = std::mem::take(&mut entry.reply_bytes);
        let mut added = 0;
        if size <= CACHE_MAX_REPLY_BYTES {
            entry.reply = Some(safe);
            entry.reply_bytes = size;
            if !had_reply {
                entry.cached_at = Some(Instant::now());
            }
            added = size;
        }
        if added != 0 && !had_reply {
            inner.cached.push_back(key.clone());
        }
        inner.cached_bytes = inner.cached_bytes - freed + added;
        Self::trim_reply_cache(&mut inner);
    }

    pub(crate) fn bind_ability_grant(&self, principal: String, key: String, grant: KeptGrant) {
        if let Some(entry) = self.lock().entries.get_mut(&(principal, key)) {
            if entry
                .replay_tool
                .as_ref()
                .is_some_and(ReplayTool::runs_under_grant)
                && entry.record.state == CallState::Started
            {
                entry.ability_grant = Some(grant);
            }
        }
    }

    /// Don't hold this running call's reply for a resend if it succeeds. For
    /// content its reader may no longer see later, when nothing would check
    /// that before sending it again. A resend then learns only that the call
    /// replied. A refusal has no such content and is held as usual.
    pub(crate) fn never_hold_success(&self, principal: String, key: String) {
        if let Some(entry) = self.lock().entries.get_mut(&(principal, key)) {
            entry.success_unheld = true;
        }
    }

    /// Don't hold a reply that was withheld because its permission ended. The
    /// call may not have settled yet, so a later settlement drops it as well.
    /// The kept grant still answers a repeat of the call.
    pub(crate) fn withhold_ability_reply(&self, principal: String, key: String) {
        let mut inner = self.lock();
        let key = (principal, key);
        if let Some(entry) = inner.entries.get_mut(&key) {
            entry.ability_withheld = true;
            let held = std::mem::take(&mut entry.reply_bytes);
            if let Some(reply) = entry.reply.as_mut() {
                reply.withhold_ability();
                entry.reply_bytes = reply.0.frame.body.len();
            }
            inner.cached_bytes = inner.cached_bytes - held + inner.entries[&key].reply_bytes;
        }
    }

    /// The operator's records under the cerebellum data home, beside the audit
    /// journal so they share its backup enrolment.
    pub fn open_durable(now_ms: u64) -> Self {
        let events = Arc::new(crate::event_publish::Publisher::production());
        match cerebellum_core::journal::journal_data_path(CALL_RECORD_FILE) {
            Ok(path) => Self::open_with_events(
                Box::new(FilesystemCallRecordStorage::new(path)),
                now_ms,
                events,
            ),
            Err(error) => Self::broken(CallRecordError::Unreadable(format!("{error:?}")), events),
        }
    }

    /// Records that start empty and are discarded with the process.
    pub fn in_memory() -> Self {
        Self::open(Box::new(InMemoryCallRecordStorage::new()), 0)
    }

    pub(crate) fn opened_without_error(&self) -> bool {
        !self.broken.load(Ordering::Acquire)
    }

    fn broken(error: CallRecordError, events: Arc<crate::event_publish::Publisher>) -> Self {
        Self {
            display: std::sync::OnceLock::new(),
            events,
            storage: Box::new(InMemoryCallRecordStorage::new()),
            inner: Mutex::new(Inner {
                broken: Some(error),
                recovery: None,
                retry_after: None,
                retention_start_ms: 0,
                file_version: ORDINARY_CALL_RECORD_VERSION,
                appended_since_compaction: 0,
                entries: HashMap::new(),
                cached: VecDeque::new(),
                cached_bytes: 0,
                incarnation: late::incarnation(),
                late_heads: HashMap::new(),
                handoffs: HashMap::new(),
                ended_scopes: Default::default(),
            }),
            latch: Default::default(),
            broken: AtomicBool::new(true),
        }
    }

    /// Open over `storage`, reconciling what a previous process left.
    ///
    /// A record still `started` belonged to a process that stopped before the
    /// call replied; it becomes `unknown`. The age limit for records left by
    /// that process runs from this start, so time offline does not use it up.
    /// If anything changed the file is rewritten at once, so the reconciled
    /// state is what the next start reads too.
    ///
    /// Apart from truncating a torn tail, files with headers 1 or 2 stay
    /// unchanged until a record is written.
    /// If there is no header, write an ordinary version 2 header now so the
    /// first keyed call appends rather than creating the journal.
    /// Ordinary writes keep version 2 (migrating v1 as before), which builds
    /// with version 2 readers can still read. Present requires reader 3 and
    /// capture requires reader 4. Saving that minimum reader in the format
    /// floor makes staging reject an incompatible rollback build, and the file
    /// header lets an older reader refuse before decoding unfamiliar state.
    /// Starting or polling must not prevent returning to a compatible build.
    /// A crashed record can be reconciled in memory again on the next start
    /// without rewriting the file.
    pub fn open(storage: Box<dyn CallRecordStorage>, now_ms: u64) -> Self {
        Self::open_with_events(storage, now_ms, Arc::default())
    }

    fn open_with_events(
        storage: Box<dyn CallRecordStorage>,
        now_ms: u64,
        events: Arc<crate::event_publish::Publisher>,
    ) -> Self {
        let loaded = recovery::read_complete(storage.as_ref());
        let opened = loaded.and_then(|loaded| match loaded {
            Some((version, records)) => Ok((records, true, version)),
            None => {
                let version = ORDINARY_CALL_RECORD_VERSION;
                storage.replace(&header(version), version)?;
                Ok((Vec::new(), false, version))
            }
        });
        let (records, existed, file_version) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                let mut broken = Self::broken(error, events);
                broken.storage = storage;
                return broken;
            }
        };
        let mut inner = Inner {
            broken: None,
            recovery: None,
            retry_after: None,
            retention_start_ms: now_ms,
            file_version,
            appended_since_compaction: 0,
            entries: HashMap::new(),
            cached: VecDeque::new(),
            cached_bytes: 0,
            incarnation: late::incarnation(),
            late_heads: HashMap::new(),
            handoffs: HashMap::new(),
            ended_scopes: Default::default(),
        };
        let line_count = records.len();
        let mut reconciled = false;
        for mut record in records {
            if record.state == CallState::Started {
                record.state = CallState::Unknown;
                reconciled = true;
            }
            let key = (record.principal.clone(), record.call_key.clone());
            inner.entries.insert(key, Entry::from_disk(record));
        }
        let records = Self {
            display: std::sync::OnceLock::new(),
            events,
            storage,
            inner: Mutex::new(inner),
            latch: Default::default(),
            broken: AtomicBool::new(false),
        };
        {
            let mut inner = records.lock();
            // Resolve pending handoffs only after selecting the last journal
            // row for each call key. An older pending row may be followed by
            // a saved result or acknowledgement that must not be overwritten.
            let ready = late::reconcile(&mut inner, now_ms);
            reconciled |= !ready.is_empty();
            if let Err(error) = records.bound_late(&mut inner, now_ms) {
                inner.broken = Some(error);
            }
            let dropped = Self::apply_retention(&mut inner, now_ms, None);
            if existed
                && file_version >= HANDOFF_CALL_RECORD_VERSION
                && (reconciled || dropped || line_count != inner.entries.len())
            {
                if let Err(error) = records.compact(&mut inner, file_version) {
                    inner.broken = Some(error);
                }
                if inner.broken.is_none() {
                    for key in ready {
                        if let Some(result) = inner
                            .entries
                            .get(&key)
                            .and_then(|entry| late::settled_result(&entry.record))
                        {
                            records.publish_late_notice(
                                &inner,
                                &key,
                                crate::event_publish::late_result_outcome(&result, false),
                            );
                        }
                    }
                }
            }
            records
                .broken
                .store(inner.broken.is_some(), Ordering::Relaxed);
        }
        records
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Drop settled records past retention, then the oldest settled ones past
    /// the count bound. Returns whether anything was dropped. `keep` names a
    /// record being written right now, which its writer still has to install.
    fn apply_retention(inner: &mut Inner, now_ms: u64, keep: Option<&Key>) -> bool {
        let before = inner.entries.len();
        let horizon = now_ms.saturating_sub(RETENTION.as_millis() as u64);
        let started = inner.retention_start_ms;
        inner.entries.retain(|key, entry| {
            Some(key) == keep
                || entry.record.state == CallState::Started
                || late::unacked(&entry.record)
                || entry.record.last_written_ms().max(started) >= horizon
        });
        if inner.entries.len() > MAX_RECORDS {
            let mut settled: Vec<(u64, Key)> = inner
                .entries
                .iter()
                .filter(|(key, entry)| {
                    Some(*key) != keep
                        && entry.record.state != CallState::Started
                        && !late::unacked(&entry.record)
                })
                .map(|(key, entry)| (entry.record.last_written_ms(), key.clone()))
                .collect();
            settled.sort();
            let excess = inner.entries.len() - MAX_RECORDS;
            for (_, key) in settled.into_iter().take(excess) {
                inner.entries.remove(&key);
            }
        }
        let dropped = inner.entries.len() != before;
        if dropped {
            let entries = &inner.entries;
            inner.cached.retain(|key| entries.contains_key(key));
            inner.cached_bytes = entries.values().map(|entry| entry.reply_bytes).sum();
        }
        late::retire_ended_scopes(inner);
        dropped
    }

    fn check_journal_write(
        &self,
        inner: &mut Inner,
        result: Result<(), CallRecordError>,
        incoming: Option<&CallRecord>,
    ) -> Result<(), CallRecordError> {
        result.inspect_err(|error| {
            // Raising the floor happens before touching the journal. A journal
            // write failure, by contrast, can leave a partial row on disk.
            if !matches!(error, CallRecordError::FormatFloorFailed(_)) {
                inner.broken = Some(error.clone());
                inner.recovery = Some(recovery::Recovery::new(inner, incoming));
                self.broken.store(true, Ordering::Relaxed);
            }
        })
    }

    /// Rewrite the file as one line per kept record.
    fn compact(&self, inner: &mut Inner, version: u64) -> Result<(), CallRecordError> {
        self.compact_with(inner, version, None)
    }

    /// [`Self::compact`] with `incoming` standing in for its key's entry.
    ///
    /// Writers append a record before installing it in `inner.entries`, so a
    /// compaction triggered by that append would otherwise rewrite the file
    /// from the previous state and erase the row that was just synced: a
    /// fresh admission would vanish and a retry after a crash could run the
    /// call a second time.
    fn compact_with(
        &self,
        inner: &mut Inner,
        version: u64,
        incoming: Option<&CallRecord>,
    ) -> Result<(), CallRecordError> {
        let mut bytes = header(version);
        let replaced =
            |key: &Key| incoming.is_some_and(|r| r.principal == key.0 && r.call_key == key.1);
        let mut records: Vec<&CallRecord> = inner
            .entries
            .iter()
            .filter(|(key, _)| !replaced(key))
            .map(|(_, entry)| &entry.record)
            .chain(incoming)
            .collect();
        records.sort_by(|left, right| {
            (left.started_at_ms, &left.principal, &left.call_key).cmp(&(
                right.started_at_ms,
                &right.principal,
                &right.call_key,
            ))
        });
        for record in records {
            bytes.extend(line(record)?);
        }
        self.check_journal_write(inner, self.storage.replace(&bytes, version), incoming)?;
        inner.file_version = version;
        inner.appended_since_compaction = 0;
        Ok(())
    }

    fn write(
        &self,
        inner: &mut Inner,
        record: &CallRecord,
        now_ms: u64,
    ) -> Result<(), CallRecordError> {
        if let Some(error) = &inner.broken {
            return Err(error.clone());
        }
        let version = inner.file_version.max(record.required_version());
        // Upgrade only for fields the incoming record needs. An unnecessary
        // version 3 header would record minimum reader 3 in the format floor,
        // making staging reject an otherwise compatible version 2 build just
        // because the relay puts a call key on every tool request.
        if inner.file_version < version {
            self.compact(inner, version)?;
        }
        let bytes = line(record)?;
        self.check_journal_write(inner, self.storage.append(&bytes, version), Some(record))?;
        inner.appended_since_compaction += 1;
        if inner.appended_since_compaction >= MAX_RECORDS {
            let key: Key = (record.principal.clone(), record.call_key.clone());
            Self::apply_retention(inner, now_ms, Some(&key));
            self.compact_with(inner, version, Some(record))?;
        }
        Ok(())
    }

    /// Drop a held reply that has outlived the cache's age bound.
    fn expire_reply(inner: &mut Inner, key: &Key) {
        let Some(entry) = inner.entries.get_mut(key) else {
            return;
        };
        if entry
            .cached_at
            .is_some_and(|cached_at| cached_at.elapsed() > CACHE_MAX_AGE)
        {
            entry.reply = None;
            entry.cached_at = None;
            inner.cached_bytes -= std::mem::take(&mut entry.reply_bytes);
        }
    }

    fn trim_reply_cache(inner: &mut Inner) {
        while inner.cached.len() > CACHE_MAX_REPLIES || inner.cached_bytes > CACHE_MAX_BYTES {
            let Some(oldest) = inner.cached.pop_front() else {
                break;
            };
            if let Some(entry) = inner.entries.get_mut(&oldest) {
                entry.reply = None;
                entry.mail_unheld_success = false;
                entry.cached_at = None;
                let freed = std::mem::take(&mut entry.reply_bytes);
                inner.cached_bytes -= freed;
            }
        }
    }

    /// Decide what to do with a call carrying `call_key` from `principal`.
    ///
    /// For a key not seen before, the `started` record is synced to disk
    /// before this returns [`Begin::Execute`].
    pub fn begin(
        &self,
        principal: &str,
        call_key: &str,
        conversation_key: &str,
        now_ms: u64,
    ) -> Begin {
        self.begin_scoped(principal, call_key, conversation_key, None, now_ms)
    }

    /// [`Self::begin`] for a call whose route carries a daemon scope stamp:
    /// a new record stores `scope`. A key already recorded is answered from
    /// its record exactly as [`Self::begin`] answers it.
    pub fn begin_scoped(
        &self,
        principal: &str,
        call_key: &str,
        conversation_key: &str,
        scope: Option<ScopeIdentity>,
        now_ms: u64,
    ) -> Begin {
        self.begin_attributed(
            principal,
            call_key,
            conversation_key,
            scope,
            CallOriginRecord::Absent,
            now_ms,
        )
    }

    /// [`Self::begin_scoped`] for a call that names the caller behind it: a
    /// new record stores `origin`. The origin takes no part in finding the
    /// record, so a key already recorded is answered exactly as
    /// [`Self::begin_scoped`] answers it, whatever origin either call named.
    pub fn begin_attributed(
        &self,
        principal: &str,
        call_key: &str,
        conversation_key: &str,
        scope: Option<ScopeIdentity>,
        origin: CallOriginRecord,
        now_ms: u64,
    ) -> Begin {
        self.begin_tool(
            principal,
            call_key,
            conversation_key,
            CallScope::Recorded(scope),
            origin,
            now_ms,
            None,
        )
    }

    /// Wire calls supply the tool and attested agent used to authorize a replay.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_tool(
        &self,
        principal: &str,
        call_key: &str,
        conversation_key: &str,
        scope: CallScope,
        origin: CallOriginRecord,
        now_ms: u64,
        replay_tool: Option<ReplayTool>,
    ) -> Begin {
        let (scope, runner_head) = match scope {
            CallScope::Recorded(scope) => (scope, false),
            CallScope::RunnerHead(scope) => (Some(scope), true),
        };
        let mut inner = self.lock();
        if let Err(error) = self.try_recover(&mut inner, now_ms) {
            return Begin::Unavailable(error);
        }
        let key: Key = (principal.to_string(), call_key.to_string());
        Self::expire_reply(&mut inner, &key);
        if let Some(entry) = inner.entries.get(&key) {
            // A runner head sees keys in its own stamped scope only. Treat
            // another scope's key as unknown before inspecting its caller.
            if runner_head && entry.record.scope != scope {
                return Begin::ScopeMismatch;
            }
            // Carriers can act for multiple agents and conversations under
            // one principal. A key is not proof of the caller's authority.
            // If neither bind attests an agent, use the principal as the
            // caller's identity. Ability replay still needs an attested agent
            // so the dispatcher can check that agent's current ability grant.
            let matches_caller = match (&entry.replay_tool, &replay_tool) {
                (Some(original), Some(caller)) => {
                    entry.record.scope == scope
                        && entry.conversation_key == conversation_key
                        && original.name == caller.name
                        && original.agent == caller.agent
                        && entry.reply.as_ref().is_none_or(|reply| {
                            caller.name.is_some()
                                && reply.action().is_some()
                                && (!caller.runs_under_grant() || caller.agent.is_some())
                        })
                }
                // A reopened record can report that no body is retained, but
                // a record lacking the wire caller's identity cannot replay.
                (None, Some(_)) => entry.record.scope == scope && entry.reply.is_none(),
                (Some(_), None) => false,
                (None, None) => true,
            };
            if !matches_caller {
                return Begin::ReplayRefused;
            }
            if let Some(mail) = entry.mail_admission.get() {
                let replay = entry.reply.is_some()
                    || (entry.mail_unheld_success && mail.safe_reply().is_some());
                if entry.record.settled_at_ms.is_some() && replay {
                    if let Some(tool) = &entry.replay_tool {
                        return Begin::MailReplay(Box::new(MailReplay {
                            mail: mail.clone(),
                            action: tool.action.clone(),
                            outcome: entry.record.outcome.clone(),
                            kept: entry.ability_grant.clone(),
                            policy: entry.mail_reply_policy.clone().unwrap_or_default(),
                            found_at: tokio::time::Instant::now(),
                        }));
                    }
                }
            }
            return match entry.record.state {
                CallState::Started | CallState::Asked if entry.record.settled_at_ms.is_none() => {
                    Begin::InFlight
                }
                CallState::Unknown if entry.reply.is_none() => Begin::OutcomeUnknown,
                CallState::Started
                | CallState::Replied
                | CallState::Refused
                | CallState::Asked
                | CallState::Unknown => match &entry.reply {
                    Some(reply)
                        if entry.mail_admission.get().is_none()
                            && replay_tool
                                .as_ref()
                                .is_some_and(ReplayTool::runs_under_grant) =>
                    {
                        Begin::AbilityReplay(reply.clone(), entry.ability_grant.clone())
                    }
                    Some(reply) if entry.mail_admission.get().is_none() => {
                        Begin::Replay(reply.clone())
                    }
                    _ => Begin::NotRetained {
                        outcome: entry.record.outcome.clone(),
                    },
                },
            };
        }
        let record = CallRecord {
            principal: principal.to_string(),
            call_key: call_key.to_string(),
            scope,
            state: CallState::Started,
            outcome: None,
            refusal_reason: None,
            effect_status: None,
            posts_returned: None,
            origin,
            started_at_ms: now_ms,
            settled_at_ms: None,
            handoff: None,
        };
        if let Err(error) = self.write(&mut inner, &record, now_ms) {
            return Begin::Unavailable(error);
        }
        let entry = Entry {
            replay_tool,
            ability_grant: None,
            mail_admission: MailAdmission::default(),
            mail_reply_policy: None,
            mail_unheld_success: false,
            success_unheld: false,
            ability_withheld: false,
            browser_resume: None,
            browser_hold: None,
            resumed_result: false,
            consent_ended: false,
            held_dispatched: false,
            record,
            conversation_key: conversation_key.to_string(),
            ask_id: None,
            reply: None,
            reply_bytes: 0,
            cached_at: None,
            late_seq: None,
        };
        let started = std::sync::Arc::new(entry.snapshot());
        let mail_admission = Arc::clone(&entry.mail_admission);
        inner.entries.insert(key.clone(), entry);
        Begin::Execute(CallTicket {
            key,
            started,
            mail_admission,
        })
    }

    /// Record the call's reply. The handler waits for this write before sending
    /// the frame only within its settlement budget; a late write preserves the
    /// same terminal reply while a retry may still find the call in flight.
    ///
    /// A failed journal write stops keyed admissions until the file is checked.
    /// If only `started` reached disk, a restart reads the key as `unknown`.
    pub fn settle(&self, ticket: CallTicket, settlement: Settlement, now_ms: u64) {
        let written = self.settle_with_write(&ticket, settlement, now_ms);
        if let Some(mail) = ticket.mail_admission.get() {
            mail.command_record_finished(written.is_some_and(|write| write.is_ok()));
        }
    }

    fn settle_with_write(
        &self,
        ticket: &CallTicket,
        mut settlement: Settlement,
        now_ms: u64,
    ) -> Option<Result<(), CallRecordError>> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let entry = inner.entries.get_mut(&ticket.key)?;
        if entry.resumed_result || !Arc::ptr_eq(&entry.mail_admission, &ticket.mail_admission) {
            return None;
        }
        if let Some(result) = late::settled_result(&entry.record) {
            // A fast resume may settle before the initial held reply is cached.
            // Preserve that ending instead of caching an already-obsolete hold.
            settlement.state = entry.record.state;
            settlement.outcome = entry.record.outcome.clone();
            settlement.refusal_reason = entry.record.refusal_reason.clone();
            if let Some(reply) = settlement.reply.as_mut() {
                reply.replace_result(&result, settlement.outcome.clone());
            }
        } else if let Some((state, outcome)) = entry
            .record
            .handoff
            .as_ref()
            .and_then(HeldHandoff::pending_call)
        {
            // A durable hold takes precedence over the first reply's outcome:
            // that frame can acknowledge the hold before the action is settled.
            settlement.state = state;
            settlement.outcome = Some(outcome.into());
            settlement.refusal_reason = None;
            settlement.ask_id = entry
                .record
                .handoff
                .as_ref()
                .and_then(|held| held.consent.clone());
        }
        // Every refusal and every error names an outcome.
        let unheld_success = entry.success_unheld && settlement.outcome.is_none();
        let safe = entry
            .mail_admission
            .get()
            .and_then(RecordedMail::safe_reply);
        if let (Some(safe), Some(reply)) = (&safe, settlement.reply.as_mut()) {
            *reply = CachedReply::for_mail(
                Frame {
                    header: reply.0.frame.header,
                    body: Vec::new(),
                },
                safe,
                settlement.outcome.clone(),
            );
        } else if unheld_success {
            settlement.reply = None;
            entry.mail_unheld_success = entry.mail_admission.get().is_some();
        }
        // A read leaves no evidence of having acted, which counts as "unknown"
        // otherwise. Once its reply is no longer held, a resend would hear that
        // the call may never have run. But it did run and reply.
        let answered_notice = settlement.state == CallState::Unknown
            && entry
                .replay_tool
                .as_ref()
                .is_some_and(ReplayTool::is_mail_notice);
        if unheld_success || answered_notice {
            settlement.state = CallState::Replied;
            settlement.refusal_reason = None;
        }
        entry.record.state = settlement.state;
        entry.record.outcome = settlement.outcome;
        entry.record.refusal_reason = settlement.refusal_reason;
        entry.record.effect_status = settlement.effect_status;
        entry.record.posts_returned = settlement.posts_returned;
        entry.record.settled_at_ms = Some(now_ms);
        entry.ask_id = settlement.ask_id;
        if !entry
            .record
            .handoff
            .as_ref()
            .is_some_and(|held| held.is_consent() && matches!(held.phase, late::Phase::Pending))
        {
            entry.clear_browser_request();
        }
        let record = entry.record.clone();
        let written = self.write(inner, &record, now_ms);
        if inner.entries[&ticket.key].ability_withheld {
            if let Some(reply) = settlement.reply.as_mut() {
                reply.withhold_ability();
            }
        }
        if let Some(mut reply) = settlement
            .reply
            .filter(|reply| reply.0.frame.body.len() <= CACHE_MAX_REPLY_BYTES)
        {
            let size = reply.0.frame.body.len();
            if let Some(entry) = inner.entries.get_mut(&ticket.key) {
                let retained = Arc::make_mut(&mut reply.0);
                retained.action = entry.replay_tool.as_ref().map(|tool| tool.action.clone());
                retained.outcome = entry.record.outcome.clone();
                entry.reply = Some(reply);
                entry.reply_bytes = size;
                entry.cached_at = Some(Instant::now());
                inner.cached_bytes += size;
                inner.cached.push_back(ticket.key.clone());
            }
            Self::trim_reply_cache(inner);
        }
        Some(written)
    }

    /// Record that the call ended without a reply: its route closed first.
    /// It may have acted, so it answers as `unknown` unless a durable handoff
    /// already records its status.
    pub fn settle_unknown(&self, ticket: CallTicket, now_ms: u64) {
        let written = self.settle_unknown_with_write(&ticket, now_ms);
        if let Some(mail) = ticket.mail_admission.get() {
            mail.command_record_finished(written.is_some_and(|write| write.is_ok()));
        }
    }

    fn settle_unknown_with_write(
        &self,
        ticket: &CallTicket,
        now_ms: u64,
    ) -> Option<Result<(), CallRecordError>> {
        let mut inner = self.lock();
        let entry = inner.entries.get_mut(&ticket.key)?;
        if !Arc::ptr_eq(&entry.mail_admission, &ticket.mail_admission) {
            return None;
        }
        entry.clear_browser_request();
        if entry.record.handoff.is_some() {
            return None;
        }
        entry.record.state = CallState::Unknown;
        entry.record.settled_at_ms = Some(now_ms);
        let record = entry.record.clone();
        Some(self.write(&mut inner, &record, now_ms))
    }

    /// Look a key up for `tool.withdraw` from `principal`.
    pub fn lookup(&self, principal: &str, call_key: &str) -> Lookup {
        let mut inner = self.lock();
        if let Some(error) = inner.broken.clone() {
            return Lookup::Unavailable(error);
        }
        let key: Key = (principal.to_string(), call_key.to_string());
        Self::expire_reply(&mut inner, &key);
        if let Some(entry) = inner.entries.get(&key) {
            return Lookup::Own(entry.snapshot());
        }
        // A scope's owner withdrawing a call it did not raise names the
        // carrier and comes through [`Self::lookup_exact`] instead; here only
        // the principal that raised the call finds it.
        if inner
            .entries
            .keys()
            .any(|(_, recorded_key)| recorded_key == call_key)
        {
            return Lookup::OtherPrincipal;
        }
        Lookup::Unknown
    }

    /// The reply body kept for a repeat of the call.
    #[cfg(test)]
    pub(crate) fn kept_body_for_test(&self, principal: &str, call_key: &str) -> Option<Vec<u8>> {
        let inner = self.lock();
        let entry = inner.entries.get(&(principal.into(), call_key.into()))?;
        entry.reply.as_ref().map(|reply| reply.0.frame.body.clone())
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn mutate_retained_picture_text_for_test(
        &self,
        principal: &str,
        call_key: &str,
        mutate: impl FnOnce(&mut Frame, &mut usize),
    ) {
        let mut inner = self.lock();
        let entry = inner
            .entries
            .get_mut(&(principal.into(), call_key.into()))
            .expect("settled keyed read");
        let reply = entry.reply.as_mut().expect("retained reply");
        let retained = Arc::make_mut(&mut reply.0);
        let len = retained
            .picture_text_original_len
            .as_mut()
            .expect("settled picture text length");
        let frame = &mut retained.frame;
        mutate(frame, len);
        let size = frame.body.len();
        frame.header.len = size.try_into().unwrap();
        let previous = std::mem::replace(&mut entry.reply_bytes, size);
        inner.cached_bytes = inner.cached_bytes - previous + size;
    }

    /// The call `call_key` raised by exactly `carrier`, for a scope owner's
    /// withdraw: [`Lookup::Own`] with the carrier's record, or
    /// [`Lookup::Unknown`]. Never matched by key alone, so a key another
    /// principal also used can never answer for the carrier's call.
    pub fn lookup_exact(&self, carrier: &str, call_key: &str) -> Lookup {
        let mut inner = self.lock();
        if let Some(error) = inner.broken.clone() {
            return Lookup::Unavailable(error);
        }
        let key: Key = (carrier.to_string(), call_key.to_string());
        Self::expire_reply(&mut inner, &key);
        match inner.entries.get(&key) {
            Some(entry) => Lookup::Own(entry.snapshot()),
            None => Lookup::Unknown,
        }
    }

    /// How many calls are recorded.
    pub fn record_count(&self) -> usize {
        self.lock().entries.len()
    }

    /// Drop every held reply of a conversation whose last route closed. The
    /// durable facts stay, so later answers say the body is not retained.
    pub fn end_conversation(&self, conversation_key: &str) {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let mut freed = 0;
        for entry in inner.entries.values_mut() {
            if entry.conversation_key == conversation_key {
                entry.clear_browser_request();
            }
            if entry.conversation_key == conversation_key && entry.reply.is_some() {
                entry.reply = None;
                entry.cached_at = None;
                freed += std::mem::take(&mut entry.reply_bytes);
            }
        }
        inner.cached_bytes -= freed;
        let entries = &inner.entries;
        inner
            .cached
            .retain(|key| entries.get(key).is_some_and(|entry| entry.reply.is_some()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use subc_protocol::{Flags, Priority, PROTOCOL_VERSION};

    fn reply(body: Value) -> Frame {
        Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::Response,
            Flags::new(false, Priority::Interactive, false),
            1,
            1,
            7,
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap()
    }

    /// A call whose dispatch was committed.
    fn ran() -> DispatchEvidence {
        DispatchEvidence {
            committed: true,
            commit_point: true,
            ..DispatchEvidence::default()
        }
    }

    fn executed(begin: Begin) -> CallTicket {
        match begin {
            Begin::Execute(ticket) => ticket,
            other => panic!("expected to execute, got {other:?}"),
        }
    }

    fn assert_cache_body_size(bytes: usize, retained: bool) {
        let records = CallRecords::in_memory();
        let key = "cache-boundary";
        let ticket = executed(records.begin("direct", key, "c", 1));
        // The resend cache has a separate bound from the tool-result encoder.
        let mut frame = reply(json!({"outcome":"completed"}));
        frame.body.resize(bytes, b' ');
        frame.header.len = bytes.try_into().unwrap();
        records.settle(ticket, Settlement::from_reply(&frame, ran()), 2);
        let Lookup::Own(snapshot) = records.lookup("direct", key) else {
            panic!("expected a settled record");
        };
        assert_eq!(snapshot.state, CallState::Replied);
        assert_eq!(withdraw_answer(&snapshot)["result_retained"], retained);
        assert_eq!(snapshot.reply.is_some(), retained);
        if let Some(reply) = snapshot.reply {
            assert!(reply.readdressed(frame.header.ver, 1, 1, 8).body == frame.body);
        }
    }

    #[test]
    fn cache_body_size_at_the_limit_is_retained() {
        assert_cache_body_size(4_194_304, true);
    }

    #[test]
    fn cache_body_size_one_byte_over_the_limit_is_not_retained() {
        assert_cache_body_size(4_194_305, false);
    }

    #[derive(Clone, Default)]
    struct PartialAppendStorage {
        storage: InMemoryCallRecordStorage,
        fail_next: Arc<std::sync::atomic::AtomicBool>,
        write_full_row: Arc<AtomicBool>,
        fail_load: Arc<AtomicBool>,
    }

    impl CallRecordStorage for PartialAppendStorage {
        fn load(&self) -> Result<Option<Vec<u8>>, CallRecordError> {
            if self.fail_load.load(Ordering::SeqCst) {
                return Err(CallRecordError::Unreadable("not readable yet".into()));
            }
            self.storage.load()
        }

        fn append(&self, bytes: &[u8], version: u64) -> Result<(), CallRecordError> {
            if self.fail_next.swap(false, Ordering::SeqCst) {
                let len = if self.write_full_row.load(Ordering::SeqCst) {
                    bytes.len()
                } else {
                    bytes.len() / 2
                };
                self.storage.append(&bytes[..len], version)?;
                Err(CallRecordError::WriteFailed("partial append".into()))
            } else {
                self.storage.append(bytes, version)
            }
        }

        fn replace(&self, bytes: &[u8], version: u64) -> Result<(), CallRecordError> {
            self.storage.replace(bytes, version)
        }
    }

    #[test]
    fn a_partial_admission_append_is_trimmed_after_the_next_successful_read() {
        let storage = PartialAppendStorage::default();
        let live = CallRecords::open(Box::new(storage.clone()), 1_000);
        let _earlier = executed(live.begin("direct", "earlier", "c", 1_000));
        storage.fail_next.store(true, Ordering::SeqCst);
        let error = CallRecordError::WriteFailed("partial append".into());
        assert!(matches!(
            live.begin("direct", "failed", "c", 1_001),
            Begin::Unavailable(ref actual) if *actual == error
        ));
        let torn = storage.storage.contents().unwrap();
        assert_ne!(torn.last(), Some(&b'\n'));

        assert!(live.file_unavailable());
        storage.fail_load.store(true, Ordering::SeqCst);
        assert!(matches!(
            live.begin("direct", "next", "c", 1_002),
            Begin::Unavailable(CallRecordError::Unreadable(_))
        ));
        storage.fail_load.store(false, Ordering::SeqCst);
        assert!(matches!(
            live.begin("direct", "next", "c", 1_003),
            Begin::Unavailable(CallRecordError::Unreadable(_))
        ));
        assert_eq!(storage.storage.contents().unwrap(), torn);
        live.lock().retry_after = Some(Instant::now());
        let _ticket = executed(live.begin("direct", "next", "c", 1_004));
        assert!(matches!(
            live.begin("direct", "earlier", "c", 1_005),
            Begin::InFlight
        ));
        assert!(!live.file_unavailable());
        drop(live);

        let reopened = CallRecords::open(Box::new(storage), 2_000);
        assert!(matches!(
            reopened.begin("direct", "next", "c", 2_001),
            Begin::OutcomeUnknown
        ));
        let _ticket = executed(reopened.begin("direct", "failed", "c", 2_002));
    }

    #[test]
    fn a_partial_settlement_is_trimmed_without_changing_live_calls() {
        let storage = PartialAppendStorage::default();
        let live = CallRecords::open(Box::new(storage.clone()), 1_000);
        let ticket = executed(live.begin("direct", "running", "c", 1_001));
        let _other = executed(live.begin("direct", "also-running", "c", 1_002));
        storage.fail_next.store(true, Ordering::SeqCst);
        live.settle(
            ticket,
            Settlement::from_reply(&reply(json!({"outcome":"ok"})), ran()),
            1_003,
        );
        let torn = storage.storage.contents().unwrap();
        assert_ne!(torn.last(), Some(&b'\n'));

        let _ticket = executed(live.begin("direct", "next", "c", 1_004));
        assert!(matches!(
            live.begin("direct", "running", "c", 1_005),
            Begin::Replay(_)
        ));
        assert!(matches!(
            live.begin("direct", "also-running", "c", 1_006),
            Begin::InFlight
        ));
        drop(live);

        let reopened = CallRecords::open(Box::new(storage), 2_000);
        assert!(matches!(
            reopened.begin("direct", "running", "c", 2_001),
            Begin::OutcomeUnknown
        ));
        assert!(matches!(
            reopened.begin("direct", "next", "c", 2_002),
            Begin::OutcomeUnknown
        ));
    }

    #[test]
    fn a_complete_admission_row_with_a_failed_sync_is_not_admitted_again() {
        let storage = PartialAppendStorage::default();
        let live = CallRecords::open(Box::new(storage.clone()), 1_000);
        let _other = executed(live.begin("direct", "already-running", "c", 1_001));
        storage.write_full_row.store(true, Ordering::SeqCst);
        storage.fail_next.store(true, Ordering::SeqCst);
        assert!(matches!(
            live.begin("direct", "uncertain", "c", 1_002),
            Begin::Unavailable(_)
        ));
        let complete = storage.storage.contents().unwrap();
        assert_eq!(complete.last(), Some(&b'\n'));
        assert!(matches!(
            live.begin("direct", "uncertain", "c", 1_003),
            Begin::OutcomeUnknown
        ));
        assert_eq!(storage.storage.contents().unwrap(), complete);
        assert!(matches!(
            live.begin("direct", "already-running", "c", 1_004),
            Begin::InFlight
        ));
    }

    #[test]
    fn recovery_interrupts_only_the_handoff_that_was_not_installed() {
        let storage = PartialAppendStorage::default();
        let live = CallRecords::open(Box::new(storage.clone()), 1_000);
        let scope = ScopeIdentity {
            owner: "reserved:prefrontal".into(),
            reference: "fixture-scope".into(),
            scope_epoch: 1,
        };
        let _first = executed(live.begin("direct", "held", "first", 1_001));
        live.hold_handoff(
            "direct",
            "held",
            "first",
            scope.clone(),
            "https://example.com",
            1_002,
        )
        .unwrap();
        let _second = executed(live.begin("direct", "uncertain", "second", 1_003));
        storage.write_full_row.store(true, Ordering::SeqCst);
        storage.fail_next.store(true, Ordering::SeqCst);
        assert!(live
            .hold_handoff(
                "direct",
                "uncertain",
                "second",
                scope,
                "https://example.com",
                1_004
            )
            .is_err());

        let _next = executed(live.begin("direct", "next", "third", 1_005));
        assert!(matches!(
            live.begin("direct", "held", "first", 1_006),
            Begin::InFlight
        ));
        assert!(
            matches!(live.begin("direct", "uncertain", "second", 1_007), Begin::NotRetained { outcome: Some(outcome) } if outcome == "handoff_interrupted")
        );
        let (_, rows) = parse_versioned(&storage.storage.contents().unwrap()).unwrap();
        let saved = rows
            .iter()
            .rev()
            .find(|row| row.call_key == "uncertain")
            .unwrap();
        assert_eq!(saved.outcome.as_deref(), Some("handoff_interrupted"));
    }

    #[test]
    fn the_key_bound_is_the_wire_crates_one_to_256_printable_non_space_ascii() {
        assert!(valid_call_key("a"));
        assert!(valid_call_key("pf:0193~x"));
        assert!(valid_call_key(&"k".repeat(256)));
        assert!(!valid_call_key(""));
        assert!(!valid_call_key(&"k".repeat(257)));
        assert!(!valid_call_key("pf:0193 x"), "space is outside the bound");
        assert!(!valid_call_key("tab\there"));
        assert!(!valid_call_key("é"));
        assert!(!valid_call_key("line\n"));
    }

    /// A process that died after writing `started` and before the reply: the
    /// file on disk is reopened, and the call reads as possibly run, never as
    /// unknown and never as runnable.
    #[test]
    fn a_started_record_left_by_a_crash_reads_as_outcome_unknown_after_reopening_from_disk() {
        let scratch = ScratchDirectory::new("crash");
        let directory = scratch.0.clone();
        let path = directory.join(CALL_RECORD_FILE);
        let storage = || {
            Box::new(FilesystemCallRecordStorage::new(&path).with_format_floor(
                cerebellum_core::format_floor::FormatFloor::at(directory.join("floor.json")),
            )) as Box<dyn CallRecordStorage>
        };

        let first = CallRecords::open(storage(), 1_000);
        let _ticket = executed(first.begin("reserved:prefrontal", "pf:1", "c", 1_000));
        drop(first);

        let reopened = CallRecords::open(storage(), 2_000);
        assert!(matches!(
            reopened.begin("reserved:prefrontal", "pf:1", "c", 2_000),
            Begin::OutcomeUnknown
        ));
        match reopened.lookup("reserved:prefrontal", "pf:1") {
            Lookup::Own(snapshot) => assert_eq!(
                withdraw_answer(&snapshot),
                json!({"answer": "already_started", "outcome": "unknown"})
            ),
            other => panic!("expected the call's own record, got {other:?}"),
        }
        let floor = fs::read_to_string(directory.join("floor.json")).unwrap();
        assert!(floor.contains("call-records"), "{floor}");
    }

    /// The append that reaches the compaction threshold may be a fresh
    /// admission. Compaction rewrites the file before `begin` installs the
    /// entry, so the rewrite must still carry the admission's `started` row.
    #[test]
    fn an_admission_that_triggers_compaction_survives_a_crash_as_outcome_unknown() {
        let storage = InMemoryCallRecordStorage::new();
        let first = CallRecords::open(Box::new(storage.clone()), 1_000);
        // The first write creates the file and does not count as an append.
        let _earlier = executed(first.begin("direct", "k:earlier", "c", 1_000));
        first.lock().appended_since_compaction = MAX_RECORDS - 1;
        let _ticket = executed(first.begin("direct", "k:at-threshold", "c", 1_001));
        assert_eq!(
            first.lock().appended_since_compaction,
            0,
            "the admission must have triggered compaction"
        );
        drop(first);

        let reopened = CallRecords::open(Box::new(storage), 2_000);
        assert!(matches!(
            reopened.begin("direct", "k:at-threshold", "c", 2_000),
            Begin::OutcomeUnknown
        ));
        assert!(matches!(
            reopened.begin("direct", "k:earlier", "c", 2_000),
            Begin::OutcomeUnknown
        ));
    }

    #[test]
    fn a_settled_call_answers_from_disk_after_a_restart_without_its_body() {
        let storage = InMemoryCallRecordStorage::new();
        let first = CallRecords::open(Box::new(storage.clone()), 1_000);
        let ticket = executed(first.begin("direct", "k", "c", 1_000));
        first.settle(
            ticket,
            Settlement::from_reply(
                &reply(json!({"outcome": "delivery_unconfirmed", "posts_returned": 2})),
                ran(),
            ),
            1_001,
        );
        drop(first);

        let reopened = CallRecords::open(Box::new(storage), 2_000);
        assert!(matches!(
            reopened.begin("direct", "k", "c", 2_000),
            Begin::NotRetained { outcome: Some(ref outcome) } if outcome == "delivery_unconfirmed"
        ));
        let Lookup::Own(snapshot) = reopened.lookup("direct", "k") else {
            panic!("the record survived the restart");
        };
        assert_eq!(
            withdraw_answer(&snapshot),
            json!({"answer": "completed", "outcome": "delivery_unconfirmed", "result_retained": false})
        );
    }

    /// A partly sent chord says how many posts returned. Which format its first
    /// reader asked for must not decide whether the record keeps that number.
    #[test]
    fn the_recorded_post_count_does_not_depend_on_the_reply_format() {
        let refusal = json!({
            "outcome": "dispatch_failed",
            "effect_status": "effect_indeterminate",
            "posts_returned": 2,
        });
        let records = CallRecords::in_memory();
        for (key, body) in [
            ("plain", refusal.clone()),
            (
                "content",
                json!({
                    "content": [{"type": "text", "text": "The keys were only partly sent."}],
                    "structuredContent": refusal,
                    "isError": true,
                    "errorCode": "dispatch_failed",
                }),
            ),
        ] {
            let ticket = executed(records.begin("direct", key, "c", 1));
            records.settle(ticket, Settlement::from_reply(&reply(body), ran()), 2);
            let inner = records.lock();
            let record = &inner.entries[&("direct".to_string(), key.to_string())].record;
            assert_eq!(record.posts_returned, Some(2), "{key}");
            assert_eq!(record.outcome.as_deref(), Some("dispatch_failed"), "{key}");
        }
    }

    #[test]
    fn a_held_reply_keeps_what_was_posted_until_its_body_is_replaced() {
        use crate::tool_result::Posted;
        let frame = reply(json!({"outcome": "delivery_unconfirmed"}));
        for posted in [None, Some(Posted::Keys), Some(Posted::Text)] {
            let records = CallRecords::in_memory();
            let ticket = executed(records.begin("direct", "k", "c", 1));
            let settlement = Settlement::from_reply(&frame, ran()).with_input_posted(posted);
            records.settle(ticket, settlement, 2);
            let Begin::Replay(mut held) = records.begin("direct", "k", "c", 3) else {
                panic!("the reply is held for a repeat");
            };
            assert_eq!(held.input_posted().get().copied(), posted);
            held.withhold_ability();
            assert_eq!(
                held.input_posted().get(),
                None,
                "another body was not about that input"
            );
        }
    }

    #[test]
    fn a_torn_last_line_does_not_corrupt_the_next_admission() {
        let storage = InMemoryCallRecordStorage::new();
        let first = CallRecords::open(Box::new(storage.clone()), 1_000);
        let ticket = executed(first.begin("direct", "earlier", "c", 1_000));
        first.settle(
            ticket,
            Settlement::from_reply(&reply(json!({"outcome": "delivery_unconfirmed"})), ran()),
            1_001,
        );
        drop(first);

        let complete = storage.contents().unwrap();
        assert!(complete.starts_with(&header(2)));
        let mut torn = complete.clone();
        torn.extend_from_slice(b"{\"principal\":\"dir\xff");
        storage.replace(&torn, 2).unwrap();

        let reopened = CallRecords::open(Box::new(storage.clone()), 2_000);
        let _unfinished = executed(reopened.begin("direct", "new", "c", 2_000));
        drop(reopened);

        let final_open = CallRecords::open(Box::new(storage.clone()), 3_000);
        assert!(matches!(
            final_open.lookup("direct", "earlier"),
            Lookup::Own(_)
        ));
        assert!(matches!(final_open.lookup("direct", "new"), Lookup::Own(_)));
        assert!(storage.contents().unwrap().starts_with(&header(2)));
    }

    #[test]
    fn a_newer_call_journal_version_is_refused() {
        let newer = InMemoryCallRecordStorage::new();
        let future_version = CALL_RECORD_VERSION + 1;
        let future_bytes = header(future_version);
        newer.replace(&future_bytes, future_version).unwrap();
        let records = CallRecords::open(Box::new(newer.clone()), 0);
        assert!(matches!(
            records.begin("direct", "k", "c", 0),
            Begin::Unavailable(CallRecordError::UnknownVersion(version)) if version == future_version
        ));
        assert_eq!(
            newer.contents().unwrap(),
            future_bytes,
            "a newer build's file was overwritten"
        );
    }

    /// A version 1 file as the previous build wrote it: one settled call and
    /// one a crash left `started`, which opening reconciles.
    const V1_FILE: &str = concat!(
        "{\"format\":\"call-records\",\"version\":1}\n",
        "{\"principal\":\"reserved:prefrontal-core\",\"call_key\":\"pf:v1\",",
        "\"scope\":null,\"state\":\"replied\",\"outcome\":\"ok\",",
        "\"refusal_reason\":null,\"effect_status\":null,\"posts_returned\":null,",
        "\"started_at_ms\":10,\"settled_at_ms\":20}\n",
        "{\"principal\":\"reserved:prefrontal-core\",\"call_key\":\"pf:v1-started\",",
        "\"scope\":null,\"state\":\"started\",\"outcome\":null,",
        "\"refusal_reason\":null,\"effect_status\":null,\"posts_returned\":null,",
        "\"started_at_ms\":15,\"settled_at_ms\":null}\n",
    );

    /// A fresh directory for one test, removed when the guard drops, which
    /// includes a test that fails part way: a cleanup line at the end of the
    /// test body never runs after a failed assertion, and the directory would
    /// stay behind in the temporary folder.
    struct ScratchDirectory(PathBuf);

    impl ScratchDirectory {
        fn new(name: &str) -> Self {
            let directory = std::env::temp_dir().join(format!(
                "cerebellum-call-records-{name}-{}-{}",
                std::process::id(),
                TEMPORARY_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&directory).unwrap();
            Self(directory)
        }
    }

    impl Drop for ScratchDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A v1 file on disk with its own format floor, in a fresh directory.
    fn v1_on_disk(name: &str) -> (ScratchDirectory, PathBuf, PathBuf) {
        let scratch = ScratchDirectory::new(name);
        let path = scratch.0.join(CALL_RECORD_FILE);
        fs::write(&path, V1_FILE).unwrap();
        let floor = scratch.0.join("floor.json");
        (scratch, path, floor)
    }

    fn open_on_disk(path: &Path, floor: &Path, now_ms: u64) -> CallRecords {
        CallRecords::open(
            Box::new(
                FilesystemCallRecordStorage::new(path)
                    .with_format_floor(cerebellum_core::format_floor::FormatFloor::at(floor)),
            ),
            now_ms,
        )
    }

    /// Starting this build over a version 1 file, and answering from it,
    /// writes nothing: the file keeps its bytes and the call-records floor is
    /// not raised, so the previous build can still be placed again.
    #[test]
    fn a_version_1_file_is_read_as_it_stands_while_no_call_is_recorded() {
        let (_scratch, path, floor) = v1_on_disk("v1-no-call");
        let records = open_on_disk(&path, &floor, 30);

        // Both records are read, the started one reconciled in memory.
        assert!(matches!(
            records.begin("reserved:prefrontal-core", "pf:v1", "c", 40),
            Begin::NotRetained { outcome } if outcome.as_deref() == Some("ok")
        ));
        assert!(matches!(
            records.begin("reserved:prefrontal-core", "pf:v1-started", "c", 40),
            Begin::OutcomeUnknown
        ));
        drop(records);

        assert_eq!(fs::read_to_string(&path).unwrap(), V1_FILE);
        assert!(
            !floor.exists(),
            "opening raised the floor: {}",
            fs::read_to_string(&floor).unwrap_or_default()
        );
    }

    #[test]
    fn a_version_2_file_is_not_upgraded_by_startup_or_a_late_pull() {
        let (_scratch, path, floor) = v1_on_disk("v2-no-call");
        let v2 = V1_FILE.replacen("\"version\":1", "\"version\":2", 1);
        fs::write(&path, &v2).unwrap();
        let records = open_on_disk(&path, &floor, 30);
        let reply = records
            .late_results(
                "reserved:prefrontal-core",
                &cortexkit_role_tool_provider::late_results::LateResultsRequest::new(),
                40,
            )
            .unwrap();
        assert!(reply.entries.is_empty());
        assert_eq!(fs::read_to_string(&path).unwrap(), v2);
        assert!(
            !floor.exists(),
            "a read-only start prevented rollback to version 2"
        );
    }

    /// Ordinary calls write no handoff fields, preserving the version 2
    /// encoding that builds with version 2 readers already understand.
    #[test]
    fn an_ordinary_call_moves_a_version_1_file_to_version_2() {
        let (_scratch, path, floor) = v1_on_disk("v1-one-call");
        let records = open_on_disk(&path, &floor, 30);
        let _ticket = executed(records.begin_attributed(
            "reserved:prefrontal",
            "pf:v2",
            "c",
            None,
            CallOriginRecord::OriginInvalid,
            40,
        ));
        drop(records);

        let written = fs::read_to_string(&path).unwrap();
        let mut lines = written.lines();
        assert_eq!(
            lines.next(),
            Some("{\"format\":\"call-records\",\"version\":2}"),
            "{written}"
        );
        let records: Vec<CallRecord> = lines
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let state_of = |key: &str| {
            records
                .iter()
                .rev()
                .find(|record| record.call_key == key)
                .map(|record| (record.state, record.origin.clone()))
        };
        assert_eq!(
            state_of("pf:v1"),
            Some((CallState::Replied, CallOriginRecord::Absent))
        );
        assert_eq!(
            state_of("pf:v1-started"),
            Some((CallState::Unknown, CallOriginRecord::Absent))
        );
        assert_eq!(
            state_of("pf:v2"),
            Some((CallState::Started, CallOriginRecord::OriginInvalid))
        );
        let floors = cerebellum_core::format_floor::read_floors(&floor).unwrap();
        assert_eq!(floors.get("call-records"), Some(&2));
    }

    #[test]
    fn a_keyed_non_handoff_call_keeps_a_version_2_file_and_floor() {
        let (_scratch, path, floor) = v1_on_disk("v2-ordinary-call");
        let v2 = V1_FILE.replacen("\"version\":1", "\"version\":2", 1);
        fs::write(&path, &v2).unwrap();
        let records = open_on_disk(&path, &floor, 30);
        let ticket = executed(records.begin_attributed(
            "reserved:prefrontal",
            "pf:ordinary",
            "c",
            None,
            CallOriginRecord::OriginInvalid,
            40,
        ));
        records.settle(
            ticket,
            Settlement::from_reply(&reply(json!({"outcome":"ok"})), ran()),
            50,
        );
        let written = fs::read_to_string(&path).unwrap();
        assert_eq!(
            written.lines().next(),
            Some("{\"format\":\"call-records\",\"version\":2}")
        );
        assert!(
            !written.contains("\"handoff\""),
            "an ordinary call acquired handoff fields"
        );
        assert_eq!(
            cerebellum_core::format_floor::read_floors(&floor)
                .unwrap()
                .get("call-records"),
            Some(&2)
        );
    }

    #[test]
    fn first_consent_hold_upgrades_the_file_and_floor_without_losing_old_calls() {
        let (_scratch, path, floor) = v1_on_disk("consent-reader");
        let records = open_on_disk(&path, &floor, 30);
        let scope = ScopeIdentity {
            owner: "reserved:prefrontal".into(),
            reference: "run".into(),
            scope_epoch: 1,
        };
        let _ticket =
            executed(records.begin_scoped("reserved:basal", "consent-key", "c", Some(scope), 40));
        assert_eq!(
            cerebellum_core::format_floor::read_floors(&floor)
                .unwrap()
                .get("call-records"),
            Some(&2)
        );
        records
            .hold_consent("reserved:basal", "consent-key", "ask", 50)
            .unwrap();
        assert_eq!(
            cerebellum_core::format_floor::read_floors(&floor)
                .unwrap()
                .get("call-records"),
            Some(&5)
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap().lines().next(),
            Some("{\"format\":\"call-records\",\"version\":5}")
        );
        drop(records);
        let reopened = open_on_disk(&path, &floor, 60);
        assert!(
            matches!(reopened.begin("reserved:prefrontal-core", "pf:v1", "c", 70), Begin::NotRetained { outcome } if outcome.as_deref() == Some("ok"))
        );
        let late = reopened
            .late_results(
                "reserved:basal",
                &cortexkit_role_tool_provider::late_results::LateResultsRequest::new(),
                70,
            )
            .unwrap();
        assert_eq!(late.entries[0].extra["detail"]["consent"], "withdrawn");
    }

    #[test]
    fn a_fresh_ordinary_call_starts_in_version_2() {
        let storage = InMemoryCallRecordStorage::new();
        let records = CallRecords::open(Box::new(storage.clone()), 0);
        let _ticket = executed(records.begin("reserved:prefrontal", "pf:ordinary", "c", 10));
        let written = String::from_utf8(storage.contents().unwrap()).unwrap();
        assert_eq!(
            written.lines().next(),
            Some("{\"format\":\"call-records\",\"version\":2}")
        );
    }

    #[test]
    fn a_fresh_store_writes_its_header_on_open_and_appends_the_first_call() {
        #[derive(Clone, Default)]
        struct RecordingStorage {
            file: InMemoryCallRecordStorage,
            writes: Arc<Mutex<Vec<(&'static str, u64)>>>,
        }

        impl CallRecordStorage for RecordingStorage {
            fn load(&self) -> Result<Option<Vec<u8>>, CallRecordError> {
                self.file.load()
            }

            fn append(&self, bytes: &[u8], version: u64) -> Result<(), CallRecordError> {
                self.writes.lock().unwrap().push(("append", version));
                self.file.append(bytes, version)
            }

            fn replace(&self, bytes: &[u8], version: u64) -> Result<(), CallRecordError> {
                self.writes.lock().unwrap().push(("replace", version));
                self.file.replace(bytes, version)
            }
        }

        let storage = RecordingStorage::default();
        let records = CallRecords::open(Box::new(storage.clone()), 0);
        assert_eq!(*storage.writes.lock().unwrap(), [("replace", 2)]);
        assert_eq!(
            storage.file.contents().as_deref(),
            Some(b"{\"format\":\"call-records\",\"version\":2}\n".as_slice())
        );
        let _ticket = executed(records.begin("reserved:prefrontal", "a", "c", 10));
        assert_eq!(
            *storage.writes.lock().unwrap(),
            [("replace", 2), ("append", 2)]
        );
    }

    #[test]
    fn an_empty_journal_does_not_activate_the_capture_format() {
        let storage = InMemoryCallRecordStorage::new();
        storage.replace(b"", 2).unwrap();
        let records = CallRecords::open(Box::new(storage.clone()), 0);
        assert_eq!(
            storage.contents().unwrap(),
            b"{\"format\":\"call-records\",\"version\":2}\n"
        );
        let _ticket = executed(records.begin("reserved:prefrontal", "pf:ordinary", "c", 10));
        let written = String::from_utf8(storage.contents().unwrap()).unwrap();
        assert_eq!(
            written.lines().next(),
            Some("{\"format\":\"call-records\",\"version\":2}")
        );
    }

    #[test]
    fn finished_records_get_their_retention_window_again_after_a_restart() {
        let storage = InMemoryCallRecordStorage::new();
        let first = CallRecords::open(Box::new(storage.clone()), 1_000);
        let ticket = executed(first.begin("direct", "k", "c", 1_000));
        first.settle(
            ticket,
            Settlement::from_reply(&reply(json!({"outcome": "ok"})), ran()),
            1_000,
        );
        drop(first);
        let later = 1_001 + RETENTION.as_millis() as u64;
        let reopened = CallRecords::open(Box::new(storage), later);
        assert!(matches!(reopened.lookup("direct", "k"), Lookup::Own(_)));
        let written_after_start = later + 100;
        let ticket = executed(reopened.begin("direct", "newer", "c", written_after_start));
        reopened.settle(
            ticket,
            Settlement::from_reply(&reply(json!({"outcome": "ok"})), ran()),
            written_after_start,
        );
        let ttl = RETENTION.as_millis() as u64;
        assert!(!CallRecords::apply_retention(
            &mut reopened.lock(),
            later + ttl,
            None
        ));
        assert!(CallRecords::apply_retention(
            &mut reopened.lock(),
            later + ttl + 1,
            None
        ));
        assert!(matches!(reopened.lookup("direct", "k"), Lookup::Unknown));
        assert!(matches!(reopened.lookup("direct", "newer"), Lookup::Own(_)));
    }

    #[test]
    fn replies_past_the_cache_bound_are_dropped_oldest_first() {
        let records = CallRecords::in_memory();
        for index in 0..=CACHE_MAX_REPLIES {
            let ticket = executed(records.begin("direct", &format!("k{index}"), "c", 1));
            records.settle(
                ticket,
                Settlement::from_reply(&reply(json!({"outcome": "ok"})), ran()),
                1,
            );
        }
        assert!(matches!(
            records.begin("direct", "k0", "c", 1),
            Begin::NotRetained { .. }
        ));
        assert!(matches!(
            records.begin("direct", &format!("k{CACHE_MAX_REPLIES}"), "c", 1),
            Begin::Replay(_)
        ));
        records.end_conversation("c");
        assert!(matches!(
            records.begin("direct", &format!("k{CACHE_MAX_REPLIES}"), "c", 1),
            Begin::NotRetained { .. }
        ));
    }

    #[test]
    fn reply_cache_byte_limit_remains_inclusive_without_a_picture_receipt() {
        for (size, retained) in [(4_194_304, true), (4_194_305, false)] {
            let records = CallRecords::in_memory();
            let ticket = executed(records.begin("direct", "key", "c", 1));
            let mut frame = reply(json!({"outcome": "ok"}));
            // Exercise the cache limit independently of the smaller tool-result limit.
            frame.body.resize(size, b' ');
            records.settle(ticket, Settlement::from_reply(&frame, ran()), 2);
            match records.begin("direct", "key", "c", 2) {
                Begin::Replay(reply) if retained => {
                    assert_eq!(reply.picture_text_original_len(), None);
                    assert_eq!(reply.0.frame.body.len(), size);
                    assert!(Arc::ptr_eq(&reply.0, &reply.clone().0));
                }
                Begin::NotRetained { .. } if !retained => {}
                _ => panic!("unexpected cache disposition for {size} bytes"),
            }
        }
    }

    #[test]
    fn only_code_shaped_values_are_recorded() {
        let settlement = Settlement::from_reply(
            &reply(json!({
                "outcome": "Typed secret text",
                "effect_status": "effect_indeterminate",
            })),
            ran(),
        );
        assert_eq!(settlement.outcome, None);
        assert_eq!(
            settlement.effect_status.as_deref(),
            Some("effect_indeterminate")
        );
    }

    fn last_written_call(storage: &InMemoryCallRecordStorage) -> CallRecord {
        parse_versioned(&storage.contents().unwrap())
            .unwrap()
            .1
            .pop()
            .unwrap()
    }

    #[test]
    fn writer_records_held_consent_even_when_the_reply_outcome_is_ok() {
        let storage = InMemoryCallRecordStorage::new();
        let calls = CallRecords::open(Box::new(storage.clone()), 1);
        let owner = "reserved:basal";
        let scope = ScopeIdentity {
            owner: owner.into(),
            reference: "scope".into(),
            scope_epoch: 1,
        };
        let ticket = executed(calls.begin_scoped(owner, "held", "chat", Some(scope), 2));
        calls.hold_consent(owner, "held", "ask-1", 3).unwrap();
        let frame = reply(json!({
            "structuredContent": {"outcome": "ok"},
            "held": {"reason": "consent", "detail": {"ask_id": "ask-1"}},
        }));
        let settlement = Settlement::from_reply(
            &frame,
            DispatchEvidence {
                commit_point: true,
                ..DispatchEvidence::default()
            },
        );
        calls.settle(ticket, settlement, 4);
        let pending = last_written_call(&storage);
        assert_eq!(pending.state, CallState::Asked);
        assert_eq!(pending.outcome.as_deref(), Some("consent_pending"));
        assert_eq!(pending.refusal_reason, None);
        assert!(matches!(
            pending.handoff.unwrap().phase,
            late::Phase::Pending
        ));

        calls
            .finish_consent("ask-1", ConsentEnding::Denied, 5)
            .unwrap();
        let denied = last_written_call(&storage);
        assert_eq!(denied.state, CallState::Asked);
        assert_eq!(denied.outcome.as_deref(), Some("denied"));
        assert_eq!(denied.refusal_reason, None);
    }

    #[test]
    fn writer_records_login_hold_then_its_late_result() {
        let storage = InMemoryCallRecordStorage::new();
        let calls = CallRecords::open(Box::new(storage.clone()), 1);
        let owner = "reserved:basal";
        let scope = ScopeIdentity {
            owner: owner.into(),
            reference: "scope".into(),
            scope_epoch: 1,
        };
        let ticket = executed(calls.begin_scoped(owner, "held", "chat", Some(scope.clone()), 2));
        calls
            .hold_handoff(owner, "held", "chat", scope, "https://example.com", 3)
            .unwrap();
        let frame = reply(json!({"outcome": "login_pending"}));
        calls.settle(ticket, Settlement::from_reply(&frame, ran()), 4);
        let pending = last_written_call(&storage);
        assert_eq!(pending.state, CallState::Started);
        assert_eq!(pending.outcome.as_deref(), Some("login_pending"));
        assert_eq!(pending.refusal_reason, None);
        assert!(matches!(
            pending.handoff.unwrap().phase,
            late::Phase::Pending
        ));
        assert!(matches!(
            calls.begin(owner, "held", "chat", 4),
            Begin::Replay(_)
        ));
        let Lookup::Own(snapshot) = calls.lookup(owner, "held") else {
            panic!("the caller's held reply must have a snapshot");
        };
        let original = snapshot.reply.expect("the held reply is retained");
        let resent = original.readdressed(frame.header.ver, 19, 3, 5);
        assert_eq!(
            (
                resent.header.channel,
                resent.header.epoch,
                resent.header.corr
            ),
            (19, 3, 5)
        );
        assert_eq!(resent.body, frame.body);
        assert_eq!(&original.0.frame, &frame);

        calls
            .finish_handoff(owner, "held", HandoffEnding::LoginObserved, 5)
            .unwrap();
        let final_record = last_written_call(&storage);
        assert_eq!(final_record.state, CallState::Replied);
        assert_eq!(final_record.outcome.as_deref(), Some("login_observed"));
        assert_eq!(final_record.refusal_reason, None);
        let Lookup::Own(snapshot) = calls.lookup(owner, "held") else {
            panic!("the caller's settled reply must have a snapshot");
        };
        let replacement = snapshot.reply.expect("the late reply is retained");
        assert_eq!(replacement.0.frame.header, frame.header);
        assert_eq!(replacement.result().unwrap()["outcome"], "login_observed");
        assert_eq!(&original.0.frame, &frame);
    }

    #[test]
    fn writer_records_consent_pending_and_never_uses_ok_as_a_refusal_reason() {
        let storage = InMemoryCallRecordStorage::new();
        let calls = CallRecords::open(Box::new(storage.clone()), 1);
        let owner = "reserved:basal";
        let evidence = DispatchEvidence {
            commit_point: true,
            ..DispatchEvidence::default()
        };
        for (outcome, detail, state, reason) in [
            (
                "consent_pending",
                json!({"ask_id": "ask-1"}),
                CallState::Asked,
                None,
            ),
            (
                "authorization_denied",
                json!({"detail":{"decision":"declined"}}),
                CallState::Refused,
                Some("denied"),
            ),
            ("ok", json!({}), CallState::Refused, Some("not_dispatched")),
        ] {
            let ticket = executed(calls.begin(owner, outcome, "chat", 2));
            let mut body = detail;
            body["outcome"] = json!(outcome);
            let frame = reply(json!({"structuredContent": body}));
            calls.settle(ticket, Settlement::from_reply(&frame, evidence), 3);
            let record = last_written_call(&storage);
            assert_eq!(record.state, state, "{outcome}");
            assert_eq!(record.outcome.as_deref(), Some(outcome));
            assert_eq!(record.refusal_reason.as_deref(), reason, "{outcome}");
            if outcome == "consent_pending" {
                let Lookup::Own(snapshot) = calls.lookup_exact(owner, outcome) else {
                    panic!("missing call")
                };
                assert_eq!(snapshot.ask_id.as_deref(), Some("ask-1"));
            }
        }
    }

    /// `refused` only with proof nothing was dispatched; anything ambiguous is
    /// unknown.
    #[test]
    fn a_call_is_refused_only_when_nothing_can_have_been_dispatched() {
        let refusal = || reply(json!({"outcome": "no_grant", "effect_status": "not_dispatched"}));
        let state = |evidence| Settlement::from_reply(&refusal(), evidence).state;
        let reached_plane = DispatchEvidence {
            commit_point: true,
            ..DispatchEvidence::default()
        };
        assert_eq!(state(reached_plane), CallState::Refused);
        assert_eq!(
            Settlement::from_reply(&refusal(), reached_plane)
                .refusal_reason
                .as_deref(),
            Some("no_grant")
        );
        // No commit point: the op could have acted without one.
        assert_eq!(state(DispatchEvidence::default()), CallState::Unknown);
        // A commit nobody could claim happened meanwhile.
        assert_eq!(
            state(DispatchEvidence {
                unattributed_commit: true,
                ..reached_plane
            }),
            CallState::Unknown
        );
        // Committed: it ran, whatever the reply's words.
        assert_eq!(state(ran()), CallState::Replied);
        let indeterminate = reply(
            json!({"outcome": "delivery_unconfirmed", "effect_status": "effect_indeterminate"}),
        );
        assert_eq!(
            Settlement::from_reply(&indeterminate, ran()).state,
            CallState::Unknown
        );
        let pending = reply(json!({"outcome": "consent_pending", "ask_id": "ask-1"}));
        let asked = Settlement::from_reply(&pending, reached_plane);
        assert_eq!(asked.state, CallState::Asked);
        assert_eq!(asked.ask_id.as_deref(), Some("ask-1"));
    }

    #[test]
    fn terminal_gate_and_witness_settlement_truth_table() {
        let unknown = reply(json!({
            "outcome": "dispatch_outcome_unknown",
            "effect_status": "effect_indeterminate",
            "detail": {"dispatched": true, "reason": "action_deadline_exceeded"}
        }));
        let refusal = reply(json!({"outcome": "action_deadline_exceeded"}));
        for gate_dispatched in [false, true] {
            for committed in [false, true] {
                for refused_before_dispatch in [false, true] {
                    let evidence = DispatchEvidence {
                        gate_dispatched,
                        committed,
                        commit_point: true,
                        refused_before_dispatch,
                        ..DispatchEvidence::default()
                    };
                    assert_eq!(
                        Settlement::from_reply(&unknown, evidence).state,
                        if gate_dispatched || committed { CallState::Unknown } else { CallState::Refused },
                        "gate={gate_dispatched}, witness={committed}, refusal={refused_before_dispatch}"
                    );
                    if !committed {
                        assert_eq!(
                            Settlement::from_reply(&refusal, evidence).state,
                            if gate_dispatched {
                                CallState::Unknown
                            } else {
                                CallState::Refused
                            }
                        );
                    }
                }
            }
        }
        assert_eq!(
            Settlement::from_reply(
                &reply(json!({"outcome": "ok"})),
                DispatchEvidence {
                    gate_dispatched: true,
                    ..ran()
                }
            )
            .state,
            CallState::Replied
        );
    }
}
