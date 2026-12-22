use std::collections::BTreeSet;

use crate::private_content::ReplaceError;

use super::{
    AbilityGrants, AccessState, CommittedChange, Pair, ProcessState, Rows, Snapshot, StoreError,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MissingAbility {
    NotInstalled,
    Unknown,
}

impl MissingAbility {
    pub const fn code(self) -> &'static str {
        match self {
            Self::NotInstalled => "ability_not_installed",
            Self::Unknown => "ability_unknown",
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum NamedResolution<T, E> {
    Resolved { ability: T, grant: Box<Snapshot> },
    Missing(MissingAbility),
    Invalid(E),
}

struct Lookup<T, E> {
    resolution: NamedResolution<T, E>,
    stored: Rows,
    changes: Vec<CommittedChange>,
}

/// The "off" notice of a withdrawal that is saved but may still be waiting for
/// Mail. Queue it through [`AbilityGrants::publish_notice`] once it settles.
///
/// The notice is only a hint that access may have changed, and it can get
/// lost: it is remembered only in memory, the event queue can be full, and the
/// bus can be unreachable. Readers must list access to know its state.
#[derive(Clone)]
#[must_use = "the withdrawal's notice has not been published"]
pub(crate) struct OwedNotice {
    change: CommittedChange,
    generation: u64,
}

struct Removal {
    pending_agents: BTreeSet<String>,
    changes: Vec<CommittedChange>,
}

impl AbilityGrants {
    /// Resolve a name for a call, choices, grant or get. `Ok(None)` from the
    /// resolver means the ability is missing; a package error is separate.
    ///
    /// The resolver and offer invalidator run under the store lock. Neither
    /// may reenter the store. The invalidator drops all offers for the ability
    /// and returns the agent IDs that had pending offers. Publication runs unlocked.
    pub fn resolve_named<T, E>(
        &self,
        agent_id: &str,
        ability: &str,
        resolve: impl FnOnce() -> Result<Option<T>, E>,
        invalidate_offers: impl FnOnce(&str) -> BTreeSet<String>,
        publish: impl FnMut(CommittedChange),
    ) -> Result<NamedResolution<T, E>, StoreError> {
        let lookup = {
            let mut state = self.lock()?;
            let pair = Pair::new(agent_id, ability);
            self.lookup_locked(&mut state, &pair, resolve, invalidate_offers)?
        };
        lookup.changes.into_iter().for_each(publish);
        Ok(lookup.resolution)
    }

    /// Revoke a named ability. If it is missing, Removal is the entire mutation;
    /// there is no second revoke and no second notice for the requested pair.
    pub fn revoke_named<T, E>(
        &self,
        agent_id: &str,
        ability: &str,
        resolve: impl FnOnce() -> Result<Option<T>, E>,
        invalidate_offers: impl FnOnce(&str) -> BTreeSet<String>,
        mut publish: impl FnMut(CommittedChange),
    ) -> Result<AccessState, StoreError> {
        let (owed, ()) = self.revoke_named_then(
            agent_id,
            ability,
            resolve,
            invalidate_offers,
            &mut publish,
            || (),
        )?;
        if let Some(owed) = owed {
            self.publish_notice(owed, publish)?;
        }
        Ok(AccessState::None)
    }

    /// Queue the notice if this withdrawal still owes it. It doesn't if the
    /// notice was queued already, a later withdrawal owes it now, or access was
    /// granted again.
    ///
    /// `publish` runs under the store lock, so a newer grant can queue its own
    /// notice only after this one. It must not wait or reenter the store. If it
    /// can't queue the notice, the notice is lost.
    pub(crate) fn publish_notice(
        &self,
        owed: OwedNotice,
        publish: impl FnOnce(CommittedChange),
    ) -> Result<(), StoreError> {
        let mut state = self.lock()?;
        let pair = Pair::new(&owed.change.agent_id, &owed.change.ability);
        if state.unconfirmed_revokes.get(&pair) != Some(&owed.generation) {
            return Ok(());
        }
        state.unconfirmed_revokes.remove(&pair);
        publish(owed.change);
        Ok(())
    }

    /// Withdraw a named ability, capturing the work it has to wait for before
    /// the lock is released. The returned notice is not published yet. Rows
    /// dropped because their package is gone are published here: a missing
    /// ability cannot have work in progress.
    pub(crate) fn revoke_named_then<T, E, D>(
        &self,
        agent_id: &str,
        ability: &str,
        resolve: impl FnOnce() -> Result<Option<T>, E>,
        invalidate_offers: impl FnOnce(&str) -> BTreeSet<String>,
        publish: impl FnMut(CommittedChange),
        capture: impl FnOnce() -> D,
    ) -> Result<(Option<OwedNotice>, D), StoreError> {
        let (changes, revoked) = {
            let mut state = self.lock()?;
            let pair = Pair::new(agent_id, ability);
            let mut lookup = self.lookup_locked(&mut state, &pair, resolve, invalidate_offers)?;
            let revoked = if matches!(lookup.resolution, NamedResolution::Missing(_)) {
                if self.machine_uuid.is_some() && lookup.changes.is_empty() {
                    self.storage.confirm_survivor(&lookup.stored)?;
                }
                if self.machine_uuid.is_none() && lookup.stored.contains_key(&pair) {
                    Err(StoreError::MachineUnknown)
                } else {
                    Ok(None)
                }
            } else {
                self.revoke_locked(&mut state, &mut lookup.stored, pair.clone())
            };
            let revoked = revoked.map(|change| {
                let owed = change
                    .filter(|change| change.row_removed)
                    .map(|change| OwedNotice {
                        change,
                        generation: state.owe_notice(pair),
                    });
                (owed, capture())
            });
            (lookup.changes, revoked)
        };
        changes.into_iter().for_each(publish);
        revoked
    }

    fn lookup_locked<T, E>(
        &self,
        state: &mut ProcessState,
        pair: &Pair,
        resolve: impl FnOnce() -> Result<Option<T>, E>,
        invalidate_offers: impl FnOnce(&str) -> BTreeSet<String>,
    ) -> Result<Lookup<T, E>, StoreError> {
        let mut stored = self.load_locked(state)?;
        let mut removal = if state.removal_owed.contains_key(&pair.ability) {
            // Retry before consulting the resolver, even if the package is back.
            Some(self.finish_removal(state, &mut stored, &pair.ability)?)
        } else {
            None
        };
        let resolution = match resolve() {
            Ok(Some(ability)) => NamedResolution::Resolved {
                ability,
                grant: Box::new(self.tracked_snapshot_locked(state, &stored, pair)),
            },
            Err(error) => NamedResolution::Invalid(error),
            Ok(None) => {
                let removed = match &removal {
                    Some(removed) => removed,
                    None => {
                        let epoch = state
                            .removal_epochs
                            .entry(pair.ability.clone())
                            .or_default();
                        *epoch = epoch.wrapping_add(1);
                        let mut pending = state.offers.remove_ability(&pair.ability);
                        pending.extend(invalidate_offers(&pair.ability));
                        state.removal_owed.insert(pair.ability.clone(), pending);
                        state.signal_invocations(|key| key.ability == pair.ability);
                        removal.insert(self.finish_removal(state, &mut stored, &pair.ability)?)
                    }
                };
                let known = removed.pending_agents.contains(&pair.agent_id)
                    || removed
                        .changes
                        .iter()
                        .any(|change| change.agent_id == pair.agent_id);
                NamedResolution::Missing(if known {
                    MissingAbility::NotInstalled
                } else {
                    MissingAbility::Unknown
                })
            }
        };
        Ok(Lookup {
            resolution,
            stored,
            changes: removal.map_or_else(Vec::new, |removed| removed.changes),
        })
    }

    fn finish_removal(
        &self,
        state: &mut ProcessState,
        stored: &mut Rows,
        ability: &str,
    ) -> Result<Removal, StoreError> {
        let rows = if self.machine_uuid.is_some() {
            &mut *stored
        } else {
            &mut state.rows
        };
        let mut removed = BTreeSet::new();
        rows.retain(|pair, row| {
            if pair.ability != ability || row.machine_uuid != self.machine_uuid {
                return true;
            }
            removed.insert(pair.clone());
            false
        });
        if self.machine_uuid.is_some() {
            if removed.is_empty() {
                if state
                    .unconfirmed_revokes
                    .keys()
                    .any(|pair| pair.ability == ability)
                {
                    self.storage.confirm_survivor(stored)?;
                }
            } else if let Err(error) = self.storage.save(stored) {
                if matches!(error, ReplaceError::AfterRename(_)) {
                    for pair in removed {
                        state.bump(pair.clone());
                        state.owe_notice(pair);
                    }
                }
                return Err(error.into());
            }
            // Only report known removals once the surviving absence is durable.
            state.unconfirmed_revokes.retain(|pair, _| {
                if pair.ability != ability {
                    return true;
                }
                if !stored.contains_key(pair) {
                    removed.insert(pair.clone());
                }
                false
            });
        }
        let pending_agents = state.removal_owed.remove(ability).unwrap_or_default();
        let changes = removed
            .into_iter()
            .map(|pair| {
                state.bump(pair.clone());
                CommittedChange::new(pair, AccessState::None, true)
            })
            .collect();
        Ok(Removal {
            pending_agents,
            changes,
        })
    }
}
