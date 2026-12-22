//! A settings save that includes Calendar, Contacts or Reminders on a computer
//! that can change their items.
//!
//! What the person confirms depends on three things that can move while they
//! are asked: whether this computer supports changes, the saved grants, and
//! whether changes are on. Each is captured before the confirmation.
//! [`AbilityGrants::recheck_settings_save`] compares them again while it holds
//! every lock a commit needs, and is the only way to build a [`CheckedSave`].

use std::sync::MutexGuard;

use cerebellum_ability::changes::target::GrantGeneration;

use super::{
    AbilityGrants, CommittedChange, GrantRow, Pair, ProcessState, Rows, Stamp, StoreError,
};
use crate::ability_changes::{
    image::StoredAbility,
    store::{LoadError, LockedStore, StoreState},
};

/// What a save asks for one ability whose items this computer can change, and
/// what held when the save was checked.
#[derive(Clone, Copy)]
#[allow(dead_code, reason = "The commit doesn't write these abilities yet")]
pub(crate) struct OrganizerItem {
    /// Whether the Fonso may make changes afterwards.
    pub(crate) changes: bool,
    /// The save only turns changes off or drops picks, so it was checked
    /// against the saved row and never read the live places.
    pub(crate) pure_withdrawal: bool,
    /// The live opt-in captured before the confirmation. `None` when changes
    /// were off.
    pub(crate) generation: Option<GrantGeneration>,
}

/// One ability of a settings save: the row to write and the grant stamp
/// captured before the confirmation.
pub(crate) struct SaveItem {
    pub(crate) row: GrantRow,
    pub(crate) stamp: Stamp,
    /// `None` for an ability this computer couldn't change when the save was
    /// checked.
    pub(crate) organizer: Option<OrganizerItem>,
}

/// A confirmed save whose captured facts all still hold. It keeps every commit
/// lock, so nothing can change before [`Self::commit`] is done with it.
#[allow(dead_code, reason = "The commit doesn't write these abilities yet")]
pub(crate) struct CheckedSave<'a, Live> {
    grants: &'a AbilityGrants,
    /// The catalog's serving guard, for a batch that also has an installed
    /// ability.
    serving: Option<&'a MutexGuard<'a, ()>>,
    /// The store state the person was told about.
    captured: StoreState,
    changes: LockedStore<'a, Live>,
    state: MutexGuard<'a, ProcessState>,
    stored: Rows,
    items: Vec<SaveItem>,
}

impl<Live: Fn() -> bool> CheckedSave<'_, Live> {
    /// Write the save. Until this is implemented it refuses every save, as any
    /// other write of these grants without a withdrawal is refused, and writes
    /// nothing.
    ///
    /// The finished commit has to work in this order, with one write per step
    /// for the whole batch:
    ///
    /// 1. Durably remove the opt-ins and standing rules of every organizer
    ///    item whose grant row will be written, live or dead. If the captured
    ///    store state is unreadable, empty the store instead.
    /// 2. Save the grant rows of all items.
    /// 3. Save a new opt-in, with a new generation and bound to its saved row,
    ///    for every organizer item that asks for changes.
    ///
    /// An organizer item whose picks and changes already match its live opt-in
    /// is left out of all three. A failed step 1 writes nothing later. Only
    /// after the last write, and with all these locks released, may the save
    /// wait for changes that were already handed to the helper.
    pub(crate) fn commit(self) -> Result<Vec<CommittedChange>, StoreError> {
        #[cfg(test)]
        self.grants
            .settings_save_probe
            .reached
            .lock()
            .unwrap()
            .push((self.captured, self.items));
        Err(AbilityGrants::unguarded_organizer_write())
    }
}

/// Lets tests watch and influence a settings save.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Probe {
    /// Every save that reached the commit.
    pub(crate) reached: std::sync::Mutex<Vec<(StoreState, Vec<SaveItem>)>>,
    /// Makes this computer stop supporting changes.
    pub(crate) unsupported: std::sync::atomic::AtomicBool,
}

/// The live opt-in of this grant row. A store that can't be read, or a
/// withdrawal that isn't saved yet, leaves changes off.
fn opted_in<Live: Fn() -> bool>(
    changes: &LockedStore<'_, Live>,
    row: Option<&GrantRow>,
) -> Option<GrantGeneration> {
    row.and_then(|row| changes.live_opt_in(row).ok().flatten())
}

