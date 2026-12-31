//! Startup recovery for launches made with Windows' suspended, job-bound creator.

use cerebellum_core::journal::{
    BindingError, JournalStorage, ObligationAuditRecord, RecoveryClassification,
};
use cerebellum_windows::process::{observe_process_generation, ProcessGenerationLiveness};

use super::{
    refuse_newer_launch_record, AuthorizedLaunchIntent, BrowserLaunchRecoveryFailure as Failure,
    BrowserProcessGeneration, DurableLaunchJournal, LaunchAttestationRecord, LaunchByteEncoding,
    LaunchGenerationRecord, LaunchProfile, WindowsRecoveryBasis as Basis, ATTESTATION_SLOT,
    GENERATION_SLOT, LAUNCH_CODEC_VERSION, LAUNCH_RECOVERY_CLEAR_FORMAT,
    RECOVERY_CLEAR_FORMAT_VERSION, RECOVERY_CLEAR_SLOT,
};
use crate::profile_custody::{
    HolderId, KernelSupervisorLiveness, SupervisorGeneration, SupervisorLiveness,
    SupervisorLivenessProbe,
};
use serde::{Deserialize, Serialize};

#[cfg(windows_agent_browser_reviewed)]
pub(crate) mod live_journal;

/// Open and recover before publishing a Windows launch service. Both store
/// openers are lazy so an unreviewed build cannot touch either store. The caller
/// must serialize journal changes and hold custody coordination while opening
/// and recovering; the reader cannot infer exclusivity from either PID.
///
/// Releasing a claim must verify the exact recorded holder, and is idempotent
/// if that claim was already released. A pending attempt is not retaken or
/// rewritten: a live holder must keep its ownership, and an unknown holder
/// must never be treated as stale.
pub fn open_windows_startup<S: JournalStorage, C>(
    open_journal: impl FnOnce() -> Result<DurableLaunchJournal<S>, BindingError>,
    open_custody: impl FnOnce() -> Result<C, Failure>,
    release: impl FnMut(
        &mut C,
        &AuthorizedLaunchIntent,
    ) -> Result<(), super::OrphanProfileCustodyFailure>,
) -> Result<Option<WindowsStartup<S>>, Failure> {
    open_windows_startup_with_control(open_journal, open_custody, release, |_, _, generation| {
        generation.windows_filetime().is_some_and(|ticks| {
            observe_process_generation(generation.pid, ticks) == ProcessGenerationLiveness::Gone
        })
    })
}

pub(crate) fn open_windows_startup_with_control<S: JournalStorage, C>(
    open_journal: impl FnOnce() -> Result<DurableLaunchJournal<S>, BindingError>,
    open_custody: impl FnOnce() -> Result<C, Failure>,
    mut release: impl FnMut(
        &mut C,
        &AuthorizedLaunchIntent,
    ) -> Result<(), super::OrphanProfileCustodyFailure>,
    mut browser_gone: impl FnMut(&mut C, &AuthorizedLaunchIntent, BrowserProcessGeneration) -> bool,
) -> Result<Option<WindowsStartup<S>>, Failure> {
    // A reviewed build with launch admission disabled must still recover
    // sessions written before that admission was removed.
    if !cfg!(windows_agent_browser_reviewed) {
        return Ok(None);
    }
    let mut journal = open_journal().map_err(|_| Failure::JournalOpen)?;
    // Validate the entire active set before writing to either store.
    let attempts = active_attempts(&journal)?;
    let mut custody = open_custody()?;
    let mut pending = Vec::new();
    for attempt in attempts {
        let Some(basis) = attempt.clear.or_else(|| {
            attempt.prove(|generation| browser_gone(&mut custody, &attempt.intent, generation))
        }) else {
            pending.push(attempt.intent);
            continue;
        };
        if attempt.clear.is_none() {
            persist_basis(&mut journal, &attempt, basis)?;
        }
        if release(&mut custody, &attempt.intent).is_err() {
            if attempt.intent.profile.disposition == LaunchProfile::Capture {
                pending.push(attempt.intent);
                continue;
            }
            return Err(Failure::ProfileCustodyRelease {
                sequence: attempt.sequence,
            });
        }
        let recovered = journal
            .core
            .recover_record_preserving_cancelled_evidence(attempt.sequence)
            .ok_or(Failure::JournalTerminalization)?;
        if recovered == cerebellum_core::journal::RecoveryAction::Cancelled {
            let stage = match attempt.cut {
                Cut::IntentOnly => super::diagnostics::Stage::RECOVERY_BEFORE_GENERATION,
                Cut::Barred(_) | Cut::Inconsistent => {
                    super::diagnostics::Stage::RECOVERY_BEFORE_ATTESTATION
                }
            };
            stage.record();
        }
    }
    Ok(Some(WindowsStartup { journal, pending }))
}

pub struct WindowsStartup<S: JournalStorage> {
    pub journal: DurableLaunchJournal<S>,
    /// These exact reservations remain held; none earned a recovery basis.
    pub pending: Vec<AuthorizedLaunchIntent>,
}

