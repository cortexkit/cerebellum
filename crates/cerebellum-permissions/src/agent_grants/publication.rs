//! The only way to change which agent grants are in force.
//!
//! A Windows app launch checks its grants in full, then must confirm, without
//! waiting, that none of them changed before the launch can no longer be
//! undone. It compares a publication count that a writer holds from before its
//! first durable change until the change in memory is complete.
//!
//! The stored grants and the storage handle are private to this file, so every
//! change needs a `GrantWriter`, and a `GrantWriter` exists only while the
//! count is held. A new writer that skips the count does not compile.

use std::cell::Cell;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, MutexGuard};

use super::{
    lock, older_answers::WrittenRows, shared_rows::SharedRow, AgentGrant, AgentGrantStorage,
    AgentGrantStoreError, AgentGrantStoreState, GrantWriteDirection, GrantWriteFailure,
    PendingGrantHealth, Removals, WebsiteDeadline, WebsiteLeases,
};

pub(super) struct GrantCell {
    storage: Arc<dyn AgentGrantStorage>,
    state: Mutex<GrantState>,
    /// Counts changes. Taken after `state`, and only by a writer or a launch's
    /// final admission: listing and checking grants never waits for it.
    publications: Mutex<u64>,
}

type StoredGrants = Result<AgentGrantStoreState, AgentGrantStoreError>;

pub(super) struct GrantState {
    stored: StoredGrants,
    /// What `stored` becomes once an unconfirmed write has been reconciled.
    after_recovery: Option<AgentGrantStoreState>,
    /// Readers may end a lease that has run out. Issuing one needs a writer.
    pub(super) websites: WebsiteLeases,
    pub(super) removals: Removals,
    /// When the rows were written, for a removal that comes late.
    pub(super) written: WrittenRows,
    /// What signed records allow here. [`GrantWriter::save`] takes only the
    /// other list, so none of these can be written into its file.
    shared: Vec<SharedRow>,
}

impl GrantState {
    pub(super) fn stored(&self) -> &StoredGrants {
        &self.stored
    }

    /// The stored grants, together with the leases a reader may refresh.
    pub(super) fn stored_and_websites(&mut self) -> (&StoredGrants, &mut WebsiteLeases) {
        (&self.stored, &mut self.websites)
    }

    /// Every row of a signed record, also one that is paused.
    pub(super) fn shared(&self) -> &[SharedRow] {
        &self.shared
    }

    /// Every row that can allow something, from this computer's answers and
    /// from signed records. Nothing at all while the stored grants can't be
    /// read: a removal couldn't be saved then either.
    pub(super) fn counting(&self) -> Option<impl Iterator<Item = &AgentGrant>> {
        let stored = self.stored.as_ref().ok()?;
        Some(
            stored
                .grants
                .iter()
                .chain(self.shared.iter().filter_map(SharedRow::counting)),
        )
    }

    pub(super) fn after_recovery(&self) -> Option<&AgentGrantStoreState> {
        self.after_recovery.as_ref()
    }
}

impl GrantCell {
    pub(super) fn new(storage: Arc<dyn AgentGrantStorage>, stored: StoredGrants) -> Self {
        Self {
            storage,
            state: Mutex::new(GrantState {
                stored,
                after_recovery: None,
                websites: WebsiteLeases::default(),
                removals: Removals::default(),
                written: WrittenRows::default(),
                shared: Vec::new(),
            }),
            publications: Mutex::new(0),
        }
    }

    /// Read the grants. The returned state cannot change or save them.
    pub(super) fn lock(&self) -> MutexGuard<'_, GrantState> {
        lock(&self.state)
    }

    /// Lock the grants for a whole write, excluding a launch's final admission
    /// until the returned writer is dropped.
    pub(super) fn write(&self) -> GrantWriter<'_> {
        let state = lock(&self.state);
        GrantWriter {
            storage: self.storage.as_ref(),
            state,
            publications: HeldPublications(lock(&self.publications)),
            changed: Cell::new(false),
        }
    }

    pub(super) fn pending_health(&self) -> Option<PendingGrantHealth> {
        self.storage.pending_health()
    }

    /// The state without a lock. The caller owns the whole store, so no launch or
    /// other writer can be running.
    pub(super) fn get_mut(&mut self) -> &mut GrantState {
        self.state
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// End every temporary website permission.
    pub(super) fn clear_websites(&mut self) {
        self.get_mut().websites = WebsiteLeases::default();
    }

    /// The publication count that goes with `_state`, which the caller has
    /// locked and is reading.
    #[cfg(any(windows, test, permission_fixtures))]
    pub(super) fn publication(&self, _state: &MutexGuard<'_, GrantState>) -> u64 {
        *lock(&self.publications)
    }

    /// Keep every writer out until the returned value is dropped. `None` if a
    /// writer is working now or one panicked. Never waits.
    #[cfg(any(windows, test, permission_fixtures))]
    pub(super) fn exclude_writers(&self) -> Option<HeldPublications<'_>> {
        self.publications.try_lock().ok().map(HeldPublications)
    }
}

