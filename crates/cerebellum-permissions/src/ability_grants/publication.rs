//! The only way to change which ability grants are in force.
//!
//! A Windows app launch checks its invoking ability in full, then must
//! confirm, without waiting, that nothing changed before the launch can no
//! longer be undone. It compares a publication count that a writer holds from
//! before its durable change until the change in memory is complete.
//!
//! The rows, their stamps and the storage are private to this file, so every
//! change needs a `Publishing`, and a `Publishing` exists only while the count
//! is held. A new writer that skips the count does not compile.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Deref, DerefMut};
use std::sync::{Mutex, MutexGuard, PoisonError, Weak};
use std::{
    sync::TryLockError,
    time::{Duration, Instant},
};

use super::{mail_limit, storage::Filesystem, turn_on, Pair, Rows, Stamp, StoreError};
use crate::ability_catalog::reconcile::resolve::Absent;
use cerebellum_core::file_replace::ReplaceError;

pub(super) struct ProcessState {
    rows: Rows,
    generations: BTreeMap<Pair, u64>,
    removal_epochs: BTreeMap<String, u64>,
    /// Uninstalled abilities whose rows are not removed yet, with the agents
    /// that had offers.
    removal_owed: BTreeMap<Absent, BTreeSet<String>>,
    catalog_commit: Option<String>,
    /// Agents that no longer exist. No row is saved for them, and a row they
    /// still have allows nothing.
    ended: crate::deleted_fonso::EndedAgents,
    /// Pairs whose "off" notice is still owed because their withdrawal hasn't
    /// been confirmed, with the generation of the latest one. This is evidence
    /// for notices, not for authority or for confirming durability, so changing
    /// it needs no publication. It is lost when the process ends, and the
    /// notice with it.
    pub(super) unconfirmed_revokes: BTreeMap<Pair, u64>,
    pub(super) offers: turn_on::Offers,
    pub(super) invocations: BTreeMap<Pair, Vec<Weak<tokio::sync::Notify>>>,
    pub(super) mail: mail_limit::Limits,
}

impl ProcessState {
    fn new() -> Self {
        Self {
            rows: Rows::new(),
            generations: BTreeMap::new(),
            removal_epochs: BTreeMap::new(),
            removal_owed: BTreeMap::new(),
            catalog_commit: None,
            ended: Default::default(),
            unconfirmed_revokes: BTreeMap::new(),
            offers: turn_on::Offers::default(),
            invocations: BTreeMap::new(),
            mail: mail_limit::Limits::default(),
        }
    }

    /// The rows of a store without a machine identity, which are never saved.
    pub(super) fn rows(&self) -> &Rows {
        &self.rows
    }

    pub(super) fn stamp(&self, pair: &Pair) -> Stamp {
        Stamp {
            generation: self.generations.get(pair).copied().unwrap_or_default(),
            removal_epoch: self
                .removal_epochs
                .get(&pair.ability)
                .copied()
                .unwrap_or_default(),
        }
    }

    /// Owe the pair's "off" notice to the withdrawal that just advanced its
    /// generation. An earlier one can then no longer publish it.
    pub(super) fn owe_notice(&mut self, pair: Pair) -> u64 {
        let generation = self.stamp(&pair).generation;
        self.unconfirmed_revokes.insert(pair, generation);
        generation
    }

    /// Let a later catalog invalidation find `pair`. Its stamp does not change:
    /// an untracked pair already reads as generation zero.
    pub(super) fn track(&mut self, pair: &Pair) {
        self.generations.entry(pair.clone()).or_default();
    }

    pub(super) fn tracked(&self) -> impl Iterator<Item = &Pair> {
        self.generations.keys()
    }

    pub(super) fn removal_owed(&self, ability: &str) -> bool {
        self.removal_owed.contains_key(ability)
    }

    /// The proof that an earlier lookup gave for a removal that is still owed.
    pub(super) fn owed_removal(&self, ability: &str) -> Option<Absent> {
        let (uninstalled, _) = self.removal_owed.get_key_value(ability)?;
        Some(uninstalled.clone())
    }

    /// Whether a saved row for `pair` counts: no cleanup of its ability is owed,
    /// and its agent still exists. Every check of a permission asks this.
    pub(super) fn row_counts(&self, pair: &Pair) -> bool {
        !self.removal_owed(&pair.ability) && !self.ended(&pair.agent_id)
    }

