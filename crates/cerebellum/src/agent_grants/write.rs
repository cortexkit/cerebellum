use super::{
    row_identity::RowIndex, store_version, AgentGrant, AgentGrantStoreError, AgentGrantStoreState,
    AgentGrants, GrantState, GrantSubject, GrantWriteDirection, GrantWriteFailure, GrantWriter,
    PendingGrantHealth,
};

impl AgentGrants {
    /// Retry reconciliation on a write path, never on a grant lookup.
    pub(crate) fn resume_pending_write(&self) -> Result<(), AgentGrantStoreError> {
        self.recover_for_write(&mut self.state.write())
    }

    pub(super) fn recover_for_write(
        &self,
        state: &mut GrantWriter<'_>,
    ) -> Result<(), AgentGrantStoreError> {
        if state.recover()? {
            self.changed
                .send_modify(|version| *version = version.wrapping_add(1));
        }
        state.stored().as_ref().map_err(Clone::clone)?;
        let _ = state.removals.flush();
        let _ = super::lock(&self.app_approval_exceptions).flush();
        let result = state.retry_cleanup();
        self.refresh_durable_health(state);
        result
    }

    pub(super) fn save_transition(
        &self,
        state: &mut GrantWriter<'_>,
        next: &mut AgentGrantStoreState,
        answered: &[String],
    ) -> Result<(), AgentGrantStoreError> {
        let result = self.save_transition_locked(state, next, answered);
        self.refresh_durable_health(state);
        result
    }

    fn save_transition_locked(
        &self,
        state: &mut GrantWriter<'_>,
        next: &mut AgentGrantStoreState,
        answered: &[String],
    ) -> Result<(), AgentGrantStoreError> {
        use GrantWriteDirection::{Narrowing, Widening};
        let current = state.stored().as_ref().map_err(Clone::clone)?;
        next.version =
            store_version::version_to_save(current, next, answered, |row| self.is_durable(row));
        let (narrows, widens) = self.durable_changes(current, next);
        if !widens {
            if let Err(failure) = self.save_without_temporary(state, next, Narrowing) {
                let narrowed = self.narrowed_projection(current, next);
                return Err(self.failed_transition(state, failure, Some(narrowed)));
            }
            return Ok(());
        }
        if narrows {
            // Hold the state lock through both saves. If the second fails,
            // publish only the withdrawal, never the unconfirmed authority.
            let mut narrowed = self.narrowed_projection(current, next);
            if let Err(failure) = self.save_without_temporary(state, &mut narrowed, Narrowing) {
                return Err(self.failed_transition(state, failure, Some(narrowed)));
            }
            if let Err(failure) = self.save_without_temporary(state, next, Widening) {
                self.publish_withdrawal(state, narrowed);
                return Err(self.failed_transition(state, failure, None));
            }
            return Ok(());
        }
        self.save_without_temporary(state, next, Widening)
            .map_err(|failure| self.failed_transition(state, failure, None))
    }

    fn failed_transition(
        &self,
        state: &mut GrantWriter<'_>,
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
                state.suspend(fence);
                self.changed
                    .send_modify(|version| *version = version.wrapping_add(1));
                original
            }
        }
    }

    fn publish_withdrawal(&self, state: &mut GrantWriter<'_>, narrowed: AgentGrantStoreState) {
        state.issue_websites(&narrowed.grants, &[], None, self.machine_uuid.as_deref());
        state.install(narrowed);
        self.changed
            .send_modify(|version| *version = version.wrapping_add(1));
    }

    pub(crate) fn retry_cleanup_on_shutdown(&self) {
        let state = self.state.write();
        // Removing a marker that still needs reconciliation could expose an
        // unconfirmed grant. Shutdown retries only known-safe cleanup.
        let _ = state.retry_cleanup();
        self.refresh_durable_health(&state);
    }

    pub(crate) fn pending_recovery_remedy(&self) -> Option<&'static str> {
        matches!(
            self.state.pending_health(),
            Some(PendingGrantHealth::RecoveryRequired)
        )
        .then_some(super::PENDING_GRANT_RECOVERY_REMEDY)
    }

    /// Whether a change was interrupted, so that nothing can be read or changed before a
    /// restart has finished it.
    pub(crate) fn change_interrupted(&self) -> bool {
        self.pending_recovery_remedy().is_some()
    }

    pub(crate) fn store_error_detail(&self, error: &AgentGrantStoreError) -> String {
        match self.pending_recovery_remedy() {
            Some(remedy) => format!("{error}. {remedy}"),
            None => error.to_string(),
        }
    }

    pub(crate) fn note_durable_store_health(&self) {
        self.publish_durable_health(&self.state.lock());
    }

    fn refresh_durable_health(&self, state: &GrantState) {
        if self.reports_durable_health {
            self.publish_durable_health(state);
        }
    }

    fn publish_durable_health(&self, state: &GrantState) {
        let available = state.stored().is_ok();
        if available && self.machine_uuid.is_none() {
            return crate::computer_grants::note_durable_grant_store_without_identity();
        }
        crate::computer_grants::note_durable_grant_store_health(
            available,
            self.state.pending_health(),
        );
    }

    pub(super) fn durable_changes(
        &self,
        current: &AgentGrantStoreState,
        next: &AgentGrantStoreState,
    ) -> (bool, bool) {
        let loses_authority = |from: &AgentGrantStoreState, to: &AgentGrantStoreState| {
            let to = RowIndex::of(to);
            from.grants
                .iter()
                .filter(|row| self.is_durable(row))
                .any(|old| {
                    to.same_row(old)
                        .filter(|row| self.is_durable(row))
                        .is_none_or(|new| !covers_terms(new, old))
                })
        };
        (
            loses_authority(current, next),
            loses_authority(next, current),
        )
    }

    pub(super) fn narrowed_projection(
        &self,
        current: &AgentGrantStoreState,
        next: &AgentGrantStoreState,
    ) -> AgentGrantStoreState {
        let next_rows = RowIndex::of(next);
        let grants = current
            .grants
            .iter()
            .filter_map(|old| {
                let new = next_rows.same_row(old)?;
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
        row.expires_at_ms.is_none()
            || self
                .machine_uuid
                .as_deref()
                .is_some_and(|machine| machine != row.machine_uuid)
    }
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
