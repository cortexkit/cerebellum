//! Per-agent ability grants and the process-local counters used to settle them.

pub mod card_picks;
pub mod card_text;
mod catalog;
mod coverage;
pub(crate) mod invocation;
mod publication;
mod removal;
mod row;
mod scope_keys;
#[cfg(any(test, organizer_changes_reviewed))]
pub(crate) mod settings_save;
mod storage;
pub mod turn_on;

#[cfg(test)]
mod tests;

#[cfg(all(test, organizer_changes_reviewed))]
mod organizer_wiring_tests {
    // Saving a read grant from an approval card already takes the change-store
    // lock. Catalog commits can't edit built-in grants, and the attended test
    // driver uses a separate grant name. These routes still need wiring.
    const UNWIRED_ORGANIZER_MUTATIONS: &[&str] = &[
        "ability_access.grant (single and batch, commit only): s13",
        "ability_access.revoke: s13",
        "permissions.revoke and grant-revoke/v1 (standing rule ids): s14",
    ];

    #[test]
    fn keyed_build_has_no_unwired_organizer_mutations() {
        assert_eq!(UNWIRED_ORGANIZER_MUTATIONS, &[] as &[&str]);
    }
}

pub(crate) use catalog::{CatalogRowEffect, GrantPair};
pub use coverage::{AllowedReach, OutOfReach};
pub(crate) use invocation::{GuardRefusal, InvocationGuard};
pub use removal::{MissingAbility, NamedResolution};
pub use row::{
    AppCommandReach, AppReach, GrantRow, LinuxIdentity, MacosIdentity, Picks, Reach,
    WindowsIdentity,
};
pub(crate) use storage::ABILITY_GRANTS_FORMAT;

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, Weak};

use publication::{GrantCell, ProcessState, Publishing};
use storage::Filesystem;

use crate::private_content::ReplaceError;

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
    /// This computer's id is unknown, so a stored row can't be told apart from
    /// another computer's and can't be removed.
    MachineUnknown,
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

/// The lock serializes reading the current file, comparing stamps and committing
/// mutations. Keep one store per process. No event transport runs under the lock;
/// only the "off" notice of a Mail withdrawal is queued there, without waiting.
pub struct AbilityGrants {
    grants: GrantCell,
    machine_uuid: Option<String>,
    filings: Mutex<BTreeMap<Pair, Weak<tokio::sync::Mutex<()>>>>,
    #[cfg(any(test, organizer_changes_reviewed))]
    organizer_changes: Option<std::sync::Arc<crate::ability_changes::store::Store>>,
    #[cfg(test)]
    pub(crate) settings_save_probe: settings_save::Probe,
}

impl AbilityGrants {
    #[cfg(test)]
    pub(crate) fn load_count(&self) -> u64 {
        self.grants.load_count()
    }

    /// How many times the grant file was written, failed writes included.
    #[cfg(test)]
    pub(crate) fn save_count(&self) -> u64 {
        self.grants.save_count()
    }

    /// Fail every later save just before the new file replaces the old one.
    #[cfg(test)]
    pub(crate) fn fail_saves(&mut self) {
        self.grants.storage_mut().fault = Some(storage::Fault::Rename);
    }

    pub(crate) fn in_memory() -> Self {
        Self {
            grants: GrantCell::new(Filesystem::in_memory()),
            machine_uuid: None,
            filings: Mutex::default(),
            #[cfg(any(test, organizer_changes_reviewed))]
            organizer_changes: None,
            #[cfg(test)]
            settings_save_probe: Default::default(),
        }
    }

    pub fn production() -> Result<Self, StoreError> {
        let path = cerebellum_core::journal::journal_data_path(STORE_FILE)
            .map_err(|_| StoreError::DataHomeUnavailable)?;
        Ok(Self {
            grants: GrantCell::new(Filesystem::new(path)),
            machine_uuid: crate::computer_grants::this_machine_uuid(),
            filings: Mutex::default(),
            #[cfg(any(test, organizer_changes_reviewed))]
            organizer_changes: None,
            #[cfg(test)]
            settings_save_probe: Default::default(),
        })
    }

    #[cfg(any(test, organizer_changes_reviewed))]
    pub(crate) fn has_machine_identity(&self) -> bool {
        self.machine_uuid.is_some()
    }

    #[cfg(any(test, organizer_changes_reviewed))]
    pub(crate) fn with_organizer_changes(
        mut self,
        store: Option<std::sync::Arc<crate::ability_changes::store::Store>>,
    ) -> Self {
        self.organizer_changes = store;
        self
    }

