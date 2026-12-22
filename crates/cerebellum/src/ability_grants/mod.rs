//! Per-agent ability grants and the process-local counters used to settle them.

pub mod card_picks;
pub mod card_text;
mod catalog;
mod coverage;
pub(crate) mod invocation;
mod removal;
mod row;
mod scope_keys;
mod storage;
pub mod turn_on;

#[cfg(test)]
mod tests;

pub(crate) use catalog::{CatalogRowEffect, GrantPair};
pub use coverage::{AllowedReach, OutOfReach};
pub(crate) use invocation::{GuardRefusal, InvocationGuard};
pub use removal::{MissingAbility, NamedResolution};
pub use row::{AppReach, GrantRow, LinuxIdentity, MacosIdentity, Picks, Reach, WindowsIdentity};
pub(crate) use storage::ABILITY_GRANTS_FORMAT;

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, Weak};

use storage::Filesystem;

pub const STORE_FILE: &str = "ability-grants.json";

/// Validate a snapshot with the store's own strict decoder without opening it.
#[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
pub(crate) fn validate_store_snapshot(bytes: &[u8]) -> Result<(), StoreError> {
    Filesystem::validate_snapshot(bytes)
}

#[derive(Debug)]
pub enum StoreError {
    DataHomeUnavailable,
    Read(io::Error),
    Malformed(serde_json::Error),
    DuplicatePair,
    UnsupportedFormat(u64),
    Write(io::Error),
    RemovalOwed,
    CatalogCommitting,
    Poisoned,
}

impl StoreError {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::CatalogCommitting => "unavailable",
            _ => "ability_grants_unavailable",
        }
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Deserialize, serde::Serialize)]
pub(crate) struct Pair {
    pub(crate) agent_id: String,
    pub(crate) ability: String,
}

impl Pair {
    pub(crate) fn new(agent_id: &str, ability: &str) -> Self {
        Self {
            agent_id: agent_id.into(),
            ability: ability.into(),
        }
    }
}

impl From<&GrantRow> for Pair {
    fn from(row: &GrantRow) -> Self {
        Self::new(&row.agent_id, &row.ability)
    }
}

type Rows = BTreeMap<Pair, GrantRow>;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Stamp {
    pub generation: u64,
    pub removal_epoch: u64,
}

#[derive(Debug, Eq, PartialEq)]
pub struct Snapshot {
    pub row: Option<GrantRow>,
    pub stamp: Stamp,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessState {
    Granted,
    None,
}

impl AccessState {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::None => "none",
        }
    }
}

/// A completed mutation, returned after releasing the store lock. A `None`
/// state with `row_removed: false` is not an event: no row was removed.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct CommittedChange {
    pub agent_id: String,
    pub ability: String,
    pub state: AccessState,
    pub row_removed: bool,
}

pub(crate) enum GrantCommit {
    Saved(CommittedChange),
    Stale,
    Stopped,
}

impl CommittedChange {
    fn new(pair: Pair, state: AccessState, row_removed: bool) -> Self {
        Self {
            agent_id: pair.agent_id,
            ability: pair.ability,
            state,
            row_removed,
        }
    }
}

#[derive(Default)]
struct ProcessState {
    rows: Rows,
    generations: BTreeMap<Pair, u64>,
    removal_epochs: BTreeMap<String, u64>,
    removal_owed: BTreeMap<String, BTreeSet<String>>,
    offers: turn_on::Offers,
    invocations: BTreeMap<Pair, Vec<Weak<tokio::sync::Notify>>>,
    catalog_commit: Option<String>,
}

impl ProcessState {
    fn stamp(&self, pair: &Pair) -> Stamp {
        Stamp {
            generation: self.generations.get(pair).copied().unwrap_or_default(),
            removal_epoch: self
                .removal_epochs
                .get(&pair.ability)
                .copied()
                .unwrap_or_default(),
        }
    }

    fn bump(&mut self, pair: Pair) {
        let generation = self.generations.entry(pair.clone()).or_default();
        *generation = generation.wrapping_add(1);
        self.signal_invocations(|key| key == &pair);
    }

