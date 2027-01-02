//! Durable reservations and recovery for browser launches.
//!
//! The journal accounts for every retained record and stores launch payloads
//! as opaque bytes. Recovery and retention use the same state as the writer.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::identity::SessionKind;

use legacy_metadata::{SeverityInputs, SeverityRecord};
use step::{Accounting, Change, Eviction};

mod appended;
mod codec;
mod legacy_metadata;
mod origin;
mod plane_storage;
mod step;
mod storage;

pub use codec::{EncodedJournalState, JournalCodecError, PlaneJournalCodec};
pub use origin::{
    message_position_from_request_member, message_position_invalid_count, origin_invalid_count,
    CallOriginRecord, ComputerOrderRecord, ComputerOrdering, OriginCarrier,
};
pub use plane_storage::{JournalPersistence, PlaneJournalStorage};
pub use storage::{
    journal_data_path, FilesystemJournalStorage, InMemoryJournalStorage, JournalStorage,
    AUDIT_JOURNAL_FORMAT,
};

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
    /// Marks tool effects at the call site. Because the witness isn't stored,
    /// reloading a record cannot mark any live request.
    #[serde(skip)]
    pub witness: crate::dispatch_witness::DispatchWitness,
}

/// A positive capacity configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalConfig {
    pub journal_retention_bytes: u64,
    pub journal_max_entry_bytes: u64,
    /// Finished records and transitions only; active reservations use the total budget.
    pub journal_finished_history_bytes: u64,
}

impl JournalConfig {
    pub fn validate(self) -> Result<(), BindingError> {
        if self.journal_retention_bytes == 0
            || self.journal_max_entry_bytes == 0
            || self.journal_max_entry_bytes > self.journal_retention_bytes
            || self.journal_finished_history_bytes == 0
            || self.journal_finished_history_bytes > self.journal_retention_bytes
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
    #[cfg(any(test, feature = "test-support"))]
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
            #[cfg(any(test, feature = "test-support"))]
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

/// Durable terminal transition kinds.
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
    pub reason: Option<JournalReason>,
    pub recovery_supplied_terminal: bool,
}

/// A terminal change charged to retention, even when cancellation leaves no
/// entry. The cursor orders changes independently of reservation numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TerminalTransition {
    cursor: u64,
    action_obligation_id: u64,
    kind: TerminalKind,
}

/// The value returned by a successful reservation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReservationHandle {
    action_obligation_id: u64,
}

impl ReservationHandle {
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
    pub fn sequence(self) -> u64 {
        self.action_obligation_id
    }
}

/// Dispatch payload and the metadata carried with it in the stored record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DispatchMaterial {
    #[serde(with = "crate::serde_base64::bytes")]
    dispatch_material: Vec<u8>,
    severity_inputs: Option<SeverityInputs>,
    #[serde(with = "crate::serde_base64::bytes")]
    grant_decision: Vec<u8>,
    #[serde(with = "crate::serde_base64::optional_bytes")]
    governing_observation: Option<Vec<u8>>,
}

/// Opaque pre-dispatch rejection material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RejectionMaterial {
    #[serde(with = "crate::serde_base64::bytes")]
    rejection_material: Vec<u8>,
}

/// What an earlier build saved on a reservation right before the step that
/// ended or dispatched it. That step is one save now, so nothing writes a
/// marker any more, but a journal left by such a build still holds them and
/// recovery finishes what they announced.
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

/// Durable journal mechanics bound to one codec and storage.
pub struct JournalBinding<C, S = InMemoryJournalStorage> {
    codec: C,
    config: JournalConfig,
    storage: S,
    state: DurableState,
    sums: Accounting,
    #[cfg(any(test, feature = "test-support"))]
    fail_next_finalization: bool,
}

