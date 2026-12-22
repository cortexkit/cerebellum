use super::{
    lock, store_version, AgentGrant, AgentGrantStoreError, AgentGrantStoreState, AgentGrants,
    GrantState, GrantSubject, GrantWriteDirection, GrantWriteFailure, PendingGrantHealth,
};

impl AgentGrants {
    /// Retry reconciliation on a write path, never on a grant lookup.
    pub(crate) fn resume_pending_write(&self) -> Result<(), AgentGrantStoreError> {
        self.recover_for_write(&mut lock(&self.state))
    }

    pub(super) fn recover_for_write(
        &self,
        state: &mut GrantState,
    ) -> Result<(), AgentGrantStoreError> {
        if state.after_recovery.is_some() {
            self.storage.retry_recovery()?;
            state.stored = Ok(state.after_recovery.take().expect("fenced projection"));
            self.changed
                .send_modify(|version| *version = version.wrapping_add(1));
        }
        state.stored.as_ref().map_err(Clone::clone)?;
        let result = self.storage.retry_cleanup();
        self.refresh_durable_health(state);
        result
    }

    pub(super) fn save_transition(
        &self,
        state: &mut GrantState,
        next: &mut AgentGrantStoreState,
        answered: &[String],
    ) -> Result<(), AgentGrantStoreError> {
        let result = self.save_transition_locked(state, next, answered);
        self.refresh_durable_health(state);
        result
    }

    fn save_transition_locked(
        &self,
        state: &mut GrantState,
        next: &mut AgentGrantStoreState,
        answered: &[String],
    ) -> Result<(), AgentGrantStoreError> {
        use GrantWriteDirection::{Narrowing, Widening};
        let current = state.stored.as_ref().map_err(Clone::clone)?;
        next.version =
            store_version::version_to_save(current, next, answered, |row| self.is_durable(row));
        let (narrows, widens) = self.durable_changes(current, next);
        if !widens {
            if let Err(failure) = self.save_without_temporary_websites(next, Narrowing) {
                let narrowed = self.narrowed_projection(current, next);
                return Err(self.failed_transition(state, failure, Some(narrowed)));
            }
            return Ok(());
        }
        if narrows {
            // Hold the state lock through both saves. If the second fails,
            // publish only the withdrawal, never the unconfirmed authority.
            let mut narrowed = self.narrowed_projection(current, next);
            if let Err(failure) = self.save_without_temporary_websites(&mut narrowed, Narrowing) {
                return Err(self.failed_transition(state, failure, Some(narrowed)));
            }
            if let Err(failure) = self.save_without_temporary_websites(next, Widening) {
                self.publish_withdrawal(state, narrowed);
                return Err(self.failed_transition(state, failure, None));
            }
            return Ok(());
        }
        self.save_without_temporary_websites(next, Widening)
            .map_err(|failure| self.failed_transition(state, failure, None))
    }

    fn failed_transition(
        &self,
        state: &mut GrantState,
        failure: GrantWriteFailure,
        narrowed: Option<AgentGrantStoreState>,
    ) -> AgentGrantStoreError {
        match failure {
            GrantWriteFailure::NotReplaced(error) => error,
            GrantWriteFailure::Reconciled(error) => {
                if let Some(narrowed) = narrowed {
                    self.publish_withdrawal(state, narrowed);
                }
                error
            }
            GrantWriteFailure::Fenced { original, recovery } => {
                if let Some(narrowed) = narrowed {
                    self.publish_withdrawal(state, narrowed);
                }
                let fence = AgentGrantStoreError::Unreadable {
                    detail: format!("grant write requires recovery: {original}; {recovery}"),
                };
                state.after_recovery = std::mem::replace(&mut state.stored, Err(fence)).ok();
                self.changed
                    .send_modify(|version| *version = version.wrapping_add(1));
                original
            }
        }
    }

    fn publish_withdrawal(&self, state: &mut GrantState, narrowed: AgentGrantStoreState) {
        state
            .websites
            .publish(&narrowed.grants, &[], None, self.machine_uuid.as_deref());
        state.stored = Ok(narrowed);
        self.changed
            .send_modify(|version| *version = version.wrapping_add(1));
    }

