//! Neutral journal lifecycle, accounting, recovery, and publication.
//!
//! The lifecycle owns durable state transitions and stores opaque adapter
//! material. Codecs, redactors, and severity tables remain policy bindings; the
//! types in this module do not interpret their bytes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::identity::SessionKind;

pub mod codec;
pub mod late_events;
pub mod origin;
pub mod redaction;
pub mod refusal_ring;
pub mod recovery {
    pub use super::{CoreRecoveryOutcome, RecoveryAction, RecoveryClassification, TerminalKind};
}
pub mod reservation {
    pub use super::{
        Committed, CompletedResult, DispatchCommitmentToken, DispatchMaterial,
        FinalContextAssociation, RejectionMaterial, ReservationHandle,
    };
}
pub mod store {
    pub use super::{
        BindingError, DurableState, JournalBinding, JournalConfig, JournalError, JournalStatus,
        PurgeReport,
    };
    pub type JournalStore<C, R = (), T = (), S = super::InMemoryJournalStorage> =
        super::JournalBinding<C, R, T, S>;
}
pub mod severity;
pub mod storage;

pub use codec::{
    CompletionInput, DispatchedInput, EncodedJournalState, JournalCodecError, PlaneJournalCodec,
    ProvisionalInput, RecoveryTerminalInput, ReducedTerminalInput, RejectionInput,
};
pub use late_events::{
    DeliveryRoute, LateDelivery, LateEventCause, LateEventDescriptor, LateEventError,
    LateEventQueue, LateEventSequence,
};
pub use origin::{
    message_position_from_request_member, message_position_invalid_count, origin_invalid_count,
    CallOriginRecord, ComputerOrderRecord, ComputerOrdering, OriginCarrier, MESSAGE_INDEX_MAX,
    ORIGIN_INVALID_MARKER, ORIGIN_MODULE_ID_MAX_LEN,
};
pub use redaction::{redact_then_truncate, RedactionUnavailable, Redactor};
pub use refusal_ring::{
    CallerRefusalHistory, RefusalRecord, RefusalRing, RefusalRingConfig, RefusalRingError,
    RefusalRingState, REFUSAL_RING_FORMAT,
};
pub use severity::{
    taxonomy_digest, EffectClass, IsolationClass, ObservabilityClass, SeverityInputs,
    SeverityRecord, SeverityTaxonomy, TaxonomyError, ValidatedSeverityTaxonomy,
};
pub use storage::{
    journal_data_path, FilesystemJournalStorage, InMemoryJournalStorage, JournalStorage,
    AUDIT_JOURNAL_FORMAT,
};

pub type ActionObligationId = u64;
pub type AttachmentRevision = u64;
pub type PublicationCursor = u64;

/// The neutral identity stamped before an obligation is created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JournalIdentity {
    pub principal: String,
    pub conversation_key: String,
    pub agent_project_id: String,
    pub session_kind: SessionKind,
    /// The caller behind a relayed call, for attribution only. Omitted from
    /// the stored record when the request named none, which keeps a record
    /// without one byte-identical to the previous journal schema.
    #[serde(default, skip_serializing_if = "CallOriginRecord::is_absent")]
    pub origin: CallOriginRecord,
    /// Computer-call ordering, when the call traversed the conversation queue.
    /// Carried with the identity into blocking audit writes, so it describes
    /// this call rather than whichever task happens to write next. No opaque
    /// model message identifier is persisted.
    #[serde(default, skip_serializing_if = "ComputerOrderRecord::is_legacy")]
    pub computer_order: Option<ComputerOrderRecord>,
    /// The request this obligation serves, marked when its dispatch is
    /// committed. Never persisted; a reloaded identity carries a detached one.
    #[serde(skip)]
    pub witness: crate::dispatch_witness::DispatchWitness,
}

/// A positive capacity configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalConfig {
    pub journal_retention_bytes: u64,
    pub journal_max_entry_bytes: u64,
}

impl JournalConfig {
    pub fn validate(self) -> Result<(), BindingError> {
        if self.journal_retention_bytes == 0
            || self.journal_max_entry_bytes == 0
            || self.journal_max_entry_bytes > self.journal_retention_bytes
        {
            return Err(BindingError::InvalidConfiguration);
        }
        Ok(())
    }
}

/// Neutral journal reasons used by reduced records and audit reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalReason {
    ReservationFailed,
    EntryOversize,
    InterruptedAfterDispatch,
    RedactionUnavailable,
    InternalFailure,
}

impl JournalReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReservationFailed => "journal_reservation_failed",
            Self::EntryOversize => "journal_entry_oversize",
            Self::InterruptedAfterDispatch => "interrupted_after_dispatch",
            Self::RedactionUnavailable => "redaction_unavailable",
            Self::InternalFailure => "internal_failure",
        }
    }
}

/// Lifecycle failures exposed without codec or storage implementation detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalError {
    ReservationFailed,
    CodecFailed,
    AttachmentFailed,
    FinalizationPending,
    StorageUnavailable,
    ObligationUnknown,
    InvalidHandle,
    EntryOversize,
    RedactionUnavailable,
}

impl JournalError {
    pub const fn reason(self) -> JournalReason {
        match self {
            Self::ReservationFailed => JournalReason::ReservationFailed,
            Self::CodecFailed => JournalReason::InternalFailure,
            Self::AttachmentFailed => JournalReason::InternalFailure,
            Self::FinalizationPending => JournalReason::InterruptedAfterDispatch,
            Self::StorageUnavailable => JournalReason::InternalFailure,
            Self::ObligationUnknown => JournalReason::InternalFailure,
            Self::InvalidHandle => JournalReason::InternalFailure,
            Self::EntryOversize => JournalReason::EntryOversize,
            Self::RedactionUnavailable => JournalReason::RedactionUnavailable,
        }
    }
}

/// Failure while opening a binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingError {
    InvalidConfiguration,
    Storage(StorageError),
}

/// Owned diagnostic details retained from an operating-system I/O error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IoDiagnostic {
    pub kind: io::ErrorKind,
    pub message: String,
}

/// Storage failures are separated by remedy so absence can never be confused
/// with damaged or temporarily inaccessible history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageError {
    Missing {
        path: PathBuf,
        source: IoDiagnostic,
    },
    Unreadable {
        path: PathBuf,
        source: IoDiagnostic,
    },
    Corrupt {
        path: PathBuf,
        source: String,
    },
    UnknownSchemaVersion {
        path: PathBuf,
        found: u64,
        supported: u64,
    },
    HomeDirectoryUnavailable {
        variable: String,
    },
    CreateDirectory {
        path: PathBuf,
        source: IoDiagnostic,
    },
    ProbeWrite {
        path: PathBuf,
        source: IoDiagnostic,
    },
    ProbeCleanup {
        path: PathBuf,
        source: IoDiagnostic,
    },
    Serialization {
        path: PathBuf,
        source: String,
    },
    TemporaryWrite {
        path: PathBuf,
        source: IoDiagnostic,
    },
    FileSync {
        path: PathBuf,
        source: IoDiagnostic,
    },
    Rename {
        from: PathBuf,
        to: PathBuf,
        source: IoDiagnostic,
    },
    DirectorySync {
        path: PathBuf,
        source: IoDiagnostic,
    },
    LockPoisoned {
        binding: String,
    },
    /// The format floor could not be raised, so nothing was written: a
    /// journal on disk in a format no floor names is what lets a build that
    /// cannot read it be staged.
    FormatFloor(crate::format_floor::FloorError),
}

/// A lifecycle state visible from the read-only audit surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    Active,
    Dispatched,
    Finalized,
    Rejected,
    Cancelled,
}

/// Durable terminal transition kinds. The publication cursor is independent of
/// the obligation identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalKind {
    FinalizedCommitted,
    RejectedCommitted,
    RecoveryDispatchFinalized,
    RecoveryRejectionCommitted,
    RecoveryCancelled,
}

/// Classification of one active record at recovery time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryClassification {
    UnmarkedOrphan,
    FailedRejection,
    FailedCommitment,
    ProvisionalDispatched,
}

/// Recovery action performed by the neutral lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryAction {
    Cancelled,
    RejectionCommitted,
    DispatchFinalized,
}

pub type CoreRecoveryClassification = RecoveryClassification;
pub type CoreRecoveryAction = RecoveryAction;

/// Recovery result returned without exposing adapter payload types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreRecoveryOutcome {
    pub action_obligation_id: u64,
    pub classification: RecoveryClassification,
    pub terminal_kind: TerminalKind,
    pub recovery_action: RecoveryAction,
    pub attachments: Vec<ObligationAttachment>,
}

/// Opaque attachment stored against one obligation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObligationAttachment {
    pub slot: String,
    pub revision: u64,
    pub opaque_bytes: Vec<u8>,
}

/// Descriptor and lifecycle facts returned by the read-only audit operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObligationAuditRecord {
    pub action_obligation_id: u64,
    pub lifecycle: LifecycleState,
    pub terminal_kind: Option<TerminalKind>,
    pub descriptor_bytes: Vec<u8>,
    pub codec_id: String,
    pub attachment_slots: Vec<ObligationAttachment>,
    pub severity_inputs: Option<SeverityInputs>,
    pub severity: Option<SeverityRecord>,
    pub reason: Option<JournalReason>,
    pub recovery_supplied_terminal: bool,
}

