//! Carry live completion authority across coordinated journal snapshots.

use cerebellum_core::journal::{JournalError, JournalStorage, LifecycleState};

use super::super::{AuthorizedLaunchIntent, CoreDispatchCommitmentToken, DurableLaunchJournal};
use crate::browser_session::BrowserSessionTerminalOutcome;

pub(crate) struct SessionCommitment {
    intent: AuthorizedLaunchIntent,
    token: CoreDispatchCommitmentToken,
}

impl<S: JournalStorage> DurableLaunchJournal<S> {
    pub(crate) fn windows_session_commitment(
        &self,
        intent: &AuthorizedLaunchIntent,
    ) -> Option<SessionCommitment> {
        self.dispatched
            .get(&intent.launch_attempt_id)
            .copied()
            .map(|token| SessionCommitment {
                intent: intent.clone(),
                token,
            })
    }

    pub(crate) fn finish_windows_session(
        &mut self,
        commitment: &SessionCommitment,
        outcome: BrowserSessionTerminalOutcome,
    ) -> Result<(), JournalError> {
        let audit = self.read_attempt(commitment.token.sequence())?;
        let actual: AuthorizedLaunchIntent = serde_json::from_slice(&audit.descriptor_bytes)
            .map_err(|_| JournalError::CodecFailed)?;
        if actual != commitment.intent || audit.lifecycle != LifecycleState::Dispatched {
            return Err(JournalError::InvalidHandle);
        }
        self.dispatched
            .insert(actual.launch_attempt_id.clone(), commitment.token);
        self.finalize_session(&actual.launch_attempt_id, outcome)
    }

    /// Called only after the launch state machine proved no child could be
    /// running and rollback released the profile. No recovery basis is claimed.
    pub(crate) fn finish_windows_failed_launch(
        &mut self,
        holder: &str,
        attempt: &str,
    ) -> Result<(), JournalError> {
        if self.dispatched.contains_key(attempt) {
            return self
                .finalize_session(attempt, BrowserSessionTerminalOutcome::StartupIndeterminate);
        }
        for sequence in 1..self.core.next_sequence() {
            if self.core.classify(sequence).is_none() {
                continue;
            }
            let audit = self.read_attempt(sequence)?;
            let intent: AuthorizedLaunchIntent = serde_json::from_slice(&audit.descriptor_bytes)
                .map_err(|_| JournalError::CodecFailed)?;
            if intent.launch_attempt_id == attempt && intent.holder_id == holder {
                return self
                    .core
                    .recover_record_preserving_cancelled_evidence(sequence)
                    .map(|_| ())
                    .ok_or(JournalError::InvalidHandle);
            }
        }
        Ok(())
    }
}