impl<C, S> JournalBinding<C, S>
where
    C: PlaneJournalCodec,
    S: JournalStorage,
{
    pub fn new(codec: C, config: JournalConfig, storage: S) -> Result<Self, BindingError> {
        config.validate()?;
        let mut state = storage.load().map_err(BindingError::Storage)?;
        if state.next_sequence == 0 {
            state = DurableState::fresh();
            storage.save(&state).map_err(BindingError::Storage)?;
        }
        // Reopening may find more history than the configured budget permits.
        let mut sums = Accounting::of(&state);
        let eviction = step::trim(&state, &sums, config);
        if !eviction.is_empty() {
            step::apply(
                &mut state,
                &mut sums,
                Change {
                    eviction,
                    ..Change::default()
                },
            );
            storage.save(&state).map_err(BindingError::Storage)?;
        }
        Ok(Self {
            codec,
            config,
            storage,
            state,
            sums,
            #[cfg(any(test, feature = "test-support"))]
            fail_next_finalization: false,
        })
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
        self.sums.retained()
    }

    pub fn active_reserved_bytes(&self) -> u64 {
        self.sums.reserved()
    }

    /// Reserve capacity through the codec's provisional representation.
    pub fn reserve(
        &mut self,
        identity: JournalIdentity,
        invocation_descriptor: Vec<u8>,
    ) -> Result<ReservationHandle, JournalError> {
        let action_obligation_id = self.state.next_sequence;
        let provisional = match self.encode(&invocation_descriptor) {
            Ok(encoded) => encoded,
            Err(error) => {
                self.skip_sequence(action_obligation_id);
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
        let Some(eviction) = self.make_room(0, charge) else {
            self.skip_sequence(action_obligation_id);
            return Err(JournalError::ReservationFailed);
        };
        self.commit(Change {
            next_sequence: Some(action_obligation_id.saturating_add(1)),
            reservations: vec![(action_obligation_id, reservation)],
            eviction,
            ..Change::default()
        })?;
        Ok(ReservationHandle {
            action_obligation_id,
        })
    }

    /// Commit the dispatch representation before an external side effect.
    pub fn commit_dispatched(
        &mut self,
        handle: ReservationHandle,
        payload: Vec<u8>,
        grant_decision: Vec<u8>,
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
        let encoded = self.encode(&payload)?;
        let old_charge = record.charge;
        let mut dispatched_record = record;
        dispatched_record.state = LifecycleState::Dispatched;
        dispatched_record.provisional = encoded;
        dispatched_record.dispatch = Some(DispatchMaterial {
            dispatch_material: payload,
            severity_inputs: None,
            grant_decision,
            governing_observation: None,
        });
        let dispatched_charge = refresh_reservation_charge(&mut dispatched_record)?;
        let eviction = self
            .make_room(old_charge, dispatched_charge)
            .ok_or(JournalError::ReservationFailed)?;
        self.commit(Change {
            reservations: vec![(sequence, dispatched_record)],
            eviction,
            ..Change::default()
        })?;
        Ok(DispatchCommitmentToken {
            action_obligation_id: sequence,
        })
    }

    /// Finalize a pre-dispatch rejection.
    pub fn finalize_rejected(
        &mut self,
        handle: ReservationHandle,
        payload: Vec<u8>,
    ) -> Result<(), JournalError> {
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
        let encoded = self.encode(&payload)?;
        self.finish(TerminalCommit {
            sequence,
            record,
            encoded,
            kind: TerminalKind::RejectedCommitted,
            reason: None,
            recovered: false,
        })
    }

    /// Finalize a committed dispatch. A failed write leaves the dispatched
    /// representation active for recovery.
    pub fn finalize_dispatched(
        &mut self,
        token: DispatchCommitmentToken,
        result: Vec<u8>,
    ) -> Result<(), JournalError> {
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
        if record.dispatch.is_none() {
            return Err(JournalError::InvalidHandle);
        }
        let encoded = self.encode(&result)?;
        #[cfg(any(test, feature = "test-support"))]
        if std::mem::take(&mut self.fail_next_finalization) {
            return Err(JournalError::FinalizationPending);
        }
        self.finish(TerminalCommit {
            sequence,
            record,
            encoded,
            kind: TerminalKind::FinalizedCommitted,
            reason: None,
            recovered: false,
        })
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
        let mut record = self
            .state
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
        let eviction = self
            .make_room(old_charge, new_charge)
            .ok_or(JournalError::AttachmentFailed)?;
        self.commit(Change {
            reservations: vec![(handle.action_obligation_id, record)],
            eviction,
            ..Change::default()
        })?;
        Ok(revision)
    }

    /// Identify the durable state of a reservation before attempting recovery.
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

    /// Terminalize exactly one active reservation, leaving every other active
    /// reservation untouched.
    ///
    /// A browser that may still be running must keep its reservation so the
    /// next start retries recovery, even when its neighbours can be consumed.
    /// `None` means the sequence is not active or could not be settled durably.
    pub fn recover_record(&mut self, sequence: u64) -> Option<RecoveryAction> {
        self.recover_record_with_cancelled_evidence(sequence, false)
    }

    /// Recover one reservation without discarding the audit evidence of a
    /// pre-dispatch cancellation. The reservation is still cancelled: this
    /// does not claim it reached dispatch. Other recovery paths are unchanged.
    pub fn recover_record_preserving_cancelled_evidence(
        &mut self,
        sequence: u64,
    ) -> Option<RecoveryAction> {
        self.recover_record_with_cancelled_evidence(sequence, true)
    }

    fn recover_record_with_cancelled_evidence(
        &mut self,
        sequence: u64,
        preserve_cancelled_evidence: bool,
    ) -> Option<RecoveryAction> {
        let classification = self.classify(sequence)?;
        let record = self.state.reservations.get(&sequence).cloned()?;
        match classification {
            RecoveryClassification::ProvisionalDispatched => {
                self.recover_dispatched(sequence, record)
            }
            RecoveryClassification::FailedRejection => self.recover_rejection(sequence, record),
            RecoveryClassification::UnmarkedOrphan | RecoveryClassification::FailedCommitment
                if preserve_cancelled_evidence =>
            {
                self.cancel_recovery_preserving_evidence(sequence, record)
            }
            RecoveryClassification::UnmarkedOrphan | RecoveryClassification::FailedCommitment => {
                self.cancel_recovery(sequence, record.charge)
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
                reason: None,
                recovery_supplied_terminal: false,
            });
        }
        Err(JournalError::ObligationUnknown)
    }

    /// Inject a finalization failure for the browser launch retry test.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn fail_next_finalization_for_test(&mut self) {
        self.fail_next_finalization = true;
    }

    /// Read the exact result bytes for browser launch round-trip tests.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn terminal_bytes_for_test(&self, sequence: u64) -> Option<&[u8]> {
        self.state
            .entries
            .get(&sequence)
            .map(|entry| entry.bytes.as_slice())
    }

    fn recover_dispatched(
        &mut self,
        sequence: u64,
        record: ReservationRecord,
    ) -> Option<RecoveryAction> {
        let dispatch = record.dispatch.as_ref()?;
        let encoded = self.encode(&dispatch.dispatch_material).ok()?;
        self.finish(TerminalCommit {
            sequence,
            record,
            encoded,
            kind: TerminalKind::RecoveryDispatchFinalized,
            reason: Some(JournalReason::InterruptedAfterDispatch),
            recovered: true,
        })
        .ok()?;
        Some(RecoveryAction::DispatchFinalized)
    }

    fn recover_rejection(
        &mut self,
        sequence: u64,
        record: ReservationRecord,
    ) -> Option<RecoveryAction> {
        let (payload, reason) = match record.marker.as_ref()? {
            ReservationMarker::Rejection(material) => {
                (material.rejection_material.as_slice(), None)
            }
            ReservationMarker::Reduced(reason) => (reason.as_str().as_bytes(), Some(*reason)),
            ReservationMarker::DispatchCommitment => return None,
        };
        let encoded = self.encode(payload).ok()?;
        self.finish(TerminalCommit {
            sequence,
            record,
            encoded,
            kind: TerminalKind::RecoveryRejectionCommitted,
            reason,
            recovered: true,
        })
        .ok()?;
        Some(RecoveryAction::RejectionCommitted)
    }

    fn cancel_recovery(&mut self, sequence: u64, charge: u64) -> Option<RecoveryAction> {
        let transition = self.next_transition(sequence, TerminalKind::RecoveryCancelled);
        let eviction = self.make_room(charge, transition.1)?;
        self.commit(Change {
            released: vec![sequence],
            transition: Some(transition),
            eviction,
            ..Change::default()
        })
        .ok()?;
        Some(RecoveryAction::Cancelled)
    }

    fn cancel_recovery_preserving_evidence(
        &mut self,
        sequence: u64,
        record: ReservationRecord,
    ) -> Option<RecoveryAction> {
        self.finish(TerminalCommit {
            sequence,
            encoded: record.provisional.clone(),
            record,
            kind: TerminalKind::RecoveryCancelled,
            reason: None,
            recovered: true,
        })
        .ok()?;
        Some(RecoveryAction::Cancelled)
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
            reason: entry.reason,
            recovery_supplied_terminal: entry.recovered,
        }
    }

    fn encode(&self, bytes: &[u8]) -> Result<EncodedJournalState, JournalError> {
        let first = self
            .codec
            .encode(bytes)
            .map_err(|_| JournalError::CodecFailed)?;
        let second = self
            .codec
            .encode(bytes)
            .map_err(|_| JournalError::CodecFailed)?;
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

    /// End a reservation with a terminal record and its transition.
    fn finish(&mut self, commit: TerminalCommit) -> Result<(), JournalError> {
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
        let mut terminal = TerminalRecord {
            identity: record.identity,
            invocation_descriptor: record.invocation_descriptor,
            bytes: encoded.durable_bytes,
            accounted_size: 0,
            codec_id: encoded.codec_version,
            kind,
            reason,
            severity_inputs,
            severity: None,
            attachments: record.attachments,
            recovered,
        };
        let terminal_charge = refresh_terminal_charge(&mut terminal)?;
        let transition = self.next_transition(sequence, terminal.kind);
        let eviction = self
            .make_room(record.charge, terminal_charge.saturating_add(transition.1))
            .ok_or(JournalError::ReservationFailed)?;
        self.commit(Change {
            released: vec![sequence],
            entries: vec![(sequence, terminal)],
            transition: Some(transition),
            eviction,
            ..Change::default()
        })
    }

    /// The transition that ends `sequence`, with its charge.
    fn next_transition(&self, sequence: u64, kind: TerminalKind) -> (TerminalTransition, u64) {
        let transition = TerminalTransition {
            cursor: self.state.next_cursor,
            action_obligation_id: sequence,
            kind,
        };
        (transition, step::transition_charge(&transition))
    }

    fn make_room(&self, freed: u64, needed: u64) -> Option<Eviction> {
        step::make_room(&self.state, &self.sums, freed, needed, self.config)
    }

    /// Use up a sequence number whose reservation was refused.
    fn skip_sequence(&mut self, sequence: u64) {
        let _ = self.commit(Change {
            next_sequence: Some(sequence.saturating_add(1)),
            ..Change::default()
        });
    }

    /// Make one step durable. The step is taken back when it can't be saved,
    /// so the state in memory never says more than the disk.
    fn commit(&mut self, change: Change) -> Result<(), JournalError> {
        let finished = change.transition.is_some();
        let undo = step::apply(&mut self.state, &mut self.sums, change);
        let history_undo =
            if finished && self.sums.finished() > self.config.journal_finished_history_bytes {
                let eviction = step::trim(&self.state, &self.sums, self.config);
                Some(step::apply(
                    &mut self.state,
                    &mut self.sums,
                    Change {
                        eviction,
                        ..Change::default()
                    },
                ))
            } else {
                None
            };
        if let Err(error) = self.save() {
            let next_sequence = self.state.next_sequence;
            if let Some(history_undo) = history_undo {
                history_undo.restore(&mut self.state);
            }
            undo.restore(&mut self.state);
            self.sums = Accounting::of(&self.state);
            if matches!(
                error,
                SaveError::Storage(StorageError::DirectorySync { .. })
            ) {
                // The new file is in place, so it already holds the refused
                // step. Its number stays used, and the state without the step
                // goes over it, or the next start would believe the step.
                self.state.next_sequence = next_sequence;
                let _ = self.save();
            }
            return Err(error.into());
        }
        Ok(())
    }

    fn save(&self) -> Result<(), SaveError> {
        // Raise the entry format's floor before saving. Otherwise an entry
        // could reach disk in a version the floor does not record, and staging
        // would accept a build that cannot read it.
        if let Some(format) = self.codec.entry_format() {
            self.raise_format_floor(format)?;
        }
        self.storage.save(&self.state).map_err(SaveError::Storage)
    }
}