    /// From here on no row of this agent counts and none is saved for it,
    /// because it no longer exists. Drops its open turn-on offers and lets its
    /// running calls check their permission again.
    pub(super) fn end_agent(&mut self, agent: &str) {
        self.ended.insert(agent);
        self.offers.remove_agent(agent);
        self.signal_invocations(|pair| pair.agent_id == agent);
    }

    /// The set of agents that no longer exist, for a check that can't wait for
    /// this state.
    #[cfg(any(windows, test, permission_fixtures))]
    pub(super) fn ended_agents(&self) -> crate::deleted_fonso::EndedAgents {
        self.ended.clone()
    }

    pub(super) fn ended(&self, agent: &str) -> bool {
        self.ended.contains(agent)
    }

    pub(super) fn catalog_commit(&self) -> Option<&str> {
        self.catalog_commit.as_deref()
    }

    pub(super) fn signal_invocations(&mut self, matches: impl Fn(&Pair) -> bool) {
        self.invocations.retain(|pair, signals| {
            signals.retain(|signal| {
                let Some(signal) = signal.upgrade() else {
                    return false;
                };
                if matches(pair) {
                    signal.notify_waiters();
                }
                true
            });
            !signals.is_empty()
        });
    }
}

pub(super) struct GrantCell {
    storage: Filesystem,
    process: Mutex<ProcessState>,
    /// Counts publications. Taken after `process`, and only by a writer or a
    /// launch: ordinary readers never wait for it.
    publications: Mutex<u64>,
    #[cfg(any(test, permission_fixtures))]
    pause_publication: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    #[cfg(all(any(test, permission_fixtures), mail_reviewed))]
    tell_wait: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl GrantCell {
    pub(super) fn new(storage: Filesystem) -> Self {
        Self {
            storage,
            process: Mutex::new(ProcessState::new()),
            publications: Mutex::default(),
            #[cfg(any(test, permission_fixtures))]
            pause_publication: Mutex::default(),
            #[cfg(all(any(test, permission_fixtures), mail_reviewed))]
            tell_wait: Mutex::default(),
        }
    }

    pub(super) fn share_ended_agents(&mut self, ended: crate::deleted_fonso::EndedAgents) {
        self.process
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .ended = ended;
    }

    /// The system whose saved store names this store uses.
    pub(super) fn platform(&self) -> cerebellum_ability::Platform {
        self.storage.platform()
    }

    pub(super) fn lock(&self) -> Result<MutexGuard<'_, ProcessState>, StoreError> {
        self.process.lock().map_err(|mut poisoned| {
            let state = poisoned.get_mut();
            state.signal_invocations(|_| true);
            drop(self.publish(state));
            StoreError::Poisoned
        })
    }

    /// Try without waiting, so a caller can give back its reply queue slot if
    /// another operation holds the store.
    pub(super) fn try_lock(&self) -> Option<MutexGuard<'_, ProcessState>> {
        self.process.try_lock().ok()
    }

    pub(super) fn process_unreadable(&self) -> bool {
        self.process.is_poisoned()
    }

    /// The state as soon as no one holds it, or `None` if that takes longer than
    /// `wait` or a holder panicked. It blocks the thread, so don't call it on a
    /// thread of the async runtime.
    pub(super) fn lock_within(&self, wait: Duration) -> Option<MutexGuard<'_, ProcessState>> {
        const BETWEEN_TRIES: Duration = Duration::from_millis(5);
        let started = Instant::now();
        loop {
            match self.process.try_lock() {
                Ok(state) => return Some(state),
                Err(TryLockError::Poisoned(_)) => return None,
                Err(TryLockError::WouldBlock) => {}
            }
            #[cfg(all(any(test, permission_fixtures), mail_reviewed))]
            if let Some(waits) = self.tell_wait.lock().unwrap().take() {
                let _ = waits.send(());
            }
            let left = wait.saturating_sub(started.elapsed());
            if left.is_zero() {
                return None;
            }
            std::thread::sleep(left.min(BETWEEN_TRIES));
        }
    }

    pub(super) fn load(&self, state: &mut ProcessState) -> Result<Rows, StoreError> {
        self.storage.load().inspect_err(|_| {
            // Unreadable bytes invalidate the file, not just the requested pair.
            state.signal_invocations(|_| true);
            drop(self.publish(state));
        })
    }

    /// Exclude a launch's final admission until the returned value is dropped,
    /// which also advances the count. Take it after any read. It borrows the
    /// locked state, so one thread cannot take it twice.
    pub(super) fn publish<'a>(&'a self, state: &'a mut ProcessState) -> Publishing<'a> {
        let count = self
            .publications
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        #[cfg(any(test, permission_fixtures))]
        if let Some((started, release)) = self.pause_publication.lock().unwrap().take() {
            let _ = started.send(());
            let _ = release.recv();
        }
        Publishing {
            storage: &self.storage,
            state,
            count,
        }
    }

    /// The number of publications so far. Waits for one in progress. `None` if
    /// the count is poisoned.
    #[cfg(any(windows, test, permission_fixtures))]
    pub(super) fn publication(&self) -> Option<u64> {
        self.publications.lock().ok().map(|count| *count)
    }

    /// Keep every publication out until the returned value is dropped, if none
    /// has started since `publication` was read. Never waits.
    #[cfg(any(windows, test, permission_fixtures))]
    pub(super) fn exclude_writers(&self, publication: u64) -> Option<impl Sized + '_> {
        let count = self.publications.try_lock().ok()?;
        (*count == publication).then_some(count)
    }
}