    #[cfg(any(test, organizer_changes_reviewed))]
    fn organizer_ability(
        &self,
        name: &str,
    ) -> Option<crate::ability_changes::image::StoredAbility> {
        // Synthetic stores exercise the keyed path by attaching an isolated
        // change store, even on a platform without a native organizer reader.
        (self.has_machine_identity()
            && (cfg!(all(organizer_changes_reviewed, not(test)))
                || self.organizer_changes.is_some()))
        .then(|| crate::ability_changes::image::StoredAbility::for_grant(name))
        .flatten()
    }

    #[cfg(any(test, organizer_changes_reviewed))]
    fn reject_unguarded_organizer_write(&self, ability: &str) -> Result<(), StoreError> {
        if self.organizer_ability(ability).is_some() {
            return Err(Self::unguarded_organizer_write());
        }
        Ok(())
    }

    #[cfg(any(test, organizer_changes_reviewed))]
    fn unguarded_organizer_write() -> StoreError {
        StoreError::Write(io::Error::other(
            "organizer grant replacement requires a locked changes store",
        ))
    }

    /// Whether this computer can change items of this ability. Always false in
    /// a build that doesn't include the change operations.
    pub(crate) fn supports_changes(&self, _ability: &str) -> bool {
        #[cfg(any(test, organizer_changes_reviewed))]
        return self.organizer_changes_supported(_ability);
        #[cfg(not(any(test, organizer_changes_reviewed)))]
        false
    }

    /// Whether a confirmation has to say if the Fonso can only read this
    /// ability or can also make changes. That holds for Calendar, Contacts and
    /// Reminders in every build that includes the change operations, also on a
    /// computer that doesn't support changes.
    pub(crate) fn confirmation_states_changes(&self, _ability: &str) -> bool {
        #[cfg(any(test, organizer_changes_reviewed))]
        return self.is_organizer(_ability);
        #[cfg(not(any(test, organizer_changes_reviewed)))]
        false
    }

    /// [`Self::rows_for_agent`], with whether changes are on for each row. A
    /// stopped request may read the change store but not repair it.
    pub(crate) fn rows_with_changes(
        &self,
        agent_id: &str,
        _request_live: impl Fn() -> bool,
    ) -> Result<Vec<(GrantRow, bool)>, StoreError> {
        #[cfg(any(test, organizer_changes_reviewed))]
        return self.rows_and_opt_ins(agent_id, _request_live);
        #[cfg(not(any(test, organizer_changes_reviewed)))]
        Ok(self
            .rows_for_agent(agent_id)?
            .into_iter()
            .map(|row| (row, false))
            .collect())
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
            grants: GrantCell::new(Filesystem::new(path)),
            machine_uuid,
            filings: Mutex::default(),
            #[cfg(any(test, organizer_changes_reviewed))]
            organizer_changes: None,
            #[cfg(test)]
            settings_save_probe: Default::default(),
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
        store.grants.storage_mut().set_platform(platform);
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
            state.track(pair);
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
            state.rows()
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
        row.machine_uuid == self.machine_uuid && !state.removal_owed(&row.ability)
    }

