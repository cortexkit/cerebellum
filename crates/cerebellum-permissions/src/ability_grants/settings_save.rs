//! A settings save or removal of a grant for Calendar, Contacts or Reminders on
//! a computer that can change their items.
//!
//! What the person confirms depends on three things that can move while they
//! are asked: whether this computer supports changes, the saved grants, and
//! whether changes are on. Each is captured before the confirmation. A save
//! that only takes something away asks nobody, but these three can still move
//! between its check and its commit, so they are captured for it too.
//! [`AbilityGrants::with_checked_settings_save`] compares them again while it holds
//! every lock a commit needs, and is the only way to build a [`CheckedSave`].

use std::{collections::BTreeSet, sync::MutexGuard};

use cerebellum_ability::changes::target::GrantGeneration;

use super::{
    mail_limit::{self, SettingsMailProof},
    AbilityGrants, CommittedChange, GrantRow, GuardRefusal, Pair, ProcessState, Rows, Stamp,
    StoreError,
};
use crate::ability_catalog::reconcile::Serving;
use crate::ability_changes::{
    image::StoredAbility,
    store::{withdrawals::Drain, LoadError, LockedStore, StoreState},
};

/// What a save asks for one ability whose items this computer can change, and
/// what held when the save was checked.
#[derive(Clone, Copy)]
pub(crate) struct OrganizerItem {
    /// Whether the Fonso may make changes afterwards.
    pub(crate) changes: bool,
    /// The live opt-in captured before the confirmation. `None` when changes
    /// were off.
    pub(crate) generation: Option<GrantGeneration>,
}

/// One ability of a settings save: the row to write and the grant stamp
/// captured before the confirmation.
#[cfg_attr(any(test, permission_fixtures), derive(Clone))]
pub(crate) struct SaveItem {
    pub(crate) row: GrantRow,
    pub(crate) stamp: Stamp,
    /// `None` for an ability this computer couldn't change when the save was
    /// checked.
    pub(crate) organizer: Option<OrganizerItem>,
}

/// A save whose captured facts all still hold. It keeps every commit lock, so
/// nothing can change before [`Self::commit`] is done with it.
pub(crate) struct CheckedSave<'a, Live> {
    grants: &'a AbilityGrants,
    /// The catalog's serving guard, for a batch that also has an installed
    /// ability.
    serving: Option<&'a Serving<'a>>,
    /// The store state the person was told about.
    captured: StoreState,
    changes: LockedStore<'a, Live>,
    state: MutexGuard<'a, ProcessState>,
    stored: Rows,
    items: Vec<SaveItem>,
}

/// What became of a [`CheckedSave`].
#[must_use = "a save may still have to wait for changes that already started"]
pub enum SettingsSave {
    Saved(SavedAccess),
    /// The old opt-ins couldn't be durably removed, so no grant was written.
    /// Until a later removal, recovery or emptying of the change store is
    /// durable, the store refuses the changes this save had to withdraw.
    Unconfirmed,
}

/// A save whose grant rows are written. All its locks are released.
pub struct SavedAccess {
    /// The rows that were written. An ability whose access and opt-in already
    /// matched the request has none.
    pub(crate) rows: Vec<CommittedChange>,
    /// For each item, whether the Fonso can make changes now. `None` for an
    /// ability without that choice.
    pub(crate) changes: Vec<Option<bool>>,
    pub(crate) settling: Settling,
}

/// What a save still has to settle before its reply may confirm it.
pub struct Settling(WaitFor);

enum WaitFor {
    /// The changes that were already handed to the helper.
    Handoffs(Drain),
    /// A new opt-in failed to save and couldn't be proven absent. The change
    /// store refuses every change until it has finished that write.
    OptInUnknown,
}

/// What the settings reply can now confirm.
pub enum SaveSettlement {
    Settled,
    HandoffUnsettled,
    OptInUnknown,
}