/// Durable position in the terminal publication feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalTransition {
    pub cursor: u64,
    pub action_obligation_id: u64,
    pub kind: TerminalKind,
}

/// The value returned by a successful reservation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReservationHandle {
    action_obligation_id: u64,
}

impl ReservationHandle {
    pub fn action_obligation_id(self) -> u64 {
        self.action_obligation_id
    }

    pub fn sequence(self) -> u64 {
        self.action_obligation_id
    }
}

/// The single-use token returned after dispatch commitment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DispatchCommitmentToken {
    action_obligation_id: u64,
}

impl DispatchCommitmentToken {
    pub fn action_obligation_id(self) -> u64 {
        self.action_obligation_id
    }

    pub fn sequence(self) -> u64 {
        self.action_obligation_id
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Committed;

/// Opaque dispatch material and normalized policy inputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchMaterial {
    #[serde(with = "crate::serde_base64::bytes")]
    pub dispatch_material: Vec<u8>,
    pub severity_inputs: Option<SeverityInputs>,
    #[serde(with = "crate::serde_base64::bytes")]
    pub grant_decision: Vec<u8>,
    #[serde(with = "crate::serde_base64::optional_bytes")]
    pub governing_observation: Option<Vec<u8>>,
}

/// Opaque completed result and final-context association.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedResult {
    pub completed_result: Vec<u8>,
}

/// Opaque final-context association captured at completion time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalContextAssociation {
    pub final_context: Vec<u8>,
}