/// Why a state wasn't saved.
enum SaveError {
    /// Refused before anything was written.
    Refused(JournalError),
    Storage(StorageError),
}

impl From<JournalError> for SaveError {
    fn from(error: JournalError) -> Self {
        Self::Refused(error)
    }
}

impl From<SaveError> for JournalError {
    fn from(error: SaveError) -> Self {
        match error {
            SaveError::Refused(error) => error,
            SaveError::Storage(_) => Self::StorageUnavailable,
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Debug, Clone, Copy)]
    pub(super) struct FixtureCodec;

    impl PlaneJournalCodec for FixtureCodec {
        fn encode(&self, bytes: &[u8]) -> Result<EncodedJournalState, JournalCodecError> {
            if bytes.is_empty() {
                return Err(JournalCodecError::DescriptorRefused);
            }
            Ok(EncodedJournalState {
                accounted_serialized_size: bytes.len() as u64,
                durable_bytes: bytes.to_vec(),
                codec_version: "fixture-v1".to_string(),
            })
        }

        fn entry_format(&self) -> Option<crate::format_floor::DurableFormat> {
            None
        }
    }

    pub(super) fn identity() -> JournalIdentity {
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

    fn binding() -> JournalBinding<FixtureCodec> {
        JournalBinding::new(
            FixtureCodec,
            JournalConfig {
                journal_retention_bytes: 1000,
                journal_finished_history_bytes: 1000,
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
            journal.finalize_rejected(handle, vec![2]).unwrap();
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
            assert!(entry_bytes + feed_bytes <= journal.config.journal_retention_bytes);
            assert_eq!(journal.retained_bytes(), entry_bytes + feed_bytes);
            let recent = journal.state.transitions.last().unwrap();
            assert_eq!(recent.action_obligation_id, sequence);
            assert_eq!(recent.cursor, sequence);
        }
        assert!(journal.state.transitions.len() < 200);
    }

    #[test]
    fn audit_cancelled_feed_is_bounded_without_terminal_records() {
        let mut journal = binding();
        for cursor in 1..=200 {
            let handle = journal.reserve(identity(), vec![1]).unwrap();
            assert_eq!(
                journal.recover_record(handle.sequence()),
                Some(RecoveryAction::Cancelled)
            );
            assert!(journal.state.entries.is_empty());
            let feed_bytes: u64 = journal
                .state
                .transitions
                .iter()
                .map(|transition| serde_json::to_vec(transition).unwrap().len() as u64)
                .sum();
            assert!(feed_bytes <= journal.config.journal_retention_bytes);
            assert_eq!(journal.state.transitions.last().unwrap().cursor, cursor);
        }
        let storage = journal.storage.clone();
        let reopened = JournalBinding::new(FixtureCodec, journal.config, storage).unwrap();
        assert_eq!(reopened.state.transitions.last().unwrap().cursor, 200);
        assert!(reopened.state.transitions.len() < 200);
    }

    #[test]
    fn codec_accounting_and_feed_are_durable() {
        let mut journal = binding();
        let handle = journal.reserve(identity(), vec![1]).unwrap();
        let token = journal.commit_dispatched(handle, vec![2], vec![]).unwrap();
        journal.finalize_dispatched(token, b"c:1".to_vec()).unwrap();
        let transitions = &journal.state.transitions;
        assert_eq!(transitions[0].action_obligation_id, 1);
        assert_eq!(transitions[0].cursor, 1);
        assert_eq!(journal.state.entries[&1].bytes, b"c:1");
    }

    /// The fixture codec with an entry format declared, standing in for a
    /// plane codec whose entries a reader decodes again.
    #[derive(Debug, Clone, Copy)]
    struct DecodedEntryCodec;

    const DECODED_ENTRY: crate::format_floor::DurableFormat =
        crate::format_floor::DurableFormat::new("fixture-entry", 4);

    impl PlaneJournalCodec for DecodedEntryCodec {
        fn encode(&self, bytes: &[u8]) -> Result<EncodedJournalState, JournalCodecError> {
            FixtureCodec.encode(bytes)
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
            journal_finished_history_bytes: 1000,
            journal_max_entry_bytes: 100,
        };
        let mut journal = JournalBinding::new(DecodedEntryCodec, config, storage.clone()).unwrap();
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
        let mut blocked_journal = JournalBinding::new(DecodedEntryCodec, config, blocked).unwrap();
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
        let mut journal = JournalBinding::new(
            FixtureCodec,
            JournalConfig {
                journal_retention_bytes: 1000,
                journal_finished_history_bytes: 1000,
                journal_max_entry_bytes: 100,
            },
            storage.clone(),
        )
        .unwrap();
        let handle = journal.reserve(identity(), vec![1]).unwrap();
        assert_eq!(
            journal.finalize_rejected(handle, vec![]),
            Err(JournalError::CodecFailed)
        );
        let next = journal.next_sequence();
        assert_eq!(
            journal.recover_record(handle.sequence()),
            Some(RecoveryAction::Cancelled)
        );
        assert_eq!(journal.next_sequence(), next);
        let reopened = JournalBinding::new(FixtureCodec, journal.config, storage).unwrap();
        assert_eq!(reopened.state.transitions.len(), 1);
        assert_eq!(reopened.state.transitions[0].action_obligation_id, 1);
    }

    /// Recovering one record must leave its active neighbours active, durably,
    /// so a caller that could not settle a neighbour can retry it after a
    /// restart.
    #[test]
    fn recover_record_consumes_only_the_named_record() {
        let storage = InMemoryJournalStorage::new();
        let mut journal = JournalBinding::new(
            FixtureCodec,
            JournalConfig {
                journal_retention_bytes: 1000,
                journal_finished_history_bytes: 1000,
                journal_max_entry_bytes: 100,
            },
            storage.clone(),
        )
        .unwrap();
        let first = journal.reserve(identity(), vec![1]).unwrap();
        let second = journal.reserve(identity(), vec![2]).unwrap();
        let first = first.action_obligation_id;
        let second = second.action_obligation_id;

        assert_eq!(
            journal.recover_record(second),
            Some(RecoveryAction::Cancelled)
        );
        assert_eq!(
            journal
                .state
                .transitions
                .last()
                .unwrap()
                .action_obligation_id,
            second
        );
        assert_eq!(journal.classify(second), None);
        assert_eq!(
            journal.classify(first),
            Some(RecoveryClassification::UnmarkedOrphan)
        );
        assert_eq!(journal.recover_record(second), None, "already consumed");

        let mut reopened = JournalBinding::new(FixtureCodec, journal.config, storage).unwrap();
        assert_eq!(
            reopened.classify(first),
            Some(RecoveryClassification::UnmarkedOrphan)
        );
        assert_eq!(reopened.classify(second), None);
        assert_eq!(
            reopened.active_reservation_sequences().collect::<Vec<_>>(),
            [first]
        );
        assert_eq!(
            reopened.recover_record(first),
            Some(RecoveryAction::Cancelled)
        );
    }

    #[test]
    fn ordinary_recovery_cancellation_still_writes_only_the_cancellation_transition() {
        let storage = InMemoryJournalStorage::new();
        let mut journal = JournalBinding::new(
            FixtureCodec,
            JournalConfig {
                journal_retention_bytes: 4096,
                journal_finished_history_bytes: 4096,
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
        assert_eq!(outcome, RecoveryAction::Cancelled);
        assert_eq!(
            serde_json::to_string(&storage.load().unwrap()).unwrap(),
            concat!(
                r#"{"next_sequence":2,"next_cursor":2,"entries":{},"reservations":{},"#,
                r#""transitions":[{"cursor":1,"action_obligation_id":1,"kind":"recovery_cancelled"}],"oversize_flag":false}"#
            )
        );
    }
}