/// The publication count, locked. Only this file can create one or advance it.
pub(super) struct HeldPublications<'a>(MutexGuard<'a, u64>);

#[cfg(any(windows, test, permission_fixtures))]
impl HeldPublications<'_> {
    pub(super) fn count(&self) -> u64 {
        *self.0
    }
}

pub(super) struct GrantWriter<'a> {
    storage: &'a dyn AgentGrantStorage,
    state: MutexGuard<'a, GrantState>,
    publications: HeldPublications<'a>,
    /// Whether a change was attempted. A write that turns out to have nothing
    /// to do leaves the count alone, so it refuses no launch that starts later.
    changed: Cell<bool>,
}

impl GrantWriter<'_> {
    /// Save `next`, or let the storage reconcile an interrupted save. A failed
    /// save counts as a change too: the file may already differ.
    pub(super) fn save(
        &self,
        next: &AgentGrantStoreState,
        direction: GrantWriteDirection,
    ) -> Result<(), GrantWriteFailure> {
        if next.grants.iter().any(AgentGrant::is_shared) {
            return Err(GrantWriteFailure::NotReplaced(
                AgentGrantStoreError::WriteFailed {
                    detail: "a shared permission doesn't belong in this file".into(),
                },
            ));
        }
        self.changed.set(true);
        self.storage.save_with_recovery(next, direction)
    }

    /// Put `next` in force, after its save.
    pub(super) fn install(&mut self, next: AgentGrantStoreState) {
        self.changed.set(true);
        self.state.stored = Ok(next);
    }

    /// Put the rows of signed records in force, all at once and after their own
    /// file was saved. Returns whether anything changed.
    pub(super) fn install_shared(&mut self, rows: Vec<SharedRow>) -> bool {
        if self.state.shared == rows {
            return false;
        }
        self.changed.set(true);
        self.state.shared = rows;
        true
    }

    /// End those of these rows that count in the place of a signed permission. No file has
    /// them, so nothing is saved. Returns the ones that ended.
    pub(super) fn end_stand_ins(&mut self, ids: &[String]) -> Vec<String> {
        let state = &mut *self.state;
        let (stored, websites) = (&mut state.stored, &mut state.websites);
        let held = stored.as_mut().ok().or(state.after_recovery.as_mut());
        let mut ended = Vec::new();
        if let Some(held) = held {
            held.grants.retain(|row| {
                let ends = ids.contains(&row.id) && websites.is_stand_in(row);
                if ends {
                    ended.push(row.id.clone());
                }
                !ends
            });
        }
        for id in &ended {
            websites.end_stand_in(id);
        }
        if !ended.is_empty() {
            self.changed.set(true);
        }
        ended
    }

    pub(super) fn issue_websites(
        &mut self,
        rows: &[AgentGrant],
        written: &[String],
        deadline: Option<&WebsiteDeadline>,
        machine: Option<&str>,
    ) {
        self.changed.set(true);
        self.state
            .websites
            .publish(&self.publications, rows, written, deadline, machine);
    }

    /// Refuse every grant until `recover` reconciles the file, and keep the
    /// current grants for then.
    pub(super) fn suspend(&mut self, reason: AgentGrantStoreError) {
        self.changed.set(true);
        self.state.after_recovery = std::mem::replace(&mut self.state.stored, Err(reason)).ok();
    }

    /// Reconcile a suspended store. Returns whether its grants are in force
    /// again; `false` means the store was not suspended.
    pub(super) fn recover(&mut self) -> Result<bool, AgentGrantStoreError> {
        if self.state.after_recovery.is_none() {
            return Ok(false);
        }
        self.changed.set(true);
        self.storage.retry_recovery()?;
        let recovered = self.state.after_recovery.take();
        self.state.stored = Ok(recovered.expect("suspended grants"));
        Ok(true)
    }

    /// Remove the marker of a write whose outcome is already known and
    /// published, so no grant changes.
    pub(super) fn retry_cleanup(&self) -> Result<(), AgentGrantStoreError> {
        self.storage.retry_cleanup()
    }
}

impl Deref for GrantWriter<'_> {
    type Target = GrantState;
    fn deref(&self) -> &GrantState {
        &self.state
    }
}

impl DerefMut for GrantWriter<'_> {
    fn deref_mut(&mut self) -> &mut GrantState {
        &mut self.state
    }
}

impl Drop for GrantWriter<'_> {
    fn drop(&mut self) {
        if self.changed.get() {
            *self.publications.0 = self.publications.0.wrapping_add(1);
        }
    }
}
