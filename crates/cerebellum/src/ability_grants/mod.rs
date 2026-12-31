//! Per-agent ability grants and the process-local counters used to settle them.

pub mod card_picks;
pub mod card_text;
mod catalog;
mod coverage;
mod deleted;
pub(crate) mod invocation;
pub(crate) mod mail_limit;
mod publication;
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
pub use row::{
    AppCommandReach, AppReach, GrantRow, LinuxIdentity, MacosIdentity, Picks, Reach,
    WindowsIdentity,
};
pub(crate) use storage::ABILITY_GRANTS_FORMAT;

use cerebellum_ability::mail_address::same_mail_address;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock, Weak};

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
    AddressTaken {
        agent_id: String,
    },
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
            Self::AddressTaken { .. } => "address_taken",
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

/// The live rows of some abilities for every agent on this computer.
pub(crate) struct RowsForAbilities {
    pub(crate) rows: Vec<GrantRow>,
    /// The file has such a row that can't be told apart from another
    /// computer's, because this computer's id is unknown. It isn't in `rows`.
    pub(crate) may_miss_rows: bool,
}

pub(crate) enum GrantCommit {
    Saved(CommittedChange),
    Stale,
    Stopped,
}

enum GrantMailProof<'a> {
    Settings(Option<&'a mail_limit::SettingsMailProof>),
    TurnOn(Option<&'a mail_limit::AdmittedCall>),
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
    mail_answers: OnceLock<Box<dyn mail_limit::FreshAnswers>>,
    mail_disk: Option<mail_limit::Disk>,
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
            mail_answers: OnceLock::new(),
            mail_disk: None,
        }
    }

    pub fn production() -> Result<Self, StoreError> {
        let data_home =
            cerebellum_core::platform_dirs::data_home().ok_or(StoreError::DataHomeUnavailable)?;
        Ok(Self::at_data_home(
            &data_home,
            crate::computer_grants::this_machine_uuid(),
        ))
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
            mail_answers: OnceLock::new(),
            mail_disk: Some(mail_limit::Disk::new(data_home)),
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
    /// owed, and rows of an agent that no longer exists, are hidden, including
    /// from rechecks of a running invocation.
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
        row.machine_uuid == self.machine_uuid && state.row_counts(&Pair::from(row))
    }

    /// Check before asking the operator. The write repeats the check with the
    /// store locked, since another writer can save while the operator decides.
    pub(crate) fn mail_address_owner(
        &self,
        agent_id: &str,
        address: &str,
    ) -> Result<Option<String>, StoreError> {
        let mut state = self.lock()?;
        let stored = self.load_locked(&mut state)?;
        Ok(self
            .current_rows(&state, &stored)
            .values()
            .find(|row| row.agent_id != agent_id && self.owns_mail_address(row, address))
            .map(|row| row.agent_id.clone()))
    }

    /// The stored rows, or without a machine identity the rows kept in memory.
    fn current_rows<'a>(&self, state: &'a ProcessState, stored: &'a Rows) -> &'a Rows {
        if self.machine_uuid.is_some() {
            stored
        } else {
            state.rows()
        }
    }

    fn owns_mail_address(&self, row: &GrantRow, address: &str) -> bool {
        // Even a row currently shown as off cannot share an address: the disk
        // reader would reject the whole file, not just the two rows.
        row.machine_uuid == self.machine_uuid
            && row
                .picks
                .mail_address
                .as_deref()
                .is_some_and(|saved| same_mail_address(saved, address))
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

    /// Rows for every agent on this machine whose ability is `wanted`, all from
    /// one read of the store.
    pub(crate) fn rows_for_abilities(
        &self,
        wanted: impl Fn(&str) -> bool,
    ) -> Result<RowsForAbilities, StoreError> {
        let mut state = self.lock()?;
        let stored = self.load_locked(&mut state)?;
        let rows = self
            .current_rows(&state, &stored)
            .values()
            .filter(|row| wanted(&row.ability) && self.row_is_usable(&state, row))
            .cloned()
            .collect();
        let may_miss_rows =
            self.machine_uuid.is_none() && stored.values().any(|row| wanted(&row.ability));
        Ok(RowsForAbilities {
            rows,
            may_miss_rows,
        })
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
    #[cfg(test)]
    pub(crate) fn commit_settings_grant(
        &self,
        row: GrantRow,
        expected: Stamp,
        live: impl FnOnce() -> bool,
    ) -> Result<GrantCommit, StoreError> {
        let mut state = self.lock()?;
        self.commit_settings_grant_locked(&mut state, row, expected, live)
    }

    pub(crate) fn commit_settings_grant_checked(
        &self,
        row: GrantRow,
        expected: Stamp,
        mail: Option<&mail_limit::SettingsMailProof>,
        live: impl FnOnce() -> bool,
    ) -> Result<Result<GrantCommit, GuardRefusal>, StoreError> {
        let mut state = self.lock()?;
        if !live() {
            return Ok(Ok(GrantCommit::Stopped));
        }
        self.compare_and_write_checked(&mut state, row, expected, GrantMailProof::Settings(mail))
            .map(|result| {
                result.map(|change| match change {
                    Some(change) => GrantCommit::Saved(change),
                    None => GrantCommit::Stale,
                })
            })
    }

    #[cfg(test)]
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
    #[cfg(test)]
    pub(crate) fn commit_settings_grants(
        &self,
        grants: Vec<(GrantRow, Stamp)>,
        admit: impl FnOnce(&[bool]) -> bool,
    ) -> Result<Option<Vec<CommittedChange>>, StoreError> {
        self.commit_settings_grants_inner(grants, None, true, |stale, reasons| {
            let stale: Vec<_> = stale
                .iter()
                .zip(reasons)
                .map(|(stale, reason)| *stale || reason.is_some())
                .collect();
            admit(&stale)
        })
    }

    pub(crate) fn commit_settings_grants_checked(
        &self,
        grants: Vec<(GrantRow, Stamp)>,
        mail: Option<&mail_limit::SettingsMailProof>,
        admit: impl FnOnce(&[bool], &[Option<GuardRefusal>]) -> bool,
    ) -> Result<Option<Vec<CommittedChange>>, StoreError> {
        self.commit_settings_grants_inner(grants, mail, false, admit)
    }

    fn commit_settings_grants_inner(
        &self,
        grants: Vec<(GrantRow, Stamp)>,
        mail: Option<&mail_limit::SettingsMailProof>,
        legacy: bool,
        admit: impl FnOnce(&[bool], &[Option<GuardRefusal>]) -> bool,
    ) -> Result<Option<Vec<CommittedChange>>, StoreError> {
        let mut state = self.lock()?;
        let stored = self.load_locked(&mut state)?;
        let stale: Vec<_> = grants
            .iter()
            .map(|(row, expected)| {
                let pair = Pair::from(row);
                // An ability still owed cleanup was removed after its stamp was taken.
                state.removal_owed(&pair.ability)
                    || state.stamp(&pair) != *expected
                    || state.ended(&pair.agent_id)
            })
            .collect();
        let reasons: Vec<_> = grants
            .iter()
            .map(|(row, _)| {
                if legacy && mail_limit::broad(&row.reach) {
                    state.mail.entry_permit(&row.agent_id).err()
                } else {
                    Self::check_mail_grant(&state, row, GrantMailProof::Settings(mail)).err()
                }
            })
            .collect();
        if !admit(&stale, &reasons) || stale.contains(&true) || reasons.iter().any(Option::is_some)
        {
            return Ok(None);
        }
        let rows = grants.into_iter().map(|(row, _)| row).collect();
        self.save_grants_locked(&mut state, stored, rows).map(Some)
    }

    fn check_mail_grant(
        state: &ProcessState,
        row: &GrantRow,
        mail: GrantMailProof<'_>,
    ) -> Result<(), GuardRefusal> {
        if !mail_limit::broad(&row.reach) {
            return Ok(());
        }
        let refused = || state.mail.refusal(&row.agent_id);
        match mail {
            GrantMailProof::Settings(proof) => {
                proof.ok_or_else(refused)?.check(&state.mail, &row.agent_id)
            }
            GrantMailProof::TurnOn(call) => call
                .filter(|call| {
                    call.owner() == row.agent_id && tokio::time::Instant::now() < call.cutoff
                })
                .ok_or_else(refused)?
                .check(&state.mail),
        }
    }

    fn compare_and_write_checked(
        &self,
        state: &mut ProcessState,
        row: GrantRow,
        expected: Stamp,
        mail: GrantMailProof<'_>,
    ) -> Result<Result<Option<CommittedChange>, GuardRefusal>, StoreError> {
        let stored = self.load_locked(state)?;
        let pair = Pair::from(&row);
        if let Err(reason) = Self::check_mail_grant(state, &row, mail) {
            return Ok(Err(reason));
        }
        if state.removal_owed(&pair.ability) {
            return Err(StoreError::RemovalOwed);
        }
        if state.stamp(&pair) != expected || state.ended(&pair.agent_id) {
            return Ok(Ok(None));
        }
        let mut changes = self.save_grants_locked(state, stored, vec![row])?;
        Ok(Ok(changes.pop()))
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
        if state.stamp(&pair) != expected
            || state.ended(&pair.agent_id)
            || (mail_limit::broad(&row.reach) && state.mail.entry_permit(&row.agent_id).is_err())
        {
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
        for (pair, row) in pairs.iter().zip(&rows) {
            if let Some(address) = row.picks.mail_address.as_deref() {
                let owner = self
                    .current_rows(state, &stored)
                    .iter()
                    .filter(|(pair, _)| !pairs.contains(pair))
                    .chain(pairs.iter().zip(&rows).filter(|(other, _)| *other != pair))
                    .map(|(_, row)| row)
                    .find(|other| self.owns_mail_address(other, address));
                if let Some(owner) = owner {
                    if owner.agent_id == row.agent_id {
                        // Only the Mail Address ability writes an address.
                        // If another ability's row names one, never write an
                        // unreadable file or report that another agent owns it.
                        return Err(StoreError::Write(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "two grants have the same mail address",
                        )));
                    }
                    return Err(StoreError::AddressTaken {
                        agent_id: owner.agent_id.clone(),
                    });
                }
            }
        }
        let mut publishing = self.grants.publish(state);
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
    /// Requests naming an ability use `revoke_named_then` to handle Removal first.
    pub fn revoke(
        &self,
        agent_id: &str,
        ability: &str,
    ) -> Result<Option<CommittedChange>, StoreError> {
        self.revoke_then(agent_id, ability, |_| ())
            .map(|(change, ())| change)
    }

    /// Capture the affected Mail handoffs before releasing the process lock.
    pub(crate) fn revoke_then<T>(
        &self,
        agent_id: &str,
        ability: &str,
        capture: impl FnOnce(bool) -> T,
    ) -> Result<(Option<CommittedChange>, T), StoreError> {
        let mut state = self.lock()?;
        let mut stored = self.load_locked(&mut state)?;
        let pair = Pair::new(agent_id, ability);
        let (change, removed) = self.revoke_locked(&mut state, &mut stored, pair)?;
        Ok((change, capture(removed)))
    }

    fn revoke_locked(
        &self,
        state: &mut ProcessState,
        stored: &mut Rows,
        pair: Pair,
    ) -> Result<(Option<CommittedChange>, bool), StoreError> {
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
            return Ok((None, false));
        }
        // A pending notice can survive an earlier withdrawal of this row.
        // Only a fresh removal belongs to the press that made this call.
        Ok((
            Some(CommittedChange::new(
                pair,
                AccessState::None,
                removed || was_unconfirmed,
            )),
            removed,
        ))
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