/// Pre-intent stale-break evidence. Open a fresh, complete journal snapshot
/// while coordinating the replacement of this exact custody record. A failed
/// read cannot establish absence. The caller records the returned basis in
/// the replacing custody record before granting a new holder.
pub fn no_intent_basis<S: JournalStorage>(
    open_journal: impl FnOnce() -> Result<DurableLaunchJournal<S>, BindingError>,
    holder_id: &HolderId,
    holder: SupervisorGeneration,
) -> Result<Option<Basis>, Failure> {
    if !crate::browser_config::browser_build_admits() || !holder_is_gone(holder) {
        return Ok(None);
    }
    let journal = open_journal().map_err(|_| Failure::JournalOpen)?;
    let found = active_attempts(&journal)?
        .iter()
        .any(|attempt| attempt.intent.holder_id == holder_id.as_str());
    Ok((!found).then_some(Basis::NoIntentHolderGone))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cut {
    IntentOnly,
    Barred(BrowserProcessGeneration),
    Inconsistent,
}

impl Cut {
    fn basis_kind(self) -> Option<Basis> {
        match self {
            Self::IntentOnly => Some(Basis::NeverResumedHolderGone),
            Self::Barred(_) => Some(Basis::GenerationsGone),
            Self::Inconsistent => None,
        }
    }
}

struct Attempt {
    sequence: u64,
    intent: AuthorizedLaunchIntent,
    holder: SupervisorGeneration,
    cut: Cut,
    clear: Option<Basis>,
}

impl Attempt {
    fn prove(&self, browser_gone: impl FnOnce(BrowserProcessGeneration) -> bool) -> Option<Basis> {
        if !holder_is_gone(self.holder) {
            return None;
        }
        match self.cut {
            Cut::IntentOnly => Some(Basis::NeverResumedHolderGone),
            Cut::Barred(generation) => browser_gone(generation).then_some(Basis::GenerationsGone),
            Cut::Inconsistent => None,
        }
    }
}

fn holder_is_gone(holder: SupervisorGeneration) -> bool {
    KernelSupervisorLiveness.observe(holder) == SupervisorLiveness::NotLive
}

fn active_attempts<S: JournalStorage>(
    journal: &DurableLaunchJournal<S>,
) -> Result<Vec<Attempt>, Failure> {
    let mut attempts = Vec::new();
    let retained = 1..journal.core.next_sequence();
    for sequence in journal
        .core
        .active_reservation_sequences()
        .filter(|sequence| retained.contains(sequence))
    {
        let Some(classification) = journal.core.classify(sequence) else {
            continue;
        };
        let audit = journal
            .read_attempt(sequence)
            .map_err(|_| Failure::JournalRead { sequence })?;
        refuse_newer_launch_record(sequence, &audit)?;
        attempts.push(read_attempt(sequence, classification, &audit)?);
    }
    Ok(attempts)
}

#[cfg(windows_agent_browser_reviewed)]
#[doc(hidden)]
pub fn active_supervisors<S: JournalStorage>(
    journal: &DurableLaunchJournal<S>,
) -> Result<impl Iterator<Item = SupervisorGeneration>, Failure> {
    Ok(active_attempts(journal)?
        .into_iter()
        .map(|attempt| attempt.holder))
}

#[cfg(windows_agent_browser_reviewed)]
impl<S: JournalStorage> DurableLaunchJournal<S> {
    pub(crate) fn windows_has_unsettled_durable_profile(
        &self,
        project: &str,
    ) -> Result<bool, Failure> {
        Ok(active_attempts(self)?.iter().any(|attempt| {
            attempt.intent.route.agent_project_id == project
                && attempt.intent.profile.disposition
                    == LaunchProfile::Registry(
                        cerebellum_core::identity::ProfileDisposition::Durable,
                    )
        }))
    }

    /// An attachment can predate intent. Check all retained intents, not only
    /// the active set: a terminal record is still evidence that spawn was possible.
    pub(crate) fn windows_pre_intent(&self, holder: &str, attempt: Option<&str>) -> bool {
        if !active_attempts(self).is_ok_and(|attempts| {
            attempts
                .iter()
                .all(|attempt| !matches!(attempt.cut, Cut::Inconsistent))
        }) {
            return false;
        }
        (1..self.core.next_sequence()).all(|sequence| match self.read_attempt(sequence) {
            // A missing sequence below next_sequence may have been pruned.
            // A retention gap cannot prove the holder never committed intent.
            Err(_) => false,
            Ok(audit) => {
                refuse_newer_launch_record(sequence, &audit).is_ok()
                    && serde_json::from_slice::<AuthorizedLaunchIntent>(&audit.descriptor_bytes)
                        .is_ok_and(|intent| {
                            valid_windows_bytes(&intent)
                                && intent.holder_id != holder
                                && Some(intent.launch_attempt_id.as_str()) != attempt
                        })
            }
        })
    }
}

fn read_attempt(
    sequence: u64,
    classification: RecoveryClassification,
    audit: &ObligationAuditRecord,
) -> Result<Attempt, Failure> {
    let invalid = || Failure::InvalidIntent { sequence };
    let intent: AuthorizedLaunchIntent =
        serde_json::from_slice(&audit.descriptor_bytes).map_err(|_| invalid())?;
    let holder = intent
        .supervisor_generation
        .filter(|holder| holder.windows_filetime().is_some())
        .ok_or_else(invalid)?;
    if audit.codec_id != LAUNCH_CODEC_VERSION
        || intent.format_version != LAUNCH_CODEC_VERSION
        || intent.holder_id.is_empty()
        || intent.launch_attempt_id.is_empty()
        || !valid_windows_bytes(&intent)
    {
        return Err(invalid());
    }
    let cut = classify_cut(classification, audit, &intent);
    let mut clear = None;
    if let Some(bytes) = attachment(audit, RECOVERY_CLEAR_SLOT) {
        let record: RecoveryClear = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        if record.format_version != RECOVERY_CLEAR_FORMAT_VERSION
            || record.sequence != sequence
            || record.launch_attempt_id != intent.launch_attempt_id
            || record.holder_id != intent.holder_id
            || Some(record.basis) != cut.basis_kind()
        {
            return Err(invalid());
        }
        clear = Some(record.basis);
    }
    Ok(Attempt {
        sequence,
        intent,
        holder,
        cut,
        clear,
    })
}

fn valid_windows_bytes(intent: &AuthorizedLaunchIntent) -> bool {
    let vector = &intent.launch_vector;
    let even = |bytes: &[u8]| bytes.len().is_multiple_of(2);
    vector.encoding == Some(LaunchByteEncoding::Utf16le)
        && !vector.executable.is_empty()
        && even(&vector.executable)
        && vector.arguments.iter().all(|arg| even(arg))
        && vector
            .environment
            .iter()
            .all(|(name, value)| even(name) && even(value))
        && vector
            .lp_command_line
            .as_deref()
            .is_some_and(|line| !line.is_empty() && even(line))
        && !intent.profile.canonical_profile_path.is_empty()
        && even(&intent.profile.canonical_profile_path)
}

fn attachment<'a>(audit: &'a ObligationAuditRecord, slot: &str) -> Option<&'a [u8]> {
    audit
        .attachment_slots
        .iter()
        .find(|entry| entry.slot == slot)
        .map(|entry| entry.opaque_bytes.as_slice())
}