/// Opaque pre-dispatch rejection material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RejectionMaterial {
    #[serde(with = "crate::serde_base64::bytes")]
    pub rejection_material: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReservationMarker {
    Rejection(RejectionMaterial),
    DispatchCommitment,
    Reduced(JournalReason),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachmentState {
    revision: u64,
    #[serde(with = "crate::serde_base64::bytes")]
    opaque_bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReservationRecord {
    identity: JournalIdentity,
    #[serde(with = "crate::serde_base64::bytes")]
    invocation_descriptor: Vec<u8>,
    provisional: EncodedJournalState,
    codec_id: String,
    charge: u64,
    state: LifecycleState,
    marker: Option<ReservationMarker>,
    dispatch: Option<DispatchMaterial>,
    attachments: BTreeMap<String, AttachmentState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TerminalRecord {
    identity: JournalIdentity,
    #[serde(with = "crate::serde_base64::bytes")]
    invocation_descriptor: Vec<u8>,
    #[serde(with = "crate::serde_base64::bytes")]
    bytes: Vec<u8>,
    accounted_size: u64,
    codec_id: String,
    kind: TerminalKind,
    reason: Option<JournalReason>,
    severity_inputs: Option<SeverityInputs>,
    severity: Option<SeverityRecord>,
    attachments: BTreeMap<String, AttachmentState>,
    recovered: bool,
}

struct TerminalCommit {
    sequence: u64,
    record: ReservationRecord,
    encoded: EncodedJournalState,
    kind: TerminalKind,
    reason: Option<JournalReason>,
    recovered: bool,
}

/// Durable state shared by a storage binding.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurableState {
    next_sequence: u64,
    next_cursor: u64,
    entries: BTreeMap<u64, TerminalRecord>,
    reservations: BTreeMap<u64, ReservationRecord>,
    transitions: Vec<TerminalTransition>,
    oversize_flag: bool,
    // Fault injection is a process-local test control, not audit history. Not
    // persisting it prevents an intentionally armed failure from surprising a
    // production process after restart.
    #[serde(skip, default)]
    faults: BTreeMap<String, usize>,
}

impl DurableState {
    fn fresh() -> Self {
        Self {
            next_sequence: 1,
            next_cursor: 1,
            ..Self::default()
        }
    }
}

/// Durable journal mechanics bound to one codec, policy set, and storage.
pub struct JournalBinding<C, R = (), T = (), S = InMemoryJournalStorage> {
    codec: C,
    redactor: Option<R>,
    severity_taxonomy: Option<T>,
    config: JournalConfig,
    storage: S,
    state: DurableState,
}

impl<C, R, T, S> JournalBinding<C, R, T, S>
where
    C: PlaneJournalCodec,
    R: Redactor,
    T: SeverityTaxonomy,
    S: JournalStorage,
{
    /// Open the binding over durable state. Policy bindings are optional and do
    /// not disable unrelated lifecycle operations when absent.
    pub fn new(
        codec: C,
        redactor: Option<R>,
        severity_taxonomy: Option<T>,
        config: JournalConfig,
        storage: S,
    ) -> Result<Self, BindingError> {
        config.validate()?;
        let mut state = storage.load().map_err(BindingError::Storage)?;
        if state.next_sequence == 0 {
            state = DurableState::fresh();
            storage.save(&state).map_err(BindingError::Storage)?;
        }
        // Older writers did not charge the terminal feed. Apply the same
        // retention policy on reopen before copying that history on each write.
        let before = state.clone();
        trim(&mut state, 0, config);
        if state != before {
            storage.save(&state).map_err(BindingError::Storage)?;
        }
        Ok(Self {
            codec,
            redactor,
            severity_taxonomy,
            config,
            storage,
            state,
        })
    }

    pub fn config(&self) -> JournalConfig {
        self.config
    }

    /// Raise the storage's format floor for a format the caller is about to
    /// write through this binding, such as an attachment with its own
    /// version. Entries in the codec's own format are raised on every commit
    /// without asking. A failure means nothing may be written.
    pub fn raise_format_floor(
        &self,
        format: crate::format_floor::DurableFormat,
    ) -> Result<(), JournalError> {
        self.storage
            .raise_format(format)
            .map_err(|_| JournalError::StorageUnavailable)
    }

    pub fn redactor_available(&self) -> bool {
        self.redactor.as_ref().is_some_and(Redactor::available)
    }

    pub fn taxonomy_version(&self) -> Option<&str> {
        self.severity_taxonomy
            .as_ref()
            .map(SeverityTaxonomy::version)
    }

    pub fn taxonomy_digest(&self) -> Option<&str> {
        self.severity_taxonomy
            .as_ref()
            .map(SeverityTaxonomy::digest)
    }

    pub fn resolve_severity(&self, inputs: SeverityInputs) -> Option<SeverityRecord> {
        self.severity_taxonomy
            .as_ref()
            .and_then(|taxonomy| taxonomy.resolve(inputs))
    }

    pub fn redact(&self, input: &str, max_bytes: usize) -> Result<String, RedactionUnavailable> {
        redact_then_truncate(self.redactor.as_ref(), input, max_bytes)
    }

    pub fn next_sequence(&self) -> u64 {
        self.state.next_sequence
    }

    /// Visit existing reservations without walking historical sequence gaps.
    pub fn active_reservation_sequences(&self) -> impl Iterator<Item = u64> + '_ {
        self.state.reservations.keys().copied()
    }

    /// Every retained record's invocation descriptor, terminal and active
    /// alike, borrowed from the binding's memory: one pass over what
    /// retention kept, without reading storage or copying the bytes.
    pub fn retained_descriptors(&self) -> impl Iterator<Item = (u64, &[u8])> + '_ {
        let terminal = self
            .state
            .entries
            .iter()
            .map(|(sequence, entry)| (*sequence, entry.invocation_descriptor.as_slice()));
        let active = self
            .state
            .reservations
            .iter()
            .map(|(sequence, record)| (*sequence, record.invocation_descriptor.as_slice()));
        terminal.chain(active)
    }

    pub fn retained_bytes(&self) -> u64 {
        retained_bytes(&self.state)
    }

    pub fn active_reserved_bytes(&self) -> u64 {
        self.state
            .reservations
            .values()
            .map(|record| record.charge)
            .sum()
    }

    pub fn active_pre_dispatch_count(&self) -> usize {
        self.state
            .reservations
            .values()
            .filter(|record| record.state == LifecycleState::Active)
            .count()
    }

    /// Reservations that were committed and never closed out.
    ///
    /// This is the state startup recovery reads as a process that died between
    /// dispatching and finalizing, so it must be observable independently of
    /// the export -- which merges finalized entries with `Dispatched`
    /// reservations and therefore cannot tell the two apart. Byte accounting
    /// cannot either: a committed reservation and a finalized entry both leave
    /// nothing held.
    ///
    /// Without this, a regression that stopped finalizing would produce phantom
    /// recovery cases with no test able to notice. Measured: breaking all three
    /// finalization call sites in the browser plane left its crash-path test
    /// green.
    pub fn unfinalized_dispatch_count(&self) -> usize {
        self.state
            .reservations
            .values()
            .filter(|record| record.state == LifecycleState::Dispatched)
            .count()
    }

    pub fn set_oversize_flag(&mut self) {
        self.state.oversize_flag = true;
        let candidate = self.state.clone();
        let _ = self.commit_state(candidate);
    }

    pub fn status(&self) -> JournalStatus {
        let mut sequences: Vec<u64> = self.state.entries.keys().copied().collect();
        sequences.extend(
            self.state
                .reservations
                .iter()
                .filter(|(_, record)| record.state == LifecycleState::Dispatched)
                .map(|(sequence, _)| *sequence),
        );
        sequences.sort_unstable();
        JournalStatus {
            entry_count: sequences.len(),
            oldest_retained_sequence: sequences.first().copied(),
            newest_retained_sequence: sequences.last().copied(),
            retained_bytes: retained_bytes(&self.state),
            active_reservation_count: self.state.reservations.len(),
            active_reserved_bytes: self
                .state
                .reservations
                .values()
                .map(|record| record.charge)
                .sum(),
            oversize_flag: self.state.oversize_flag,
        }
    }

    /// Allocate and persist the next sequence number without reserving or
    /// committing a journal entry for it.
    pub fn allocate_sequence(&mut self) -> Result<u64, JournalError> {
        let mut candidate = self.state.clone();
        if take_fault(&mut candidate, "advance_allocator") {
            return Err(JournalError::ReservationFailed);
        }
        let sequence = candidate.next_sequence;
        candidate.next_sequence = candidate.next_sequence.saturating_add(1);
        self.commit_state(candidate)?;
        Ok(sequence)
    }

    /// Reserve capacity through the codec's provisional representation.
    pub fn reserve(
        &mut self,
        identity: JournalIdentity,
        invocation_descriptor: Vec<u8>,
    ) -> Result<ReservationHandle, JournalError> {
        let mut candidate = self.state.clone();
        if take_fault(&mut candidate, "advance_allocator") {
            return Err(JournalError::ReservationFailed);
        }
        let action_obligation_id = candidate.next_sequence;
        candidate.next_sequence = candidate.next_sequence.saturating_add(1);
        let input = ProvisionalInput {
            action_obligation_id,
            identity: identity.clone(),
            invocation_descriptor: invocation_descriptor.clone(),
        };
        let provisional = match self.encode(|codec| codec.encode_provisional(&input)) {
            Ok(encoded) => encoded,
            Err(error) => {
                let _ = self.commit_state(candidate);
                return Err(error);
            }
        };
        let mut reservation = ReservationRecord {
            identity,
            invocation_descriptor,
            codec_id: provisional.codec_version.clone(),
            charge: 0,
            provisional,
            state: LifecycleState::Active,
            marker: None,
            dispatch: None,
            attachments: BTreeMap::new(),
        };
        let charge = refresh_reservation_charge(&mut reservation)?;
        if !make_room(&mut candidate, charge, self.config) {
            let _ = self.commit_state(candidate);
            return Err(JournalError::ReservationFailed);
        }
        candidate
            .reservations
            .insert(action_obligation_id, reservation);
        self.commit_state(candidate)?;
        Ok(ReservationHandle {
            action_obligation_id,
        })
    }

    /// Commit the dispatch representation before an external side effect.
    pub fn commit_dispatched(
        &mut self,
        handle: ReservationHandle,
        material: DispatchMaterial,
    ) -> Result<DispatchCommitmentToken, JournalError> {
        let sequence = handle.action_obligation_id;
        let record = self
            .state
            .reservations
            .get(&sequence)
            .cloned()
            .ok_or(JournalError::ObligationUnknown)?;
        if record.state == LifecycleState::Dispatched {
            return Ok(DispatchCommitmentToken {
                action_obligation_id: sequence,
            });
        }
        if record.state != LifecycleState::Active || record.marker.is_some() {
            return Err(JournalError::InvalidHandle);
        }
        let input = DispatchedInput {
            action_obligation_id: sequence,
            identity: record.identity.clone(),
            invocation_descriptor: record.invocation_descriptor.clone(),
            dispatch_material: material.dispatch_material.clone(),
            severity_inputs: material.severity_inputs,
            grant_decision: material.grant_decision.clone(),
            governing_observation: material.governing_observation.clone(),
        };
        let encoded = self.encode(|codec| codec.encode_dispatched(&input))?;
        let mut marked = self.state.clone();
        if take_fault(&mut marked, "establish_marker") {
            return Err(JournalError::ReservationFailed);
        }
        let mut marked_record = marked
            .reservations
            .get(&sequence)
            .cloned()
            .ok_or(JournalError::ObligationUnknown)?;
        marked_record.marker = Some(ReservationMarker::DispatchCommitment);
        let marked_charge = refresh_reservation_charge(&mut marked_record)?;
        if !make_room_delta(&mut marked, record.charge, marked_charge, self.config) {
            return Err(JournalError::ReservationFailed);
        }
        marked.reservations.insert(sequence, marked_record);
        self.commit_state(marked)?;

        let mut committed = self.state.clone();
        if take_fault(&mut committed, "commit_dispatch") {
            self.commit_state(committed)?;
            return Err(JournalError::ReservationFailed);
        }
        let mut dispatched_record = committed
            .reservations
            .get(&sequence)
            .cloned()
            .ok_or(JournalError::ObligationUnknown)?;
        let old_charge = dispatched_record.charge;
        dispatched_record.state = LifecycleState::Dispatched;
        dispatched_record.marker = None;
        dispatched_record.provisional = encoded;
        dispatched_record.dispatch = Some(material);
        let dispatched_charge = refresh_reservation_charge(&mut dispatched_record)?;
        if !make_room_delta(&mut committed, old_charge, dispatched_charge, self.config) {
            return Err(JournalError::ReservationFailed);
        }
        committed.reservations.insert(sequence, dispatched_record);
        self.commit_state(committed)?;
        // Every journal's dispatch commitment passes here, so a commit made for
        // a request marks that request's witness, and one made under a
        // detached witness is counted as unattributed.
        record.identity.witness.mark_committed();
        Ok(DispatchCommitmentToken {
            action_obligation_id: sequence,
        })
    }

    /// Finalize a pre-dispatch rejection and publish its terminal transition.
    pub fn finalize_rejected(
        &mut self,
        handle: ReservationHandle,
        material: RejectionMaterial,
    ) -> Result<Committed, JournalError> {
        let sequence = handle.action_obligation_id;
        let record = self
            .state
            .reservations
            .get(&sequence)
            .cloned()
            .ok_or(JournalError::ObligationUnknown)?;
        if record.state != LifecycleState::Active || record.marker.is_some() {
            return Err(JournalError::InvalidHandle);
        }
        let input = RejectionInput {
            action_obligation_id: sequence,
            identity: record.identity.clone(),
            invocation_descriptor: record.invocation_descriptor.clone(),
            rejection_material: material.rejection_material.clone(),
        };
        let encoded = self.encode(|codec| codec.encode_rejection(&input))?;
        let mut marked = self.state.clone();
        if take_fault(&mut marked, "establish_marker") {
            return Err(JournalError::ReservationFailed);
        }
        let mut marked_record = marked
            .reservations
            .get(&sequence)
            .cloned()
            .ok_or(JournalError::ObligationUnknown)?;
        marked_record.marker = Some(ReservationMarker::Rejection(material));
        let marked_charge = refresh_reservation_charge(&mut marked_record)?;
        if !make_room_delta(&mut marked, record.charge, marked_charge, self.config) {
            return Err(JournalError::ReservationFailed);
        }
        marked.reservations.insert(sequence, marked_record);
        self.commit_state(marked)?;
        let mut committed = self.state.clone();
        if take_fault(&mut committed, "commit_rejection") {
            self.commit_state(committed)?;
            return Err(JournalError::ReservationFailed);
        }
        self.insert_terminal(
            &mut committed,
            TerminalCommit {
                sequence,
                record,
                encoded,
                kind: TerminalKind::RejectedCommitted,
                reason: None,
                recovered: false,
            },
        )?;
        self.commit_state(committed)?;
        Ok(Committed)
    }

    /// Publish a reduced terminal record without retaining adapter material.
    pub fn finalize_reduced(
        &mut self,
        handle: ReservationHandle,
        reason: JournalReason,
    ) -> Result<Committed, JournalError> {
        let sequence = handle.action_obligation_id;
        let record = self
            .state
            .reservations
            .get(&sequence)
            .cloned()
            .ok_or(JournalError::ObligationUnknown)?;
        if record.state != LifecycleState::Active || record.marker.is_some() {
            return Err(JournalError::InvalidHandle);
        }
        let input = ReducedTerminalInput {
            action_obligation_id: sequence,
            identity: record.identity.clone(),
            reason,
            severity_inputs: record
                .dispatch
                .as_ref()
                .and_then(|material| material.severity_inputs),
        };
        let encoded = self.encode(|codec| codec.encode_reduced_terminal(&input))?;
        let mut marked = self.state.clone();
        if take_fault(&mut marked, "establish_marker") {
            return Err(JournalError::ReservationFailed);
        }
        let mut marked_record = marked
            .reservations
            .get(&sequence)
            .cloned()
            .ok_or(JournalError::ObligationUnknown)?;
        marked_record.marker = Some(ReservationMarker::Reduced(reason));
        let marked_charge = refresh_reservation_charge(&mut marked_record)?;
        if !make_room_delta(&mut marked, record.charge, marked_charge, self.config) {
            return Err(JournalError::ReservationFailed);
        }
        marked.reservations.insert(sequence, marked_record);
        self.commit_state(marked)?;
        let mut committed = self.state.clone();
        if take_fault(&mut committed, "commit_rejection") {
            self.commit_state(committed)?;
            return Err(JournalError::ReservationFailed);
        }
        self.insert_terminal(
            &mut committed,
            TerminalCommit {
                sequence,
                record,
                encoded,
                kind: TerminalKind::RejectedCommitted,
                reason: Some(reason),
                recovered: false,
            },
        )?;
        self.commit_state(committed)?;
        Ok(Committed)
    }

    /// Finalize a committed dispatch. A failed write leaves the dispatched
    /// representation active for recovery.
    pub fn finalize_dispatched(
        &mut self,
        token: DispatchCommitmentToken,
        result: CompletedResult,
        final_context: FinalContextAssociation,
    ) -> Result<Committed, JournalError> {
        let sequence = token.action_obligation_id;
        let record = self
            .state
            .reservations
            .get(&sequence)
            .cloned()
            .ok_or(JournalError::ObligationUnknown)?;
        if record.state != LifecycleState::Dispatched {
            return Err(JournalError::InvalidHandle);
        }
        let dispatch = record.dispatch.clone().ok_or(JournalError::InvalidHandle)?;
        let input = CompletionInput {
            action_obligation_id: sequence,
            identity: record.identity.clone(),
            dispatch_material: dispatch.dispatch_material,
            completed_result: result.completed_result,
            final_context: final_context.final_context,
            severity_inputs: dispatch.severity_inputs,
            attachments: record
                .attachments
                .values()
                .map(|attachment| attachment.opaque_bytes.clone())
                .collect(),
        };
        let encoded = self.encode(|codec| codec.encode_completion(&input))?;
        let mut committed = self.state.clone();
        if take_fault(&mut committed, "commit_finalization") {
            self.commit_state(committed)?;
            return Err(JournalError::FinalizationPending);
        }
        self.insert_terminal(
            &mut committed,
            TerminalCommit {
                sequence,
                record,
                encoded,
                kind: TerminalKind::FinalizedCommitted,
                reason: None,
                recovered: false,
            },
        )?;
        self.commit_state(committed)?;
        Ok(Committed)
    }

    /// A handle for a reservation that is still active in the durable state,
    /// including one an earlier process created.
    ///
    /// Handles are otherwise minted only by `reserve`, so a record left active
    /// by a previous process could never gain another attachment. A plane whose
    /// recovery keeps such a record active on purpose needs one: it must write
    /// down, durably and before acting, why it is about to settle that record,
    /// so that a crash part-way through leaves a next start able to finish the
    /// job. `None` when the sequence is not an active reservation.
    pub fn active_reservation_handle(&self, sequence: u64) -> Option<ReservationHandle> {
        self.state
            .reservations
            .contains_key(&sequence)
            .then_some(ReservationHandle {
                action_obligation_id: sequence,
            })
    }

    /// Compare-and-set an opaque attachment revision.
    pub fn attach_obligation_material(
        &mut self,
        handle: ReservationHandle,
        slot: impl Into<String>,
        expected_revision: u64,
        opaque_bytes: Vec<u8>,
    ) -> Result<u64, JournalError> {
        if opaque_bytes.len() as u64 > self.config.journal_max_entry_bytes {
            return Err(JournalError::AttachmentFailed);
        }
        let slot = slot.into();
        let mut candidate = self.state.clone();
        let mut record = candidate
            .reservations
            .get(&handle.action_obligation_id)
            .cloned()
            .ok_or(JournalError::ObligationUnknown)?;
        let current = record
            .attachments
            .get(&slot)
            .map(|attachment| attachment.revision)
            .unwrap_or(0);
        if current != expected_revision {
            return Err(JournalError::AttachmentFailed);
        }
        let revision = expected_revision.saturating_add(1);
        let old_charge = record.charge;
        record.attachments.insert(
            slot,
            AttachmentState {
                revision,
                opaque_bytes,
            },
        );
        let new_charge =
            refresh_reservation_charge(&mut record).map_err(|_| JournalError::AttachmentFailed)?;
        if !make_room_delta(&mut candidate, old_charge, new_charge, self.config) {
            return Err(JournalError::AttachmentFailed);
        }
        candidate
            .reservations
            .insert(handle.action_obligation_id, record);
        self.commit_state(candidate)?;
        Ok(revision)
    }

    /// Recover every active reservation from durable opaque material.
    pub fn classify(&self, action_obligation_id: u64) -> Option<RecoveryClassification> {
        let record = self.state.reservations.get(&action_obligation_id)?;
        if record.state == LifecycleState::Dispatched {
            return Some(RecoveryClassification::ProvisionalDispatched);
        }
        match record.marker {
            None => Some(RecoveryClassification::UnmarkedOrphan),
            Some(ReservationMarker::Rejection(_)) | Some(ReservationMarker::Reduced(_)) => {
                Some(RecoveryClassification::FailedRejection)
            }
            Some(ReservationMarker::DispatchCommitment) => {
                Some(RecoveryClassification::FailedCommitment)
            }
        }
    }

    pub fn recover_one(&mut self, action_obligation_id: u64) -> Option<CoreRecoveryOutcome> {
        self.recover_active()
            .into_iter()
            .find(|outcome| outcome.action_obligation_id == action_obligation_id)
    }

    pub fn recover_active(&mut self) -> Vec<CoreRecoveryOutcome> {
        let sequences: Vec<u64> = self.state.reservations.keys().copied().collect();
        sequences
            .into_iter()
            .filter_map(|sequence| self.recover_record(sequence))
            .collect()
    }

    /// Terminalize exactly one active reservation, leaving every other active
    /// reservation untouched.
    ///
    /// A plane whose recovery can fail for one record and succeed for another
    /// needs this: a record whose external effect could not be settled must
    /// stay active so the next start retries it, while its neighbours are
    /// consumed. `None` means the sequence is not active or could not be
    /// terminalized durably. Unlike `recover_one`, which recovers every active
    /// record and reports one, this consumes only the named record.
    pub fn recover_record(&mut self, sequence: u64) -> Option<CoreRecoveryOutcome> {
        self.recover_record_with_cancelled_evidence(sequence, false)
    }

    /// Recover one reservation without discarding the audit evidence of a
    /// pre-dispatch cancellation. The reservation is still cancelled: this
    /// does not claim it reached dispatch. Other recovery paths are unchanged.
    pub fn recover_record_preserving_cancelled_evidence(
        &mut self,
        sequence: u64,
    ) -> Option<CoreRecoveryOutcome> {
        self.recover_record_with_cancelled_evidence(sequence, true)
    }

    fn recover_record_with_cancelled_evidence(
        &mut self,
        sequence: u64,
        preserve_cancelled_evidence: bool,
    ) -> Option<CoreRecoveryOutcome> {
        let record = self.state.reservations.get(&sequence).cloned()?;
        let classification = if record.state == LifecycleState::Dispatched {
            RecoveryClassification::ProvisionalDispatched
        } else {
            match record.marker {
                None => RecoveryClassification::UnmarkedOrphan,
                Some(ReservationMarker::Rejection(_)) | Some(ReservationMarker::Reduced(_)) => {
                    RecoveryClassification::FailedRejection
                }
                Some(ReservationMarker::DispatchCommitment) => {
                    RecoveryClassification::FailedCommitment
                }
            }
        };
        match classification {
            RecoveryClassification::ProvisionalDispatched => {
                self.recover_dispatched(sequence, record)
            }
            RecoveryClassification::FailedRejection => self.recover_rejection(sequence, record),
            RecoveryClassification::UnmarkedOrphan | RecoveryClassification::FailedCommitment
                if preserve_cancelled_evidence =>
            {
                self.cancel_recovery_preserving_evidence(sequence, record, classification)
            }
            RecoveryClassification::UnmarkedOrphan | RecoveryClassification::FailedCommitment => {
                self.cancel_recovery(sequence, record, classification)
            }
        }
    }

    pub fn read_obligation_audit(
        &self,
        action_obligation_id: u64,
    ) -> Result<ObligationAuditRecord, JournalError> {
        if let Some(entry) = self.state.entries.get(&action_obligation_id) {
            return Ok(self.audit_from_terminal(action_obligation_id, entry));
        }
        if let Some(record) = self.state.reservations.get(&action_obligation_id) {
            return Ok(ObligationAuditRecord {
                action_obligation_id,
                lifecycle: record.state,
                terminal_kind: None,
                descriptor_bytes: record.invocation_descriptor.clone(),
                codec_id: record.codec_id.clone(),
                attachment_slots: attachments_from(&record.attachments),
                severity_inputs: record
                    .dispatch
                    .as_ref()
                    .and_then(|material| material.severity_inputs),
                severity: record
                    .dispatch
                    .as_ref()
                    .and_then(|material| material.severity_inputs)
                    .and_then(|inputs| self.resolve_severity(inputs)),
                reason: None,
                recovery_supplied_terminal: false,
            });
        }
        Err(JournalError::ObligationUnknown)
    }

    pub fn read_obligation_record(
        &self,
        action_obligation_id: u64,
    ) -> Result<ObligationAuditRecord, JournalError> {
        self.read_obligation_audit(action_obligation_id)
    }

    pub fn terminal_transitions(
        &self,
        after_cursor: u64,
    ) -> Result<Vec<TerminalTransition>, JournalError> {
        Ok(self
            .state
            .transitions
            .iter()
            .filter(|transition| transition.cursor > after_cursor)
            .copied()
            .collect())
    }

    pub fn arm_fault(&mut self, point: impl Into<String>, count: usize) {
        self.state.faults.insert(point.into(), count);
        let candidate = self.state.clone();
        let _ = self.commit_state(candidate);
    }

    pub fn oversize_flag(&self) -> bool {
        self.state.oversize_flag
    }

    pub fn export_bytes(&self) -> Vec<u8> {
        let mut records: Vec<(u64, &[u8])> = self
            .state
            .entries
            .iter()
            .map(|(sequence, entry)| (*sequence, entry.bytes.as_slice()))
            .collect();
        records.extend(
            self.state
                .reservations
                .iter()
                .filter(|(_, record)| record.state == LifecycleState::Dispatched)
                .map(|(sequence, record)| (*sequence, record.provisional.durable_bytes.as_slice())),
        );
        records.sort_by_key(|(sequence, _)| *sequence);
        records
            .into_iter()
            .flat_map(|(_, bytes)| bytes.iter().copied())
            .collect()
    }

    pub fn export(&self) -> String {
        String::from_utf8_lossy(&self.export_bytes()).into_owned()
    }

    pub fn purge(&mut self) -> PurgeReport {
        let mut candidate = self.state.clone();
        let report = PurgeReport {
            purged_entry_count: candidate.entries.len() as u64,
            purged_bytes: candidate
                .entries
                .values()
                .map(|entry| entry.accounted_size)
                .sum(),
        };
        candidate.entries.clear();
        candidate.oversize_flag = false;
        let _ = self.commit_state(candidate);
        report
    }

    pub fn retention_get(&self) -> JournalConfig {
        self.config
    }

    pub fn retention_set(&mut self, config: JournalConfig) -> Result<JournalConfig, JournalError> {
        config
            .validate()
            .map_err(|_| JournalError::StorageUnavailable)?;
        let mut candidate = self.state.clone();
        let active: u64 = candidate
            .reservations
            .values()
            .map(|record| record.charge)
            .sum();
        if active > config.journal_retention_bytes {
            return Err(JournalError::ReservationFailed);
        }
        if !make_room(&mut candidate, 0, config) {
            return Err(JournalError::ReservationFailed);
        }
        candidate.oversize_flag = false;
        let previous = self.config;
        self.config = config;
        if let Err(error) = self.commit_state(candidate) {
            self.config = previous;
            return Err(error);
        }
        Ok(config)
    }

    fn recover_dispatched(
        &mut self,
        sequence: u64,
        record: ReservationRecord,
    ) -> Option<CoreRecoveryOutcome> {
        let dispatch = record.dispatch.clone()?;
        let input = RecoveryTerminalInput {
            action_obligation_id: sequence,
            identity: record.identity.clone(),
            dispatch_material: dispatch.dispatch_material,
            invocation_descriptor: record.invocation_descriptor.clone(),
            severity_inputs: dispatch.severity_inputs,
            attachments: record
                .attachments
                .values()
                .map(|attachment| attachment.opaque_bytes.clone())
                .collect(),
            classification: RecoveryClassification::ProvisionalDispatched,
        };
        let encoded = self
            .encode(|codec| codec.encode_recovery_terminal(&input))
            .ok()?;
        let mut candidate = self.state.clone();
        self.insert_terminal(
            &mut candidate,
            TerminalCommit {
                sequence,
                record: record.clone(),
                encoded,
                kind: TerminalKind::RecoveryDispatchFinalized,
                reason: Some(JournalReason::InterruptedAfterDispatch),
                recovered: true,
            },
        )
        .ok()?;
        self.commit_state(candidate).ok()?;
        Some(CoreRecoveryOutcome {
            action_obligation_id: sequence,
            classification: RecoveryClassification::ProvisionalDispatched,
            terminal_kind: TerminalKind::RecoveryDispatchFinalized,
            recovery_action: RecoveryAction::DispatchFinalized,
            attachments: attachments_from(&record.attachments),
        })
    }

    fn recover_rejection(
        &mut self,
        sequence: u64,
        record: ReservationRecord,
    ) -> Option<CoreRecoveryOutcome> {
        let marker = record.marker.clone()?;
        let (material, reason) = match marker {
            ReservationMarker::Rejection(material) => (material, None),
            ReservationMarker::Reduced(reason) => (
                RejectionMaterial {
                    rejection_material: Vec::new(),
                },
                Some(reason),
            ),
            ReservationMarker::DispatchCommitment => return None,
        };
        let encoded = if let Some(reason) = reason {
            let input = ReducedTerminalInput {
                action_obligation_id: sequence,
                identity: record.identity.clone(),
                reason,
                severity_inputs: None,
            };
            self.encode(|codec| codec.encode_reduced_terminal(&input))
                .ok()?
        } else {
            let input = RejectionInput {
                action_obligation_id: sequence,
                identity: record.identity.clone(),
                invocation_descriptor: record.invocation_descriptor.clone(),
                rejection_material: material.rejection_material,
            };
            self.encode(|codec| codec.encode_rejection(&input)).ok()?
        };
        let mut candidate = self.state.clone();
        self.insert_terminal(
            &mut candidate,
            TerminalCommit {
                sequence,
                record: record.clone(),
                encoded,
                kind: TerminalKind::RecoveryRejectionCommitted,
                reason,
                recovered: true,
            },
        )
        .ok()?;
        self.commit_state(candidate).ok()?;
        Some(CoreRecoveryOutcome {
            action_obligation_id: sequence,
            classification: RecoveryClassification::FailedRejection,
            terminal_kind: TerminalKind::RecoveryRejectionCommitted,
            recovery_action: RecoveryAction::RejectionCommitted,
            attachments: attachments_from(&record.attachments),
        })
    }

    fn cancel_recovery(
        &mut self,
        sequence: u64,
        record: ReservationRecord,
        classification: RecoveryClassification,
    ) -> Option<CoreRecoveryOutcome> {
        let mut candidate = self.state.clone();
        candidate.reservations.remove(&sequence)?;
        let transition = next_transition(&candidate, sequence, TerminalKind::RecoveryCancelled);
        if !make_room(&mut candidate, transition_charge(&transition), self.config) {
            return None;
        }
        publish_transition(&mut candidate, sequence, TerminalKind::RecoveryCancelled);
        self.commit_state(candidate).ok()?;
        Some(CoreRecoveryOutcome {
            action_obligation_id: sequence,
            classification,
            terminal_kind: TerminalKind::RecoveryCancelled,
            recovery_action: RecoveryAction::Cancelled,
            attachments: attachments_from(&record.attachments),
        })
    }

    fn cancel_recovery_preserving_evidence(
        &mut self,
        sequence: u64,
        record: ReservationRecord,
        classification: RecoveryClassification,
    ) -> Option<CoreRecoveryOutcome> {
        let mut candidate = self.state.clone();
        let attachments = attachments_from(&record.attachments);
        let kind = TerminalKind::RecoveryCancelled;
        self.insert_terminal(
            &mut candidate,
            TerminalCommit {
                sequence,
                encoded: record.provisional.clone(),
                record,
                kind,
                reason: None,
                recovered: true,
            },
        )
        .ok()?;
        self.commit_state(candidate).ok()?;
        Some(CoreRecoveryOutcome {
            action_obligation_id: sequence,
            classification,
            terminal_kind: kind,
            recovery_action: RecoveryAction::Cancelled,
            attachments,
        })
    }

    fn audit_from_terminal(&self, sequence: u64, entry: &TerminalRecord) -> ObligationAuditRecord {
        ObligationAuditRecord {
            action_obligation_id: sequence,
            lifecycle: match entry.kind {
                TerminalKind::RejectedCommitted | TerminalKind::RecoveryRejectionCommitted => {
                    LifecycleState::Rejected
                }
                TerminalKind::RecoveryCancelled => LifecycleState::Cancelled,
                _ => LifecycleState::Finalized,
            },
            terminal_kind: Some(entry.kind),
            descriptor_bytes: entry.invocation_descriptor.clone(),
            codec_id: entry.codec_id.clone(),
            attachment_slots: attachments_from(&entry.attachments),
            severity_inputs: entry.severity_inputs,
            severity: entry.severity,
            reason: entry.reason,
            recovery_supplied_terminal: entry.recovered,
        }
    }

    fn encode<F>(&self, operation: F) -> Result<EncodedJournalState, JournalError>
    where
        F: Fn(&C) -> Result<EncodedJournalState, JournalCodecError>,
    {
        let first = operation(&self.codec).map_err(map_codec_error)?;
        let second = operation(&self.codec).map_err(map_codec_error)?;
        if first != second {
            return Err(JournalError::CodecFailed);
        }
        if first.accounted_serialized_size > self.config.journal_max_entry_bytes {
            return Err(JournalError::EntryOversize);
        }
        if first.durable_bytes.is_empty()
            || first.accounted_serialized_size == 0
            || first.codec_version.is_empty()
        {
            return Err(JournalError::CodecFailed);
        }
        Ok(first)
    }

    fn insert_terminal(
        &self,
        candidate: &mut DurableState,
        commit: TerminalCommit,
    ) -> Result<(), JournalError> {
        let TerminalCommit {
            sequence,
            record,
            encoded,
            kind,
            reason,
            recovered,
        } = commit;
        let severity_inputs = record
            .dispatch
            .as_ref()
            .and_then(|material| material.severity_inputs);
        let severity = severity_inputs.and_then(|inputs| self.resolve_severity(inputs));
        let old_charge = record.charge;
        let mut terminal = TerminalRecord {
            identity: record.identity,
            invocation_descriptor: record.invocation_descriptor,
            bytes: encoded.durable_bytes,
            accounted_size: 0,
            codec_id: encoded.codec_version,
            kind,
            reason,
            severity_inputs,
            severity,
            attachments: record.attachments,
            recovered,
        };
        let terminal_charge = refresh_terminal_charge(&mut terminal)?;
        let transition = next_transition(candidate, sequence, kind);
        if !make_room_delta(
            candidate,
            old_charge,
            terminal_charge.saturating_add(transition_charge(&transition)),
            self.config,
        ) {
            return Err(JournalError::ReservationFailed);
        }
        candidate.reservations.remove(&sequence);
        candidate.entries.insert(sequence, terminal);
        publish_transition(candidate, sequence, kind);
        Ok(())
    }

    fn commit_state(&mut self, candidate: DurableState) -> Result<(), JournalError> {
        // Raise the entry format's floor before saving. Otherwise an entry
        // could reach disk in a version the floor does not record, and staging
        // would accept a build that cannot read it.
        // The codec's default format protects legacy writes. A conditional
        // newer format is floored only when an actual record carries it, not
        // merely because this build can read or encode that version.
        let versions = candidate
            .reservations
            .values()
            .map(|record| record.provisional.codec_version.as_str())
            .chain(
                candidate
                    .entries
                    .values()
                    .map(|record| record.codec_id.as_str()),
            );
        let format = self
            .codec
            .entry_format()
            .into_iter()
            .chain(versions.filter_map(|version| self.codec.entry_format_for(version)))
            .max_by_key(|format| format.version);
        if let Some(format) = format {
            self.raise_format_floor(format)?;
        }
        self.storage
            .save(&candidate)
            .map_err(|_| JournalError::StorageUnavailable)?;
        self.state = candidate;
        Ok(())
    }
}

