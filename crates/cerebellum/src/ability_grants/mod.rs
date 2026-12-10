//! Per-agent ability grants and the process-local counters used to settle them.

mod row;
mod storage;

#[cfg(test)]
mod tests;

pub use row::{AppReach, GrantRow, LinuxIdentity, MacosIdentity, Picks, Reach, WindowsIdentity};

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use storage::Filesystem;

pub const STORE_FILE: &str = "ability-grants.json";

#[derive(Debug)]
pub enum StoreError {
    DataHomeUnavailable,
    Read(io::Error),
    Malformed(serde_json::Error),
    DuplicatePair,
    UnsupportedFormat(u64),
    Write(io::Error),
    Poisoned,
}

impl StoreError {
    pub const fn code(&self) -> &'static str {
        "ability_grants_unavailable"
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Pair {
    agent_id: String,
    ability: String,
}

impl Pair {
    fn new(agent_id: &str, ability: &str) -> Self {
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessState {
    Granted,
    None,
}

/// A completed mutation, returned after releasing the store lock. A `None`
/// state with `row_removed: false` is not an event: no row was removed.
#[derive(Debug, Eq, PartialEq)]
pub struct CommittedChange {
    pub agent_id: String,
    pub ability: String,
    pub state: AccessState,
    pub row_removed: bool,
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
        let generation = self.generations.entry(pair).or_default();
        *generation = generation.wrapping_add(1);
    }
}

/// The lock serializes reading the current file, comparing stamps and committing
/// mutations. Keep one store per process. No event transport runs under the lock.
pub struct AbilityGrants {
    storage: Filesystem,
    machine_uuid: Option<String>,
    process: Mutex<ProcessState>,
}

impl AbilityGrants {
    pub fn production() -> Result<Self, StoreError> {
        let path = cerebellum_core::journal::journal_data_path(STORE_FILE)
            .map_err(|_| StoreError::DataHomeUnavailable)?;
        Ok(Self {
            storage: Filesystem::new(path),
            machine_uuid: crate::computer_grants::this_machine_uuid(),
            process: Mutex::default(),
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
        }
    }

    pub fn snapshot(&self, agent_id: &str, ability: &str) -> Result<Snapshot, StoreError> {
        let state = self.lock()?;
        let stored = self.storage.load()?;
        let pair = Pair::new(agent_id, ability);
        let rows = if self.machine_uuid.is_some() {
            &stored
        } else {
            &state.rows
        };
        Ok(Snapshot {
            row: rows
                .get(&pair)
                .filter(|row| row.machine_uuid == self.machine_uuid)
                .cloned(),
            stamp: state.stamp(&pair),
        })
    }

    /// Rows for one agent on this machine, before checking coverage of a version.
    pub fn rows_for_agent(&self, agent_id: &str) -> Result<Vec<GrantRow>, StoreError> {
        let state = self.lock()?;
        let stored = self.storage.load()?;
        let rows = if self.machine_uuid.is_some() {
            &stored
        } else {
            &state.rows
        };
        Ok(rows
            .values()
            .filter(|row| row.agent_id == agent_id && row.machine_uuid == self.machine_uuid)
            .cloned()
            .collect())
    }

    /// Save a validated Allow or grant if the pair and ability have not changed.
    /// The caller validates the offer, reach and picks before attempting to save.
    /// `Ok(None)` means the stamp is stale and nothing was written.
    pub fn compare_and_write(
        &self,
        mut row: GrantRow,
        expected: Stamp,
    ) -> Result<Option<CommittedChange>, StoreError> {
        let mut state = self.lock()?;
        let mut stored = self.storage.load()?;
        let pair = Pair::from(&row);
        if state.stamp(&pair) != expected {
            return Ok(None);
        }
        row.machine_uuid.clone_from(&self.machine_uuid);
        if self.machine_uuid.is_some() {
            stored.insert(pair.clone(), row);
            self.storage.save(&stored)?;
        } else {
            state.rows.insert(pair.clone(), row);
        }
        state.bump(pair.clone());
        Ok(Some(CommittedChange::new(
            pair,
            AccessState::Granted,
            false,
        )))
    }

    /// An absent pair still gets a new generation to invalidate an outstanding
    /// offer. A stored row is inert unless it belongs to this machine.
    pub fn revoke(
        &self,
        agent_id: &str,
        ability: &str,
    ) -> Result<Option<CommittedChange>, StoreError> {
        let mut state = self.lock()?;
        let mut stored = self.storage.load()?;
        let pair = Pair::new(agent_id, ability);
        let removed = if self.machine_uuid.is_some() {
            let belongs_here = stored
                .get(&pair)
                .is_some_and(|row| row.machine_uuid == self.machine_uuid);
            if belongs_here {
                stored.remove(&pair);
                self.storage.save(&stored)?;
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

    /// Drop all non-inert rows for an ability in one replacement. Advance the
    /// removal epoch even if nothing is dropped, so a pending grant is stale.
    pub fn remove_ability(&self, ability: &str) -> Result<Vec<CommittedChange>, StoreError> {
        let mut state = self.lock()?;
        let epoch = state.removal_epochs.entry(ability.into()).or_default();
        *epoch = epoch.wrapping_add(1);
        let mut stored = self.storage.load()?;
        let rows = if self.machine_uuid.is_some() {
            &mut stored
        } else {
            &mut state.rows
        };
        let mut removed = Vec::new();
        rows.retain(|pair, row| {
            if pair.ability != ability || row.machine_uuid != self.machine_uuid {
                return true;
            }
            removed.push(pair.clone());
            false
        });
        if self.machine_uuid.is_some() && !removed.is_empty() {
            self.storage.save(&stored)?;
        }
        Ok(removed
            .into_iter()
            .map(|pair| {
                state.bump(pair.clone());
                CommittedChange::new(pair, AccessState::None, true)
            })
            .collect())
    }

    fn lock(&self) -> Result<MutexGuard<'_, ProcessState>, StoreError> {
        self.process.lock().map_err(|_| StoreError::Poisoned)
    }
}