fn classify_cut(
    classification: RecoveryClassification,
    audit: &ObligationAuditRecord,
    intent: &AuthorizedLaunchIntent,
) -> Cut {
    match (
        attachment(audit, GENERATION_SLOT),
        attachment(audit, ATTESTATION_SLOT),
    ) {
        (None, None) if classification == RecoveryClassification::UnmarkedOrphan => Cut::IntentOnly,
        (Some(generation), Some(attestation)) => {
            let generation = serde_json::from_slice::<LaunchGenerationRecord>(generation);
            let attestation = serde_json::from_slice::<LaunchAttestationRecord>(attestation);
            match (generation, attestation) {
                (Ok(generation), Ok(attestation))
                    if generation.intent == *intent
                        && generation == attestation.generation
                        && generation.process_generation.windows_filetime().is_some()
                        && intent
                            .verified_executable_identity
                            .admits(&attestation.observed_executable_identity) =>
                {
                    Cut::Barred(generation.process_generation)
                }
                _ => Cut::Inconsistent,
            }
        }
        // An unreadable attachment is still an attachment. Its presence rules
        // out an intent with no attachments; it does not prove the child is gone.
        _ => Cut::Inconsistent,
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveryClear {
    format_version: String,
    sequence: u64,
    launch_attempt_id: String,
    holder_id: String,
    basis: Basis,
}

fn persist_basis<S: JournalStorage>(
    journal: &mut DurableLaunchJournal<S>,
    attempt: &Attempt,
    basis: Basis,
) -> Result<(), Failure> {
    let handle = journal
        .core
        .active_reservation_handle(attempt.sequence)
        .ok_or(Failure::JournalTerminalization)?;
    let bytes = serde_json::to_vec(&RecoveryClear {
        format_version: RECOVERY_CLEAR_FORMAT_VERSION.to_owned(),
        sequence: attempt.sequence,
        launch_attempt_id: attempt.intent.launch_attempt_id.clone(),
        holder_id: attempt.intent.holder_id.clone(),
        basis,
    })
    .map_err(|_| Failure::JournalTerminalization)?;
    journal
        .core
        .raise_format_floor(LAUNCH_RECOVERY_CLEAR_FORMAT)
        .map_err(|_| Failure::JournalTerminalization)?;
    journal
        .core
        .attach_obligation_material(handle, RECOVERY_CLEAR_SLOT, 0, bytes)
        .map_err(|_| Failure::JournalTerminalization)?;
    Ok(())
}

#[cfg(test)]
mod tests;