impl Settling {
    pub async fn wait(self) -> SaveSettlement {
        use crate::ability_changes::store::withdrawals::Settlement;
        match self.0 {
            WaitFor::OptInUnknown => SaveSettlement::OptInUnknown,
            WaitFor::Handoffs(drain) => match drain.wait().await {
                Settlement::Settled => SaveSettlement::Settled,
                Settlement::Unsettled => SaveSettlement::HandoffUnsettled,
            },
        }
    }
}

impl SavedAccess {
    pub fn into_parts(self) -> (Vec<CommittedChange>, Vec<Option<bool>>, Settling) {
        (self.rows, self.changes, self.settling)
    }
}

/// A pre-confirmation view of one organizer item and the state it would replace.
pub struct CapturedChange {
    ability: String,
    state: StoreState,
    item: OrganizerItem,
}

impl CapturedChange {
    pub fn gives_nothing(&self) -> bool {
        let turns_on = self.item.changes && self.item.generation.is_none();
        !turns_on && !self.state.needs_emptying()
    }

    pub fn withdraws_all_changes(&self) -> bool {
        self.state.needs_emptying()
    }
}

pub enum CaptureError {
    Stopped,
    Unavailable,
    ChangesRequired,
    NewerWriter,
}

/// The immutable row proposals and captured organizer state of one save.
pub struct CapturedSave {
    pub(super) items: Vec<SaveItem>,
    pub(super) state: Option<StoreState>,
}

impl<Live: Fn() -> bool> CheckedSave<'_, Live> {
    /// Write the save in three steps, each with one write for all items:
    ///
    /// 1. Durably remove the opt-ins and standing rules of every organizer
    ///    item whose grant row will be written, live or dead. If the change
    ///    store is unreadable, empty it instead.
    /// 2. Save the grant rows.
    /// 3. Save a new opt-in, bound to its saved row, for every organizer item
    ///    that asks for changes.
    ///
    /// An organizer item whose picks and changes already match its live opt-in
    /// is left out of all three, so nothing that relies on it is withdrawn. A
    /// failed step 1 writes nothing later. An error means that step 2 failed;
    /// changes then stay off for the items step 1 handled.
    pub(crate) fn commit(self) -> Result<SettingsSave, StoreError> {
        #[cfg(any(test, permission_fixtures))]
        self.grants
            .settings_save_probe
            .reached
            .lock()
            .unwrap()
            .push((self.captured, self.items.clone()));
        let Self {
            grants,
            serving: _serving,
            captured,
            mut changes,
            mut state,
            stored,
            items,
        } = self;
        let mut now_on: Vec<_> = items
            .iter()
            .map(|item| item.organizer.map(|organizer| organizer.changes))
            .collect();
        let written: Vec<_> = items
            .iter()
            .filter(|item| {
                let keeps_opt_in = item
                    .organizer
                    .is_some_and(|organizer| organizer.changes && organizer.generation.is_some());
                let pair = Pair::from(&item.row);
                let saved = grants.snapshot_locked(&state, &stored, &pair).row;
                !(keeps_opt_in && saved.is_some_and(|saved| same_access(&saved, &item.row)))
            })
            .collect();
        if written.is_empty() {
            return Ok(SettingsSave::Saved(SavedAccess {
                rows: Vec::new(),
                changes: now_on,
                settling: Settling(WaitFor::Handoffs(Drain::default())),
            }));
        }

        let organizers = || written.iter().filter(|item| item.organizer.is_some());
        let pairs: Vec<_> = organizers()
            .filter_map(|item| {
                let ability = StoredAbility::for_grant(&item.row.ability)?;
                Some((item.row.agent_id.as_str(), ability))
            })
            .collect();
        let enabling: Vec<_> = organizers()
            .filter(|item| item.organizer.is_some_and(|organizer| organizer.changes))
            .map(|item| GrantRow {
                // The save below gives every row this identity.
                machine_uuid: grants.machine_uuid.clone(),
                ..item.row.clone()
            })
            .collect();
        // Every other state goes through the ordinary removal, which also
        // refuses these pairs in memory when it can't be saved.
        if changes.state().needs_emptying()
            && changes
                .prepare_settings_save(captured, !enabling.is_empty(), || {})
                .is_err()
        {
            return Ok(SettingsSave::Unconfirmed);
        }
        let rows = written.iter().map(|item| item.row.clone()).collect();
        let Ok(saved) = changes.replace_grants(
            &pairs,
            || {},
            || grants.save_grants_locked(&mut state, stored, rows),
        ) else {
            return Ok(SettingsSave::Unconfirmed);
        };
        let rows = saved?;

        let mut opt_in_known = true;
        let enabled = enabling.iter().collect::<Vec<_>>();
        if changes
            .enable_grants(&enabled, crate::wall_clock_ms())
            .is_err()
        {
            opt_in_known = changes.proves_opted_out(&pairs);
            for (on, item) in now_on.iter_mut().zip(&items) {
                if written.iter().any(|written| std::ptr::eq(*written, item)) {
                    *on = on.map(|_| false);
                }
            }
        }
        drop(state);
        let drain = changes.into_drain();
        Ok(SettingsSave::Saved(SavedAccess {
            rows,
            changes: now_on,
            settling: Settling(if opt_in_known {
                WaitFor::Handoffs(drain)
            } else {
                WaitFor::OptInUnknown
            }),
        }))
    }
}