impl<C, S> JournalBinding<C, (), (), S>
where
    C: PlaneJournalCodec,
    S: JournalStorage,
{
    pub fn new_without_policies(
        codec: C,
        config: JournalConfig,
        storage: S,
    ) -> Result<Self, BindingError> {
        Self::new(codec, None, None, config, storage)
    }
}

fn map_codec_error(error: JournalCodecError) -> JournalError {
    match error {
        JournalCodecError::InvalidAccounting | JournalCodecError::VersionUnavailable => {
            JournalError::CodecFailed
        }
        JournalCodecError::DescriptorRefused => JournalError::CodecFailed,
        JournalCodecError::Failed => JournalError::CodecFailed,
    }
}

fn take_fault(state: &mut DurableState, point: &str) -> bool {
    match state.faults.get_mut(point) {
        Some(count) if *count > 0 => {
            *count -= 1;
            true
        }
        _ => false,
    }
}

fn refresh_reservation_charge(record: &mut ReservationRecord) -> Result<u64, JournalError> {
    // The charge itself is serialized, so setting it can change the number of
    // decimal digits in the record. Iterate to the stable serialized length.
    let codec_minimum = record.provisional.accounted_serialized_size;
    for _ in 0..4 {
        let serialized = serde_json::to_vec(record).map_err(|_| JournalError::CodecFailed)?;
        let serialized = u64::try_from(serialized.len()).map_err(|_| JournalError::CodecFailed)?;
        let charge = serialized.max(codec_minimum);
        if record.charge == charge {
            return Ok(charge);
        }
        record.charge = charge;
    }
    Err(JournalError::CodecFailed)
}