    pub(crate) fn retry_cleanup_on_shutdown(&self) {
        let state = lock(&self.state);
        // Removing a marker that still needs reconciliation could expose an
        // unconfirmed grant. Shutdown retries only known-safe cleanup.
        let _ = self.storage.retry_cleanup();
        self.refresh_durable_health(&state);
    }

    pub(crate) fn pending_recovery_remedy(&self) -> Option<&'static str> {
        matches!(
            self.storage.pending_health(),
            Some(PendingGrantHealth::RecoveryRequired)
        )
        .then_some(super::PENDING_GRANT_RECOVERY_REMEDY)
    }

    pub(crate) fn store_error_detail(&self, error: &AgentGrantStoreError) -> String {
        match self.pending_recovery_remedy() {
            Some(remedy) => format!("{error}. {remedy}"),
            None => error.to_string(),
        }
    }

    pub(crate) fn note_durable_store_health(&self) {
        self.publish_durable_health(&lock(&self.state));
    }

    fn refresh_durable_health(&self, state: &GrantState) {
        if self.reports_durable_health {
            self.publish_durable_health(state);
        }
    }

    fn publish_durable_health(&self, state: &GrantState) {
        crate::computer_grants::note_durable_grant_store_health(
            state.stored.is_ok(),
            self.storage.pending_health(),
        );
    }

    fn durable_changes(
        &self,
        current: &AgentGrantStoreState,
        next: &AgentGrantStoreState,
    ) -> (bool, bool) {
        let loses_authority = |from: &AgentGrantStoreState, to: &AgentGrantStoreState| {
            from.grants
                .iter()
                .filter(|row| self.is_durable(row))
                .any(|old| {
                    same_row(to, old)
                        .filter(|row| self.is_durable(row))
                        .is_none_or(|new| !covers_terms(new, old))
                })
        };
        (
            loses_authority(current, next),
            loses_authority(next, current),
        )
    }

    fn narrowed_projection(
        &self,
        current: &AgentGrantStoreState,
        next: &AgentGrantStoreState,
    ) -> AgentGrantStoreState {
        let grants = current
            .grants
            .iter()
            .filter_map(|old| {
                let new = same_row(next, old)?;
                if !self.is_durable(old) {
                    // Keep an existing elapsed lease, but never issue a new one
                    // when the approval was not confirmed.
                    Some(old.clone())
                } else if !self.is_durable(new) {
                    None
                } else if covers_terms(old, new) {
                    Some(new.clone())
                } else if covers_terms(new, old) {
                    Some(old.clone())
                } else {
                    // Signature changes (or mixed scope changes) need a removal
                    // before installing the incomparable replacement.
                    None
                }
            })
            .collect();
        AgentGrantStoreState {
            // This can already hold a Browse row the answer is writing, and it
            // is what stays on disk if the save after it fails.
            version: next.version,
            grants,
        }
    }

    pub(super) fn is_durable(&self, row: &AgentGrant) -> bool {
        !row.temporary_website()
            || self
                .machine_uuid
                .as_deref()
                .is_some_and(|machine| machine != row.machine_uuid)
    }
}

fn same_row<'a>(state: &'a AgentGrantStoreState, row: &AgentGrant) -> Option<&'a AgentGrant> {
    state
        .grants
        .iter()
        .find(|other| other.id == row.id && other.same_identity(row))
}

/// Compare terms of one exact identity; never infer overlap across different
/// origins, holders, machines, or signers.
fn covers_terms(broader: &AgentGrant, narrower: &AgentGrant) -> bool {
    let covers_duration = match (broader.expires_at_ms, narrower.expires_at_ms) {
        (None, _) => true,
        (Some(a), Some(b)) => a >= b,
        (Some(_), None) => false,
    };
    covers_duration
        && match &broader.subject {
            GrantSubject::App(_) => {
                (!narrower.setting_issued() || broader.setting_issued())
                    && (broader.designated_requirement == narrower.designated_requirement
                        || narrower.designated_requirement.is_none())
            }
            GrantSubject::WholeComputer => true,
            _ => {
                broader.max_level >= narrower.max_level
                    && narrower
                        .hazards
                        .iter()
                        .all(|hazard| broader.hazards.contains(hazard))
            }
        }
}