/// Write access to the grants. A failed write advances the count too.
pub(super) struct Publishing<'a> {
    storage: &'a Filesystem,
    state: &'a mut ProcessState,
    count: MutexGuard<'a, u64>,
}

impl Publishing<'_> {
    pub(super) fn save(&self, rows: &Rows) -> Result<(), ReplaceError> {
        self.storage.save(rows)
    }

    /// Make sure the file that was read, holding `rows`, survives a crash. On
    /// Windows this writes the same rows again.
    pub(super) fn confirm_survivor(&self, rows: &Rows) -> Result<(), StoreError> {
        self.storage.confirm_survivor(rows)
    }

    /// The rows in the file now, after a save whose result is uncertain.
    pub(super) fn visible_rows(&self) -> Result<Rows, StoreError> {
        self.storage.load()
    }

    pub(super) fn rows_mut(&mut self) -> &mut Rows {
        &mut self.state.rows
    }

    pub(super) fn bump(&mut self, pair: Pair) {
        let generation = self.state.generations.entry(pair.clone()).or_default();
        *generation = generation.wrapping_add(1);
        self.state.signal_invocations(|key| key == &pair);
    }

    /// Hide the uninstalled ability's rows until their cleanup is saved.
    /// `pending` are the agents that had offers for it.
    pub(super) fn owe_removal(&mut self, uninstalled: Absent, pending: BTreeSet<String>) {
        let ability = uninstalled.name();
        let epoch = self.state.removal_epochs.entry(ability.into()).or_default();
        *epoch = epoch.wrapping_add(1);
        self.state.signal_invocations(|key| key.ability == ability);
        self.state.removal_owed.insert(uninstalled, pending);
    }

    /// The ability's cleanup is saved. Returns the agents that had offers.
    pub(super) fn settle_removal(&mut self, ability: &str) -> BTreeSet<String> {
        self.state.removal_owed.remove(ability).unwrap_or_default()
    }

    pub(super) fn record_catalog_commit(&mut self, commit_id: &str) {
        self.state.catalog_commit = Some(commit_id.into());
    }
}

impl Deref for Publishing<'_> {
    type Target = ProcessState;
    fn deref(&self) -> &ProcessState {
        self.state
    }
}

impl DerefMut for Publishing<'_> {
    fn deref_mut(&mut self) -> &mut ProcessState {
        self.state
    }
}

impl Drop for Publishing<'_> {
    fn drop(&mut self) {
        *self.count = self.count.wrapping_add(1);
    }
}

#[cfg(any(test, permission_fixtures))]
impl GrantCell {
    pub(super) fn storage_mut(&mut self) -> &mut Filesystem {
        &mut self.storage
    }

    pub(super) fn load_count(&self) -> u64 {
        self.storage
            .loads
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(super) fn save_count(&self) -> u64 {
        self.storage
            .saves
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn is_locked(&self) -> bool {
        self.process.try_lock().is_err()
    }

    /// `waits` is told when `lock_within` next finds the state held.
    #[cfg(mail_reviewed)]
    pub(super) fn tell_next_wait(&self, waits: std::sync::mpsc::Sender<()>) {
        *self.tell_wait.lock().unwrap() = Some(waits);
    }

    /// The next publication signals `started` once it holds the count, then
    /// waits until `release` is dropped.
    pub(super) fn pause_next_publication(
        &self,
        started: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    ) {
        *self.pause_publication.lock().unwrap() = Some((started, release));
    }
}