fn refresh_terminal_charge(record: &mut TerminalRecord) -> Result<u64, JournalError> {
    // Terminal accounting is the compact JSON representation persisted for this
    // entry, including its metadata and attachments rather than only payload bytes.
    for _ in 0..4 {
        let serialized = serde_json::to_vec(record).map_err(|_| JournalError::CodecFailed)?;
        let charge = u64::try_from(serialized.len()).map_err(|_| JournalError::CodecFailed)?;
        if record.accounted_size == charge {
            return Ok(charge);
        }
        record.accounted_size = charge;
    }
    Err(JournalError::CodecFailed)
}

fn retained_bytes(state: &DurableState) -> u64 {
    state
        .entries
        .values()
        .map(|entry| entry.accounted_size)
        .sum::<u64>()
        + state
            .reservations
            .values()
            .map(|record| record.charge)
            .sum::<u64>()
        + state.transitions.iter().map(transition_charge).sum::<u64>()
}

/// Bytes held by active reservations, which eviction cannot remove.
fn reserved_bytes(state: &DurableState) -> u64 {
    state
        .reservations
        .values()
        .map(|record| record.charge)
        .sum()
}

fn make_room(state: &mut DurableState, needed: u64, config: JournalConfig) -> bool {
    // Refuse before evicting anything when the charge could not fit even with
    // every finalized record gone: a refused action must not erase history.
    if reserved_bytes(state).saturating_add(needed) > config.journal_retention_bytes {
        return false;
    }
    trim(state, needed, config)
}