impl AbilityGrants {
    pub(super) fn organizer_changes_supported(&self, ability: &str) -> bool {
        #[cfg(test)]
        if self
            .settings_save_probe
            .unsupported
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return false;
        }
        self.organizer_changes.is_some() && self.organizer_ability(ability).is_some()
    }

    pub(super) fn is_organizer(&self, ability: &str) -> bool {
        (cfg!(all(organizer_changes_reviewed, not(test))) || self.organizer_changes.is_some())
            && StoredAbility::for_grant(ability).is_some()
    }

    /// The state of the change store and the live opt-in of this saved row.
    /// `Ok(None)` when this computer doesn't support changing the ability.
    pub(crate) fn capture_changes(
        &self,
        ability: &str,
        saved: Option<&GrantRow>,
        request_live: impl Fn() -> bool,
    ) -> Result<Option<(StoreState, Option<GrantGeneration>)>, LoadError> {
        let Some(store) = self
            .organizer_changes
            .as_ref()
            .filter(|_| self.organizer_changes_supported(ability))
        else {
            return Ok(None);
        };
        let changes = store.load(request_live)?;
        Ok(Some((changes.state(), opted_in(&changes, saved))))
    }

    /// The rows of one agent with whether changes are on for each, read
    /// together under both locks.
    pub(super) fn rows_and_opt_ins(
        &self,
        agent_id: &str,
        request_live: impl Fn() -> bool,
    ) -> Result<Vec<(GrantRow, bool)>, StoreError> {
        let changes = self
            .organizer_changes
            .as_ref()
            .and_then(|store| store.load(request_live).ok());
        let rows = self.rows_for_agent(agent_id)?;
        Ok(rows
            .into_iter()
            .map(|row| {
                let on = changes
                    .as_ref()
                    .is_some_and(|changes| opted_in(changes, Some(&row)).is_some());
                (row, on)
            })
            .collect())
    }

    /// Whether a save needs [`Self::recheck_settings_save`]: it has an ability
    /// this computer could change when it was checked, or can change now.
    pub(crate) fn needs_organizer_recheck(&self, items: &[SaveItem]) -> bool {
        items.iter().any(|item| {
            item.organizer.is_some() || self.organizer_changes_supported(&item.row.ability)
        })
    }

    /// Take the change store and then the grant store, and compare what was
    /// captured before the confirmation with what holds now. The caller already
    /// holds the catalog's serving guard, if the save needs it.
    ///
    /// `admit` receives whether each item changed, in the order given, and may
    /// not reenter either store. `Ok(None)` means that it declined, that an
    /// item changed or that the request stopped; nothing was written.
    pub(crate) fn recheck_settings_save<'a, Live: Fn() -> bool>(
        &'a self,
        serving: Option<&'a MutexGuard<'a, ()>>,
        captured: Option<StoreState>,
        items: Vec<SaveItem>,
        request_live: Live,
        admit: impl FnOnce(&[bool]) -> bool,
    ) -> Result<Option<CheckedSave<'a, Live>>, StoreError> {
        let store = self
            .organizer_changes
            .as_ref()
            .ok_or_else(Self::unguarded_organizer_write)?;
        let changes = match store.load(request_live) {
            Ok(changes) => changes,
            Err(LoadError::Stopped) => return Ok(None),
            Err(LoadError::Unavailable) => return Err(StoreError::Poisoned),
        };
        let mut state = self.lock()?;
        let stored = self.load_locked(&mut state)?;
        let captured = captured.filter(|captured| captured.matches_confirmation(changes.state()));
        let changed: Vec<_> = items
            .iter()
            .map(|item| {
                let pair = Pair::from(&item.row);
                // An ability still owed cleanup was removed after its stamp was taken.
                if state.removal_owed(&pair.ability) || state.stamp(&pair) != item.stamp {
                    return true;
                }
                let supported = self.organizer_changes_supported(&pair.ability);
                let Some(organizer) = &item.organizer else {
                    return supported;
                };
                let row = self.snapshot_locked(&state, &stored, &pair).row;
                !supported
                    || captured.is_none()
                    || opted_in(&changes, row.as_ref()) != organizer.generation
            })
            .collect();
        if !admit(&changed) || changed.contains(&true) {
            return Ok(None);
        }
        Ok(captured.map(|captured| CheckedSave {
            grants: self,
            serving,
            captured,
            changes,
            state,
            stored,
            items,
        }))
    }
}