    /// Rows for one agent on this machine, before checking coverage of a version.
    pub fn rows_for_agent(&self, agent_id: &str) -> Result<Vec<GrantRow>, StoreError> {
        let mut state = self.lock()?;
        let stored = self.load_locked(&mut state)?;
        let rows = if self.machine_uuid.is_some() {
            &stored
        } else {
            state.rows()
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
        #[cfg(any(test, organizer_changes_reviewed))]
        self.reject_unguarded_organizer_write(&row.ability)?;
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
        #[cfg(any(test, organizer_changes_reviewed))]
        self.reject_unguarded_organizer_write(&row.ability)?;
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
        #[cfg(any(test, organizer_changes_reviewed))]
        for (row, _) in &grants {
            self.reject_unguarded_organizer_write(&row.ability)?;
        }
        let mut state = self.lock()?;
        let stored = self.load_locked(&mut state)?;
        let stale: Vec<_> = grants
            .iter()
            .map(|(row, expected)| {
                let pair = Pair::from(row);
                // An ability still owed cleanup was removed after its stamp was taken.
                state.removal_owed(&pair.ability) || state.stamp(&pair) != *expected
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
        if state.removal_owed(&pair.ability) {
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
        let mut publishing = self.grants.publish(state);
        for row in &mut rows {
            row.machine_uuid.clone_from(&self.machine_uuid);
        }
        let pairs: Vec<_> = rows.iter().map(Pair::from).collect();
        let rows = pairs.iter().cloned().zip(rows);
        if self.machine_uuid.is_some() {
            stored.extend(rows);
            if let Err(error) = Self::save_pairs(&mut publishing, &pairs, &stored) {
                if matches!(error, ReplaceError::AfterRename(_)) {
                    Self::drop_notices_of_visible_grants(&mut publishing, &pairs);
                }
                return Err(error.into());
            }
        } else {
            publishing.rows_mut().extend(rows);
        }
        Ok(pairs
            .into_iter()
            .map(|pair| {
                // An "off" notice after this grant's own notice would be wrong.
                publishing.unconfirmed_revokes.remove(&pair);
                publishing.bump(pair.clone());
                CommittedChange::new(pair, AccessState::Granted, false)
            })
            .collect())
    }

    /// After an unconfirmed save, a grant that can be read back is in effect. An
    /// earlier withdrawal's "off" notice would then be wrong.
    fn drop_notices_of_visible_grants(publishing: &mut Publishing<'_>, pairs: &[Pair]) {
        if let Ok(visible) = publishing.visible_rows() {
            publishing
                .unconfirmed_revokes
                .retain(|pair, _| !(pairs.contains(pair) && visible.contains_key(pair)));
        }
    }

    /// An absent pair still gets a new generation to invalidate an outstanding
    /// offer. A stored row is inert unless it belongs to this machine.
    /// Requests naming an ability use `revoke_named` to handle Removal first.
    pub fn revoke(
        &self,
        agent_id: &str,
        ability: &str,
    ) -> Result<Option<CommittedChange>, StoreError> {
        self.revoke_then(agent_id, ability, || ())
            .map(|(change, ())| change)
    }

    /// Capture the affected Mail handoffs before releasing the process lock.
    pub(crate) fn revoke_then<T>(
        &self,
        agent_id: &str,
        ability: &str,
        capture: impl FnOnce() -> T,
    ) -> Result<(Option<CommittedChange>, T), StoreError> {
        let mut state = self.lock()?;
        let mut stored = self.load_locked(&mut state)?;
        let pair = Pair::new(agent_id, ability);
        let change = self.revoke_locked(&mut state, &mut stored, pair)?;
        Ok((change, capture()))
    }

    fn revoke_locked(
        &self,
        state: &mut ProcessState,
        stored: &mut Rows,
        pair: Pair,
    ) -> Result<Option<CommittedChange>, StoreError> {
        if state.removal_owed(&pair.ability) {
            return Err(StoreError::RemovalOwed);
        }
        let mut publishing = self.grants.publish(state);
        let removed = if self.machine_uuid.is_some() {
            let belongs_here = stored
                .get(&pair)
                .is_some_and(|row| row.machine_uuid == self.machine_uuid);
            if belongs_here {
                stored.remove(&pair);
                let pairs = std::slice::from_ref(&pair);
                if let Err(error) = Self::save_pairs(&mut publishing, pairs, stored) {
                    if matches!(error, ReplaceError::AfterRename(_)) {
                        publishing.owe_notice(pair);
                    }
                    return Err(error.into());
                }
            } else {
                publishing.confirm_survivor(stored)?;
            }
            belongs_here
        } else {
            publishing.rows_mut().remove(&pair).is_some()
        };
        publishing.bump(pair.clone());
        if self.machine_uuid.is_none() && stored.contains_key(&pair) {
            // Access is off in this run, but the stored row works again after
            // a start that can read the id, so the withdrawal isn't complete.
            if removed {
                publishing.owe_notice(pair);
            }
            return Err(StoreError::MachineUnknown);
        }
        let was_unconfirmed = publishing.unconfirmed_revokes.remove(&pair).is_some();
        if !removed && stored.contains_key(&pair) {
            return Ok(None);
        }
        Ok(Some(CommittedChange::new(
            pair,
            AccessState::None,
            removed || was_unconfirmed,
        )))
    }

    fn lock(&self) -> Result<MutexGuard<'_, ProcessState>, StoreError> {
        self.grants.lock()
    }

    fn load_locked(&self, state: &mut ProcessState) -> Result<Rows, StoreError> {
        self.grants.load(state)
    }

    fn save_pairs(
        publishing: &mut Publishing<'_>,
        pairs: &[Pair],
        rows: &Rows,
    ) -> Result<(), ReplaceError> {
        publishing.save(rows).inspect_err(|error| match error {
            // The new file may be visible, so every saved pair may have changed.
            // A checked invocation can otherwise issue based on a stamp whose
            // row was replaced, or survive a later grant with identical reach.
            ReplaceError::AfterRename(_) => {
                for pair in pairs {
                    publishing.bump(pair.clone());
                }
            }
            // The waiters recheck the old authority; this failure did not change it.
            ReplaceError::BeforeRename(_) => {
                publishing.signal_invocations(|key| pairs.contains(key));
            }
        })
    }
}
