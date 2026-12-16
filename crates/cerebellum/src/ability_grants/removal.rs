use std::collections::BTreeSet;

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
        publish: impl FnMut(CommittedChange),
    ) -> Result<AccessState, StoreError> {
        let (changes, revoked) = {
            let mut state = self.lock()?;
            let pair = Pair::new(agent_id, ability);
            let mut lookup = self.lookup_locked(&mut state, &pair, resolve, invalidate_offers)?;
            let revoked = if matches!(lookup.resolution, NamedResolution::Missing(_)) {
                Ok(None)
            } else {
                self.revoke_locked(&mut state, &mut lookup.stored, pair)
            };
            (lookup.changes, revoked)
        };
        let mut publish = publish;
        changes.into_iter().for_each(&mut publish);
        if let Some(change) = revoked?.filter(|change| change.row_removed) {
            publish(change);
        }
        Ok(AccessState::None)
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
            let _publishing = self.publishing();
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
                        let mut pending = state.offers.remove_ability(&pair.ability);
                        pending.extend(invalidate_offers(&pair.ability));
                        // The offer callback runs before the publication starts.
                        let _publishing = self.publishing();
                        let epoch = state
                            .removal_epochs
                            .entry(pair.ability.clone())
                            .or_default();
                        *epoch = epoch.wrapping_add(1);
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
        let mut removed = Vec::new();
        rows.retain(|pair, row| {
            if pair.ability != ability || row.machine_uuid != self.machine_uuid {
                return true;
            }
            removed.push(pair.clone());
            false
        });
        if self.machine_uuid.is_some() && !removed.is_empty() {
            self.storage.save(stored)?;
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