/// Whether two rows of one pair give the same access, whatever the order of
/// their picks. These abilities pick only places in stores.
fn same_access(saved: &GrantRow, requested: &GrantRow) -> bool {
    fn places(row: &GrantRow) -> BTreeSet<(&String, &String)> {
        let stores = row.picks.stores.iter();
        stores
            .flat_map(|(store, ids)| ids.iter().map(move |id| (store, id)))
            .collect()
    }
    saved.reach_digest == requested.reach_digest
        && saved.acts_allowed == requested.acts_allowed
        && places(saved) == places(requested)
}

/// Lets tests watch and influence a settings save.
#[cfg(any(test, permission_fixtures))]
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
    pub fn capture_settings_change(
        &self,
        version: &super::turn_on::AbilityVersion,
        row: Option<&GrantRow>,
        changes: Option<bool>,
        live: impl Fn() -> bool,
    ) -> Result<Option<CapturedChange>, CaptureError> {
        let captured = self
            .capture_changes(&version.ability, row, live)
            .map_err(|error| match error {
                LoadError::Stopped => CaptureError::Stopped,
                LoadError::Unavailable => CaptureError::Unavailable,
            })?;
        let Some((state, generation)) = captured else {
            return Ok(None);
        };
        if generation.is_some()
            && changes.is_none()
            && row.is_some_and(|row| row.covers(&version.reach, version.acts))
        {
            return Err(CaptureError::ChangesRequired);
        }
        let changes = changes == Some(true);
        if changes && matches!(state, StoreState::Unreadable { newer: true }) {
            return Err(CaptureError::NewerWriter);
        }
        Ok(Some(CapturedChange {
            ability: version.ability.clone(),
            state,
            item: OrganizerItem {
                changes,
                generation,
            },
        }))
    }

    pub fn capture_settings_save<'a>(
        &self,
        requests: impl IntoIterator<Item = (GrantRow, Stamp, Option<&'a CapturedChange>)>,
    ) -> Option<CapturedSave> {
        let mut states = Vec::new();
        let items: Vec<_> = requests
            .into_iter()
            .map(|(row, stamp, change)| {
                let organizer =
                    change
                        .filter(|change| change.ability == row.ability)
                        .map(|change| {
                            states.push(change.state);
                            change.item
                        });
                SaveItem {
                    row,
                    stamp,
                    organizer,
                }
            })
            .collect();
        self.needs_organizer_recheck(&items).then(|| CapturedSave {
            items,
            state: states
                .last()
                .copied()
                .filter(|last| states.iter().all(|s| s.matches_confirmation(*last))),
        })
    }

    /// Compare the proposal under both locks and commit it without letting a
    /// lock or a writable proof out of the store.
    pub fn commit_settings_save(
        &self,
        captured: CapturedSave,
        mail: Option<&SettingsMailProof>,
        live: impl Fn() -> bool,
        admit: impl FnOnce(&[bool], &[Option<GuardRefusal>]) -> bool,
        serving: Option<&Serving<'_>>,
    ) -> Result<Option<SettingsSave>, StoreError> {
        for item in &captured.items {
            self.named_catalog(&item.row.ability, serving)?;
        }
        self.with_checked_settings_save(serving, captured, live, mail, admit, CheckedSave::commit)
    }

    pub(super) fn organizer_changes_supported(&self, ability: &str) -> bool {
        #[cfg(any(test, permission_fixtures))]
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
        self.has_organizer()
            && StoredAbility::for_grant(ability).is_some_and(StoredAbility::is_offered)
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
        relevant: Option<&dyn Fn(&GrantRow) -> bool>,
    ) -> Result<(Vec<(GrantRow, bool)>, bool), StoreError> {
        let changes = self
            .organizer_changes
            .as_ref()
            .and_then(|store| store.load(request_live).ok());
        let (rows, may_miss_row) = self.rows_for_agent_checking_identity(agent_id, relevant)?;
        let rows = rows
            .into_iter()
            .map(|row| {
                let on = changes
                    .as_ref()
                    .filter(|_| self.is_organizer(&row.ability))
                    .is_some_and(|changes| opted_in(changes, Some(&row)).is_some());
                (row, on)
            })
            .collect();
        Ok((rows, may_miss_row))
    }

    /// Turn changes off for this pair, then remove its grant with `revoke`,
    /// which takes the grant store. Return its result and the changes the
    /// removal has to wait for.
    ///
    /// `revoke` also runs when the opt-in can't be removed from the change
    /// store. That alone withdraws the changes, because an opt-in without its
    /// grant allows nothing. The store is never emptied here: nobody told the
    /// person that this would affect other Fonsos.
    pub(crate) fn revoke_with_changes<T>(
        &self,
        agent_id: &str,
        ability: &str,
        request_live: impl Fn() -> bool,
        revoke: impl FnOnce() -> T,
    ) -> (T, Drain) {
        let changes = self
            .organizer_ability(ability)
            .zip(self.organizer_changes.as_ref())
            .and_then(|(ability, store)| {
                Some((ability, store.load_for_revoke(request_live).ok()?))
            });
        let Some((ability, mut changes)) = changes else {
            return (revoke(), Drain::default());
        };
        let revoked = changes.revoke_grants(&[(agent_id, ability)], || {}, revoke);
        (revoked, changes.into_drain())
    }

    /// Whether a save needs [`Self::with_checked_settings_save`]: it has an ability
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
    /// `admit` receives whether each item changed and any Mail refusals and may
    /// not reenter the stores. A refusal leaves both stores unchanged.
    pub(super) fn with_checked_settings_save<'a, Live: Fn() -> bool, T>(
        &'a self,
        serving: Option<&'a Serving<'a>>,
        captured: CapturedSave,
        request_live: Live,
        mail: Option<&SettingsMailProof>,
        admit: impl FnOnce(&[bool], &[Option<GuardRefusal>]) -> bool,
        commit: impl FnOnce(CheckedSave<'a, Live>) -> Result<T, StoreError>,
    ) -> Result<Option<T>, StoreError> {
        let CapturedSave {
            state: captured,
            items,
        } = captured;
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
                if state.removal_owed(&pair.ability)
                    || state.stamp(&pair) != item.stamp
                    || state.ended(&pair.agent_id)
                {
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
        // A watch invalidation cannot pass the check and overtake the write.
        let watch = items
            .iter()
            .any(|item| mail_limit::broad(&item.row.reach))
            .then(|| state.mail.watch_receiver())
            .flatten();
        let decision = watch.as_ref().map(tokio::sync::watch::Receiver::borrow);
        if !Self::admit_settings_mail(
            &state,
            items.iter().map(|item| &item.row),
            &changed,
            mail,
            decision.as_deref().copied(),
            false,
            admit,
        ) {
            return Ok(None);
        }
        let result = captured
            .map(|captured| {
                commit(CheckedSave {
                    grants: self,
                    serving,
                    captured,
                    changes,
                    state,
                    stored,
                    items,
                })
            })
            .transpose();
        drop(decision);
        result
    }
}