/// Evict the oldest finalized records until `needed` more bytes fit, as far as
/// eviction can go. Reopening a journal trims this way even when active
/// reservations alone exceed the budget.
fn trim(state: &mut DurableState, needed: u64, config: JournalConfig) -> bool {
    evict_oldest_while(state, |retained| {
        retained.saturating_add(needed) > config.journal_retention_bytes
    })
}

fn make_room_delta(
    state: &mut DurableState,
    old_charge: u64,
    new_charge: u64,
    config: JournalConfig,
) -> bool {
    // As in `make_room`: `old_charge` is an active reservation's charge being
    // replaced, so it is part of the reserved bytes that eviction cannot free.
    if reserved_bytes(state)
        .saturating_sub(old_charge)
        .saturating_add(new_charge)
        > config.journal_retention_bytes
    {
        return false;
    }
    evict_oldest_while(state, |retained| {
        retained
            .saturating_sub(old_charge)
            .saturating_add(new_charge)
            > config.journal_retention_bytes
    })
}

/// Evict the oldest finalized history while `over` says the retained bytes
/// are over budget, oldest first: a transition older than the oldest entry,
/// otherwise that entry with all of its transitions. Returns false when
/// nothing evictable is left and `over` still holds.
///
/// Each record is measured once and subtracted when it goes, and evicted
/// transitions are removed in one pass at the end, so trimming a long feed
/// costs time linear in its length rather than remeasuring and shifting the
/// remaining feed for every eviction.
fn evict_oldest_while(state: &mut DurableState, over: impl Fn(u64) -> bool) -> bool {
    let charges: Vec<u64> = state.transitions.iter().map(transition_charge).collect();
    let mut retained = state
        .entries
        .values()
        .map(|entry| entry.accounted_size)
        .sum::<u64>()
        + reserved_bytes(state)
        + charges.iter().sum::<u64>();
    // The charge of each obligation's transitions not yet evicted.
    let mut by_obligation: HashMap<u64, u64> = HashMap::new();
    for (transition, charge) in state.transitions.iter().zip(&charges) {
        *by_obligation
            .entry(transition.action_obligation_id)
            .or_default() += charge;
    }
    let mut evicted_entries = BTreeSet::new();
    // Transitions before `front` are evicted.
    let mut front = 0;
    let mut fits = true;
    while over(retained) {
        while state
            .transitions
            .get(front)
            .is_some_and(|transition| evicted_entries.contains(&transition.action_obligation_id))
        {
            front += 1;
        }
        let entry = state.entries.keys().next().copied();
        let transition = state
            .transitions
            .get(front)
            .map(|item| item.action_obligation_id);
        match (entry, transition) {
            (Some(sequence), Some(id)) if id >= sequence => {
                let entry = state.entries.remove(&sequence).expect("the oldest entry");
                retained = retained
                    .saturating_sub(entry.accounted_size)
                    .saturating_sub(by_obligation.remove(&sequence).unwrap_or(0));
                evicted_entries.insert(sequence);
            }
            (Some(sequence), None) => {
                let entry = state.entries.remove(&sequence).expect("the oldest entry");
                retained = retained.saturating_sub(entry.accounted_size);
                evicted_entries.insert(sequence);
            }
            (_, Some(id)) => {
                retained = retained.saturating_sub(charges[front]);
                if let Some(remaining) = by_obligation.get_mut(&id) {
                    *remaining = remaining.saturating_sub(charges[front]);
                }
                front += 1;
            }
            (None, None) => {
                fits = false;
                break;
            }
        }
    }
    if front > 0 || !evicted_entries.is_empty() {
        let mut index = 0;
        state.transitions.retain(|transition| {
            let keep =
                index >= front && !evicted_entries.contains(&transition.action_obligation_id);
            index += 1;
            keep
        });
    }
    fits
}