    fn signal_invocations(&mut self, matches: impl Fn(&Pair) -> bool) {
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

/// The lock serializes reading the current file, comparing stamps and committing
/// mutations. Keep one store per process. No event transport runs under the lock.
pub struct AbilityGrants {
    storage: Filesystem,
    machine_uuid: Option<String>,
    process: Mutex<ProcessState>,
    filings: Mutex<BTreeMap<Pair, Weak<tokio::sync::Mutex<()>>>>,
}

impl AbilityGrants {
    #[cfg(test)]
    pub(crate) fn load_count(&self) -> u64 {
        self.storage
            .loads
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// How many times the grant file was written, failed writes included.
    #[cfg(test)]
    pub(crate) fn save_count(&self) -> u64 {
        self.storage
            .saves
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Fail every later save just before the new file replaces the old one.
    #[cfg(test)]
    pub(crate) fn fail_saves(&mut self) {
        self.storage.fault = Some(storage::Fault::Rename);
    }

    pub(crate) fn in_memory() -> Self {
        Self {
            storage: Filesystem::in_memory(),
            machine_uuid: None,
            process: Mutex::default(),
            filings: Mutex::default(),
        }
    }

    pub fn production() -> Result<Self, StoreError> {
        let path = cerebellum_core::journal::journal_data_path(STORE_FILE)
            .map_err(|_| StoreError::DataHomeUnavailable)?;
        Ok(Self {
            storage: Filesystem::new(path),
            machine_uuid: crate::computer_grants::this_machine_uuid(),
            process: Mutex::default(),
            filings: Mutex::default(),
        })
    }

    /// Open against an explicit data home. The store does not touch the file
    /// until a row operation; a missing file is an empty store.
    pub fn at_data_home(data_home: &Path, machine_uuid: Option<String>) -> Self {
        let path = data_home
            .join("cortexkit")
            .join("cerebellum")
            .join("journal")
            .join(STORE_FILE);
        Self {
            storage: Filesystem::new(path),
            machine_uuid,
            process: Mutex::default(),
            filings: Mutex::default(),
        }
    }

    /// `at_data_home` for a file saved by `platform`, whichever system runs the test.
    #[cfg(test)]
    pub(crate) fn at_data_home_on(
        data_home: &Path,
        machine_uuid: Option<String>,
        platform: cerebellum_ability::Platform,
    ) -> Self {
        let mut store = Self::at_data_home(data_home, machine_uuid);
        store.storage.set_platform(platform);
        store
    }

    /// Read the pair without resolving the package. Rows with cleanup still
    /// owed are hidden, including from rechecks of a running invocation.
    pub fn snapshot(&self, agent_id: &str, ability: &str) -> Result<Snapshot, StoreError> {
        let mut state = self.lock()?;
        let stored = self.load_locked(&mut state)?;
        let pair = Pair::new(agent_id, ability);
        Ok(self.tracked_snapshot_locked(&mut state, &stored, &pair))
    }

    /// A snapshot whose pair a later catalog revoke or lock loss can find.
    /// Untracked pairs are skipped by invalidation, so the first call after a
    /// restart would keep running past a revoke that lands before its first check.
    fn tracked_snapshot_locked(
        &self,
        state: &mut ProcessState,
        stored: &Rows,
        pair: &Pair,
    ) -> Snapshot {
        let snapshot = self.snapshot_locked(state, stored, pair);
        // Track the pair before its caller can bind an invocation to this stamp.
        if snapshot.row.is_some() {
            state.generations.entry(pair.clone()).or_default();
        }
        snapshot
    }

    pub(crate) fn check_usable(&self) -> Result<(), StoreError> {
        self.load_locked(&mut *self.lock()?).map(drop)
    }

    fn snapshot_locked(&self, state: &ProcessState, stored: &Rows, pair: &Pair) -> Snapshot {
        let rows = if self.machine_uuid.is_some() {
            stored
        } else {
            &state.rows
        };
        Snapshot {
            row: rows
                .get(pair)
                .filter(|row| self.row_is_usable(state, row))
                .cloned(),
            stamp: state.stamp(pair),
        }
    }

    fn row_is_usable(&self, state: &ProcessState, row: &GrantRow) -> bool {
        row.machine_uuid == self.machine_uuid && !state.removal_owed.contains_key(&row.ability)
    }

    /// Rows for one agent on this machine, before checking coverage of a version.
    pub fn rows_for_agent(&self, agent_id: &str) -> Result<Vec<GrantRow>, StoreError> {
        let mut state = self.lock()?;
        let stored = self.load_locked(&mut state)?;
        let rows = if self.machine_uuid.is_some() {
            &stored
        } else {
            &state.rows
        };
        Ok(rows
            .values()
            .filter(|row| row.agent_id == agent_id && self.row_is_usable(&state, row))
            .cloned()
            .collect())
    }

    /// Save a validated Allow or grant if the pair and ability have not changed.
    /// The caller validates the offer, reach and picks before attempting to save.
    /// `Ok(None)` means the stamp is stale and nothing was written.
    pub fn compare_and_write(
        &self,
        row: GrantRow,
        expected: Stamp,
    ) -> Result<Option<CommittedChange>, StoreError> {
        let mut state = self.lock()?;
        self.compare_and_write_locked(&mut state, row, expected)
    }

    /// Settings grants must still own a live request once they acquire the
    /// store lock. A request can end while waiting for another writer.
    pub(crate) fn commit_settings_grant(
        &self,
        row: GrantRow,
        expected: Stamp,
        live: impl FnOnce() -> bool,
    ) -> Result<GrantCommit, StoreError> {
        let mut state = self.lock()?;
        self.commit_settings_grant_locked(&mut state, row, expected, live)
    }

    fn commit_settings_grant_locked(
        &self,
        state: &mut ProcessState,
        row: GrantRow,
        expected: Stamp,
        live: impl FnOnce() -> bool,
    ) -> Result<GrantCommit, StoreError> {
        if !live() {
            return Ok(GrantCommit::Stopped);
        }
        Ok(match self.compare_and_write_locked(state, row, expected)? {
            Some(change) => GrantCommit::Saved(change),
            None => GrantCommit::Stale,
        })
    }

    /// Save the rows of one settings request in a single replacement of the
    /// grant file, or save none of them. The rows name distinct pairs.
    ///
    /// `admit` runs under the store lock and may not reenter the store. It
    /// receives whether each row's stamp is stale, in the order given.
    /// `Ok(None)` means it declined or a stamp was stale: nothing was written.
    pub(crate) fn commit_settings_grants(
        &self,
        grants: Vec<(GrantRow, Stamp)>,
        admit: impl FnOnce(&[bool]) -> bool,
    ) -> Result<Option<Vec<CommittedChange>>, StoreError> {
        let mut state = self.lock()?;
        let stored = self.load_locked(&mut state)?;
        let stale: Vec<_> = grants
            .iter()
            .map(|(row, expected)| {
                let pair = Pair::from(row);
                // An ability still owed cleanup was removed after its stamp was taken.
                state.removal_owed.contains_key(&pair.ability) || state.stamp(&pair) != *expected
            })
            .collect();
        if !admit(&stale) || stale.contains(&true) {
            return Ok(None);
        }
        let rows = grants.into_iter().map(|(row, _)| row).collect();
        self.save_grants_locked(&mut state, stored, rows).map(Some)
    }

    fn compare_and_write_locked(
        &self,
        state: &mut ProcessState,
        row: GrantRow,
        expected: Stamp,
    ) -> Result<Option<CommittedChange>, StoreError> {
        let stored = self.load_locked(state)?;
        let pair = Pair::from(&row);
        if state.removal_owed.contains_key(&pair.ability) {
            return Err(StoreError::RemovalOwed);
        }
        if state.stamp(&pair) != expected {
            return Ok(None);
        }
        let mut changes = self.save_grants_locked(state, stored, vec![row])?;
        Ok(changes.pop())
    }

    /// Add rows whose stamps were already checked, in one write. The changes
    /// are in the order of `rows`.
    fn save_grants_locked(
        &self,
        state: &mut ProcessState,
        mut stored: Rows,
        mut rows: Vec<GrantRow>,
    ) -> Result<Vec<CommittedChange>, StoreError> {
        for row in &mut rows {
            row.machine_uuid.clone_from(&self.machine_uuid);
        }
        let pairs: Vec<_> = rows.iter().map(Pair::from).collect();
        let rows = pairs.iter().cloned().zip(rows);
        if self.machine_uuid.is_some() {
            stored.extend(rows);
            self.save_pairs_locked(state, &pairs, &stored)?;
        } else {
            state.rows.extend(rows);
        }
        Ok(pairs
            .into_iter()
            .map(|pair| {
                state.bump(pair.clone());
                CommittedChange::new(pair, AccessState::Granted, false)
            })
            .collect())
    }

    /// An absent pair still gets a new generation to invalidate an outstanding
    /// offer. A stored row is inert unless it belongs to this machine.
    /// Requests naming an ability use `revoke_named` to handle Removal first.
    pub fn revoke(
        &self,
        agent_id: &str,
        ability: &str,
    ) -> Result<Option<CommittedChange>, StoreError> {
        let mut state = self.lock()?;
        let mut stored = self.load_locked(&mut state)?;
        let pair = Pair::new(agent_id, ability);
        self.revoke_locked(&mut state, &mut stored, pair)
    }

    fn revoke_locked(
        &self,
        state: &mut ProcessState,
        stored: &mut Rows,
        pair: Pair,
    ) -> Result<Option<CommittedChange>, StoreError> {
        if state.removal_owed.contains_key(&pair.ability) {
            return Err(StoreError::RemovalOwed);
        }
        let removed = if self.machine_uuid.is_some() {
            let belongs_here = stored
                .get(&pair)
                .is_some_and(|row| row.machine_uuid == self.machine_uuid);
            if belongs_here {
                stored.remove(&pair);
                self.save_pairs_locked(state, std::slice::from_ref(&pair), stored)?;
            }
            belongs_here
        } else {
            state.rows.remove(&pair).is_some()
        };
        state.bump(pair.clone());
        if !removed && stored.contains_key(&pair) {
            return Ok(None);
        }
        Ok(Some(CommittedChange::new(pair, AccessState::None, removed)))
    }

    fn lock(&self) -> Result<MutexGuard<'_, ProcessState>, StoreError> {
        self.process.lock().map_err(|mut poisoned| {
            poisoned.get_mut().signal_invocations(|_| true);
            StoreError::Poisoned
        })
    }

    fn load_locked(&self, state: &mut ProcessState) -> Result<Rows, StoreError> {
        self.storage.load().inspect_err(|_| {
            // Unreadable bytes invalidate the file, not just the requested pair.
            state.signal_invocations(|_| true);
        })
    }

    fn save_pairs_locked(
        &self,
        state: &mut ProcessState,
        pairs: &[Pair],
        rows: &Rows,
    ) -> Result<(), StoreError> {
        self.storage.save(rows).inspect_err(|_| {
            // The waiter rechecks the old authority; a failed write did not change it.
            state.signal_invocations(|key| pairs.contains(key));
        })
    }
}