#[cfg(test)]
thread_local! {
    /// How many times `transition_charge` measured a transition on this thread.
    static TRANSITION_MEASUREMENTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn transition_charge(transition: &TerminalTransition) -> u64 {
    #[cfg(test)]
    TRANSITION_MEASUREMENTS.with(|count| count.set(count.get() + 1));
    serde_json::to_vec(transition)
        .expect("terminal transition serializes")
        .len() as u64
}

fn next_transition(state: &DurableState, sequence: u64, kind: TerminalKind) -> TerminalTransition {
    TerminalTransition {
        cursor: state.next_cursor,
        action_obligation_id: sequence,
        kind,
    }
}

fn publish_transition(state: &mut DurableState, sequence: u64, kind: TerminalKind) {
    let transition = next_transition(state, sequence, kind);
    state.next_cursor = state.next_cursor.saturating_add(1);
    state.transitions.push(transition);
}

fn attachments_from(attachments: &BTreeMap<String, AttachmentState>) -> Vec<ObligationAttachment> {
    attachments
        .iter()
        .map(|(slot, attachment)| ObligationAttachment {
            slot: slot.clone(),
            revision: attachment.revision,
            opaque_bytes: attachment.opaque_bytes.clone(),
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalStatus {
    pub entry_count: usize,
    pub oldest_retained_sequence: Option<u64>,
    pub newest_retained_sequence: Option<u64>,
    pub retained_bytes: u64,
    pub active_reservation_count: usize,
    pub active_reserved_bytes: u64,
    pub oversize_flag: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PurgeReport {
    pub purged_entry_count: u64,
    pub purged_bytes: u64,
}

/// A policy object that is explicitly unavailable rather than a permissive
/// copy-through implementation.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnavailablePolicy;

impl Redactor for UnavailablePolicy {
    fn available(&self) -> bool {
        false
    }

    fn redact(&self, _input: &str, _max_bytes: usize) -> Result<String, RedactionUnavailable> {
        Err(RedactionUnavailable)
    }
}

impl SeverityTaxonomy for UnavailablePolicy {
    fn version(&self) -> &str {
        "unavailable"
    }

    fn digest(&self) -> &str {
        "unavailable"
    }

    fn resolve(&self, _inputs: SeverityInputs) -> Option<SeverityRecord> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::codec::{
        CompletionInput, DispatchedInput, EncodedJournalState, ProvisionalInput,
        RecoveryTerminalInput, ReducedTerminalInput, RejectionInput,
    };

    #[derive(Debug, Clone, Copy)]
    struct FixtureCodec;

    impl PlaneJournalCodec for FixtureCodec {
        fn encode_provisional(
            &self,
            input: &ProvisionalInput,
        ) -> Result<EncodedJournalState, JournalCodecError> {
            Ok(encoded(format!("p:{}", input.action_obligation_id)))
        }

        fn encode_dispatched(
            &self,
            input: &DispatchedInput,
        ) -> Result<EncodedJournalState, JournalCodecError> {
            Ok(encoded(format!("d:{}", input.action_obligation_id)))
        }

        fn encode_rejection(
            &self,
            input: &RejectionInput,
        ) -> Result<EncodedJournalState, JournalCodecError> {
            Ok(encoded(format!("r:{}", input.action_obligation_id)))
        }

        fn encode_completion(
            &self,
            input: &CompletionInput,
        ) -> Result<EncodedJournalState, JournalCodecError> {
            Ok(encoded(format!("c:{}", input.action_obligation_id)))
        }

        fn encode_reduced_terminal(
            &self,
            input: &ReducedTerminalInput,
        ) -> Result<EncodedJournalState, JournalCodecError> {
            Ok(encoded(format!("x:{}", input.action_obligation_id)))
        }

        fn encode_recovery_terminal(
            &self,
            input: &RecoveryTerminalInput,
        ) -> Result<EncodedJournalState, JournalCodecError> {
            Ok(encoded(format!("y:{}", input.action_obligation_id)))
        }

        fn entry_format(&self) -> Option<crate::format_floor::DurableFormat> {
            None
        }
    }

    fn encoded(text: String) -> EncodedJournalState {
        let durable_bytes = text.into_bytes();
        EncodedJournalState {
            accounted_serialized_size: durable_bytes.len() as u64,
            durable_bytes,
            codec_version: "fixture-v1".to_string(),
        }
    }

    fn identity() -> JournalIdentity {
        JournalIdentity {
            witness: crate::dispatch_witness::DispatchWitness::armed(),
            principal: "p".to_string(),
            conversation_key: "c".to_string(),
            agent_project_id: "a".to_string(),
            session_kind: SessionKind::Primary,
            origin: CallOriginRecord::Absent,
            computer_order: None,
        }
    }

    /// The eviction loop as it was before it became linear: remeasure the
    /// retained bytes and evict one record per pass. The reference result.
    fn trim_one_at_a_time(state: &mut DurableState, budget: u64) {
        while retained_bytes(state) > budget {
            let entry = state.entries.keys().next().copied();
            let transition = state
                .transitions
                .first()
                .map(|item| item.action_obligation_id);
            match (entry, transition) {
                (Some(sequence), Some(id)) if id < sequence => {
                    state.transitions.remove(0);
                }
                (Some(sequence), _) => {
                    state.entries.remove(&sequence);
                    state
                        .transitions
                        .retain(|item| item.action_obligation_id != sequence);
                }
                (None, Some(_)) => {
                    state.transitions.remove(0);
                }
                (None, None) => return,
            }
        }
    }

    /// A journal with `feed` terminal transitions. The first half carry no
    /// retained entry; after the halfway point, every third transition also
    /// has one.
    fn long_history(feed: u64) -> DurableState {
        let mut state = DurableState::fresh();
        for id in 1..=feed {
            if id > feed / 2 && id % 3 == 0 {
                state.entries.insert(
                    id,
                    TerminalRecord {
                        identity: identity(),
                        invocation_descriptor: b"invoke".to_vec(),
                        bytes: b"done".to_vec(),
                        accounted_size: 120,
                        codec_id: "fixture-v1".into(),
                        kind: TerminalKind::FinalizedCommitted,
                        reason: None,
                        severity_inputs: None,
                        severity: None,
                        attachments: BTreeMap::new(),
                        recovered: false,
                    },
                );
            }
            state.transitions.push(TerminalTransition {
                cursor: id,
                action_obligation_id: id,
                kind: TerminalKind::FinalizedCommitted,
            });
        }
        state
    }

    /// Trimming a long feed to a much smaller budget measures each transition
    /// a bounded number of times, and keeps exactly what evicting one record
    /// at a time keeps.
    #[test]
    fn bulk_trimming_is_linear_and_keeps_the_newest_history() {
        let feed = 3_000;
        let budget = 20_000;
        let mut state = long_history(feed);
        let mut expected = state.clone();
        trim_one_at_a_time(&mut expected, budget);
        TRANSITION_MEASUREMENTS.with(|count| count.set(0));
        assert!(trim(
            &mut state,
            0,
            JournalConfig {
                journal_retention_bytes: budget,
                journal_max_entry_bytes: budget,
            },
        ));
        let measured = TRANSITION_MEASUREMENTS.with(std::cell::Cell::get);
        assert!(
            measured <= 2 * feed as usize,
            "{measured} transition measurements to trim a feed of {feed}"
        );
        assert_eq!(state, expected);
        assert!(retained_bytes(&state) <= budget);
        assert!(!state.entries.is_empty() && !state.transitions.is_empty());
    }

    fn binding() -> JournalBinding<FixtureCodec, (), (), InMemoryJournalStorage> {
        JournalBinding::new_without_policies(
            FixtureCodec,
            JournalConfig {
                journal_retention_bytes: 1000,
                journal_max_entry_bytes: 100,
            },
            InMemoryJournalStorage::new(),
        )
        .unwrap()
    }

    #[test]
    fn audit_terminal_feed_shares_the_retention_budget_and_keeps_recent_cursors() {
        let mut journal = binding();
        for sequence in 1..=200 {
            let handle = journal.reserve(identity(), vec![1]).unwrap();
            journal
                .finalize_rejected(
                    handle,
                    RejectionMaterial {
                        rejection_material: vec![2],
                    },
                )
                .unwrap();
            let feed_bytes: u64 = journal
                .state
                .transitions
                .iter()
                .map(|transition| serde_json::to_vec(transition).unwrap().len() as u64)
                .sum();
            let entry_bytes: u64 = journal
                .state
                .entries
                .values()
                .map(|entry| entry.accounted_size)
                .sum();
            assert!(entry_bytes + feed_bytes <= journal.config().journal_retention_bytes);
            assert_eq!(journal.retained_bytes(), entry_bytes + feed_bytes);
            let recent = journal.terminal_transitions(sequence - 1).unwrap();
            assert_eq!(recent.len(), 1);
            assert_eq!(recent[0].action_obligation_id, sequence);
            assert_eq!(recent[0].cursor, sequence);
        }
        assert!(journal.terminal_transitions(0).unwrap().len() < 200);
    }

    #[test]
    fn audit_cancelled_feed_is_bounded_without_terminal_records() {
        let mut journal = binding();
        for cursor in 1..=200 {
            journal.reserve(identity(), vec![1]).unwrap();
            assert_eq!(journal.recover_active().len(), 1);
            assert!(journal.state.entries.is_empty());
            let feed_bytes: u64 = journal
                .state
                .transitions
                .iter()
                .map(|transition| serde_json::to_vec(transition).unwrap().len() as u64)
                .sum();
            assert!(feed_bytes <= journal.config().journal_retention_bytes);
            assert_eq!(journal.terminal_transitions(cursor - 1).unwrap().len(), 1);
        }
        let storage = journal.storage.clone();
        let reopened =
            JournalBinding::new_without_policies(FixtureCodec, journal.config(), storage).unwrap();
        assert_eq!(reopened.terminal_transitions(199).unwrap()[0].cursor, 200);
        assert!(reopened.terminal_transitions(0).unwrap().len() < 200);
    }

    #[test]
    fn codec_accounting_and_feed_are_durable() {
        let mut journal = binding();
        let handle = journal.reserve(identity(), vec![1]).unwrap();
        let token = journal
            .commit_dispatched(
                handle,
                DispatchMaterial {
                    dispatch_material: vec![2],
                    severity_inputs: None,
                    grant_decision: vec![],
                    governing_observation: None,
                },
            )
            .unwrap();
        journal
            .finalize_dispatched(
                token,
                CompletedResult {
                    completed_result: vec![3],
                },
                FinalContextAssociation {
                    final_context: vec![4],
                },
            )
            .unwrap();
        let transitions = journal.terminal_transitions(0).unwrap();
        assert_eq!(transitions[0].action_obligation_id, 1);
        assert_eq!(transitions[0].cursor, 1);
        assert_eq!(journal.export_bytes(), b"c:1");
    }

    /// The fixture codec with an entry format declared, standing in for a
    /// plane codec whose entries a reader decodes again.
    #[derive(Debug, Clone, Copy)]
    struct DecodedEntryCodec;

    const DECODED_ENTRY: crate::format_floor::DurableFormat =
        crate::format_floor::DurableFormat::new("fixture-entry", 4);

    impl PlaneJournalCodec for DecodedEntryCodec {
        fn encode_provisional(
            &self,
            input: &ProvisionalInput,
        ) -> Result<EncodedJournalState, JournalCodecError> {
            FixtureCodec.encode_provisional(input)
        }
        fn encode_dispatched(
            &self,
            input: &DispatchedInput,
        ) -> Result<EncodedJournalState, JournalCodecError> {
            FixtureCodec.encode_dispatched(input)
        }
        fn encode_rejection(
            &self,
            input: &RejectionInput,
        ) -> Result<EncodedJournalState, JournalCodecError> {
            FixtureCodec.encode_rejection(input)
        }
        fn encode_completion(
            &self,
            input: &CompletionInput,
        ) -> Result<EncodedJournalState, JournalCodecError> {
            FixtureCodec.encode_completion(input)
        }
        fn encode_reduced_terminal(
            &self,
            input: &ReducedTerminalInput,
        ) -> Result<EncodedJournalState, JournalCodecError> {
            FixtureCodec.encode_reduced_terminal(input)
        }
        fn encode_recovery_terminal(
            &self,
            input: &RecoveryTerminalInput,
        ) -> Result<EncodedJournalState, JournalCodecError> {
            FixtureCodec.encode_recovery_terminal(input)
        }
        fn entry_format(&self) -> Option<crate::format_floor::DurableFormat> {
            Some(DECODED_ENTRY)
        }
    }

    #[test]
    fn a_decoded_entry_format_is_floored_before_its_first_entry_is_written() {
        let directory = std::env::temp_dir().join(format!(
            "cerebellum-entry-floor-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let floor_directory = directory.join("floor");
        std::fs::create_dir_all(&floor_directory).unwrap();
        let floor_path = floor_directory.join("format-floor.json");
        let journal_path = directory.join("journal.json");
        let storage = FilesystemJournalStorage::new(&journal_path)
            .with_format_floor(crate::format_floor::FormatFloor::at(&floor_path));
        let config = JournalConfig {
            journal_retention_bytes: 1000,
            journal_max_entry_bytes: 100,
        };
        let mut journal =
            JournalBinding::new_without_policies(DecodedEntryCodec, config, storage.clone())
                .unwrap();
        // Opening writes no entry, so the entry format's floor is not raised.
        assert_eq!(
            crate::format_floor::read_floors(&floor_path)
                .unwrap()
                .get("fixture-entry"),
            None
        );

        journal.reserve(identity(), vec![1]).unwrap();
        assert_eq!(
            crate::format_floor::read_floors(&floor_path)
                .unwrap()
                .get("fixture-entry"),
            Some(&4)
        );

        // A journal whose floor becomes unwritable after it opened: the
        // entry's floor cannot be raised, so the entry is refused and the
        // journal is not written.
        let blocked_floor = directory.join("blocked");
        std::fs::create_dir_all(&blocked_floor).unwrap();
        let blocked_journal_path = directory.join("blocked-journal.json");
        let blocked = FilesystemJournalStorage::new(&blocked_journal_path).with_format_floor(
            crate::format_floor::FormatFloor::at(blocked_floor.join("format-floor.json")),
        );
        let mut blocked_journal =
            JournalBinding::new_without_policies(DecodedEntryCodec, config, blocked).unwrap();
        std::fs::remove_dir_all(&blocked_floor).unwrap();
        std::fs::write(&blocked_floor, b"now a file").unwrap();
        assert!(matches!(
            blocked_journal.reserve(identity(), vec![1]),
            Err(JournalError::StorageUnavailable)
        ));
        assert!(!blocked_journal_path.exists());
        assert_eq!(blocked_journal.next_sequence(), 1);

        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn attachments_use_compare_and_set_revisions() {
        let mut journal = binding();
        let handle = journal.reserve(identity(), vec![1]).unwrap();
        assert_eq!(
            journal.attach_obligation_material(handle, "slot", 0, vec![2]),
            Ok(1)
        );
        assert_eq!(
            journal.attach_obligation_material(handle, "slot", 0, vec![3]),
            Err(JournalError::AttachmentFailed)
        );
        assert_eq!(
            journal.attach_obligation_material(handle, "slot", 1, vec![3]),
            Ok(2)
        );
    }

    #[test]
    fn recovery_does_not_allocate_a_new_sequence() {
        let storage = InMemoryJournalStorage::new();
        let mut journal = JournalBinding::new_without_policies(
            FixtureCodec,
            JournalConfig {
                journal_retention_bytes: 1000,
                journal_max_entry_bytes: 100,
            },
            storage.clone(),
        )
        .unwrap();
        let handle = journal.reserve(identity(), vec![1]).unwrap();
        journal.arm_fault("commit_rejection", 1);
        journal
            .finalize_rejected(
                handle,
                RejectionMaterial {
                    rejection_material: vec![2],
                },
            )
            .unwrap_err();
        let next = journal.next_sequence();
        let outcomes = journal.recover_active();
        assert_eq!(outcomes[0].action_obligation_id, 1);
        assert_eq!(journal.next_sequence(), next);
        let reopened =
            JournalBinding::new_without_policies(FixtureCodec, journal.config(), storage).unwrap();
        assert_eq!(reopened.terminal_transitions(0).unwrap().len(), 1);
    }

    /// Recovering one record must leave its active neighbours active, durably,
    /// so a caller that could not settle a neighbour can retry it after a
    /// restart.
    #[test]
    fn recover_record_consumes_only_the_named_record() {
        let storage = InMemoryJournalStorage::new();
        let mut journal = JournalBinding::new_without_policies(
            FixtureCodec,
            JournalConfig {
                journal_retention_bytes: 1000,
                journal_max_entry_bytes: 100,
            },
            storage.clone(),
        )
        .unwrap();
        let first = journal.reserve(identity(), vec![1]).unwrap();
        let second = journal.reserve(identity(), vec![2]).unwrap();
        let first = first.action_obligation_id;
        let second = second.action_obligation_id;

        let outcome = journal.recover_record(second).expect("recover second");
        assert_eq!(outcome.action_obligation_id, second);
        assert_eq!(outcome.recovery_action, RecoveryAction::Cancelled);
        assert_eq!(journal.classify(second), None);
        assert_eq!(
            journal.classify(first),
            Some(RecoveryClassification::UnmarkedOrphan)
        );
        assert_eq!(journal.recover_record(second), None, "already consumed");

        let mut reopened =
            JournalBinding::new_without_policies(FixtureCodec, journal.config(), storage).unwrap();
        assert_eq!(
            reopened.classify(first),
            Some(RecoveryClassification::UnmarkedOrphan)
        );
        assert_eq!(reopened.classify(second), None);
        let remaining = reopened.recover_active();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].action_obligation_id, first);
    }

    #[test]
    fn ordinary_recovery_cancellation_still_writes_only_the_cancellation_transition() {
        let storage = InMemoryJournalStorage::new();
        let mut journal = JournalBinding::new_without_policies(
            FixtureCodec,
            JournalConfig {
                journal_retention_bytes: 4096,
                journal_max_entry_bytes: 1024,
            },
            storage.clone(),
        )
        .unwrap();
        let handle = journal.reserve(identity(), b"intent".to_vec()).unwrap();
        journal
            .attach_obligation_material(handle, "proof", 0, b"evidence".to_vec())
            .unwrap();
        let outcome = journal.recover_record(handle.sequence()).unwrap();
        assert_eq!(outcome.recovery_action, RecoveryAction::Cancelled);
        assert_eq!(
            serde_json::to_string(&storage.load().unwrap()).unwrap(),
            concat!(
                r#"{"next_sequence":2,"next_cursor":2,"entries":{},"reservations":{},"#,
                r#""transitions":[{"cursor":1,"action_obligation_id":1,"kind":"recovery_cancelled"}],"oversize_flag":false}"#
            )
        );
    }
}
