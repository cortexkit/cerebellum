use std::collections::BTreeSet;

use crate::ability_catalog::reconcile::{
    resolve::{read_installed, Absent, Lookup, ReadOffers, ResolutionError, ResolvedPackage},
    Serving,
};
use cerebellum_core::file_replace::ReplaceError;

use super::{
    AbilityGrants, AccessState, CommittedChange, Pair, ProcessState, Publishing, Rows, Snapshot,
    StoreError,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MissingAbility {
    NotInstalled,
    /// No ability that this agent may know of. This is also the answer for one
    /// that the build has but doesn't offer, so the caller can't tell.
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

struct Resolved<T, E> {
    resolution: NamedResolution<T, E>,
    /// The lookup said that no such package is installed.
    absent: bool,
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
pub struct OwedNotice {
    change: CommittedChange,
    generation: u64,
}

struct Removal {
    pending_agents: BTreeSet<String>,
    changes: Vec<CommittedChange>,
}

impl AbilityGrants {
    pub fn resolve_named_read(
        &self,
        agent: &str,
        ability: &str,
        serving: Option<&Serving<'_>>,
        offers: ReadOffers<'_>,
        publish: impl FnMut(CommittedChange),
    ) -> Result<NamedResolution<ResolvedPackage, ResolutionError>, StoreError> {
        let catalog = self.named_catalog(ability, serving)?;
        self.resolve_named(
            agent,
            ability,
            || read_installed(catalog, offers, ability, self._production.is_none()),
            |_| BTreeSet::new(),
            publish,
        )
    }

    pub fn revoke_named_read<D>(
        &self,
        agent: &str,
        ability: &str,
        serving: Option<&Serving<'_>>,
        offers: ReadOffers<'_>,
        publish: impl FnMut(CommittedChange),
        capture: impl FnOnce(bool) -> D,
    ) -> Result<(Option<OwedNotice>, D, Option<ResolvedPackage>), StoreError> {
        let catalog = self.named_catalog(ability, serving)?;
        let mut package = None;
        let (notice, drain) = self.revoke_named_then(
            agent,
            ability,
            || {
                read_installed(catalog, offers, ability, self._production.is_none())
                    .map(|resolved| package = Some(resolved))
            },
            |_| BTreeSet::new(),
            publish,
            capture,
        )?;
        Ok((notice, drain, package))
    }

    #[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
    pub fn revoke_named_read_with_changes<D>(
        &self,
        (agent, ability): (&str, &str),
        serving: Option<&Serving<'_>>,
        offers: ReadOffers<'_>,
        live: impl Fn() -> bool,
        publish: impl FnMut(CommittedChange),
        capture: impl FnOnce(bool) -> D,
    ) -> Result<
        (
            Option<OwedNotice>,
            D,
            Option<ResolvedPackage>,
            super::organizer::ChangeDrain,
        ),
        StoreError,
    > {
        let (revoked, changes) = self.revoke_with_changes(agent, ability, live, || {
            self.revoke_named_read(agent, ability, serving, offers, publish, capture)
        });
        let (notice, drain, package) = revoked?;
        Ok((
            notice,
            drain,
            package,
            super::organizer::ChangeDrain(changes),
        ))
    }

    /// Resolve a name for a call, choices, grant or get. Only the answer that
    /// the package is absent removes rows, and it removes those of every agent.
    ///
    /// The resolver and offer invalidator run under the store lock. Neither
    /// may reenter the store. The invalidator drops all offers for the ability
    /// and returns the agent IDs that had pending offers. Publication runs unlocked.
    pub(super) fn resolve_named<T, E>(
        &self,
        agent_id: &str,
        ability: &str,
        resolve: impl FnOnce() -> Lookup<T, E>,
        invalidate_offers: impl FnOnce(&str) -> BTreeSet<String>,
        publish: impl FnMut(CommittedChange),
    ) -> Result<NamedResolution<T, E>, StoreError> {
        let resolved = {
            let mut state = self.lock()?;
            let pair = Pair::new(agent_id, ability);
            self.lookup_locked(&mut state, &pair, resolve, invalidate_offers)?
        };
        resolved.changes.into_iter().for_each(publish);
        Ok(resolved.resolution)
    }

    /// Withdraw a named ability and publish its notice at once.
    #[cfg(test)]
    pub(crate) fn revoke_named<T, E>(
        &self,
        agent_id: &str,
        ability: &str,
        resolve: impl FnOnce() -> Lookup<T, E>,
        invalidate_offers: impl FnOnce(&str) -> BTreeSet<String>,
        mut publish: impl FnMut(CommittedChange),
    ) -> Result<AccessState, StoreError> {
        let (owed, ()) = self.revoke_named_then(
            agent_id,
            ability,
            resolve,
            invalidate_offers,
            &mut publish,
            |_| (),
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
    pub fn publish_notice(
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
    /// ability cannot have work in progress. That removal is then the entire
    /// change, with no second notice for the named pair. An ability that this
    /// build doesn't offer, or that can't be read, loses only the named row.
    pub(super) fn revoke_named_then<T, E, D>(
        &self,
        agent_id: &str,
        ability: &str,
        resolve: impl FnOnce() -> Lookup<T, E>,
        invalidate_offers: impl FnOnce(&str) -> BTreeSet<String>,
        publish: impl FnMut(CommittedChange),
        capture: impl FnOnce(bool) -> D,
    ) -> Result<(Option<OwedNotice>, D), StoreError> {
        let (changes, revoked) = {
            let mut state = self.lock()?;
            let pair = Pair::new(agent_id, ability);
            let mut resolved = self.lookup_locked(&mut state, &pair, resolve, invalidate_offers)?;
            let revoked = if resolved.absent {
                if self.machine_uuid.is_some() && resolved.changes.is_empty() {
                    self.grants
                        .publish(&mut state)
                        .confirm_survivor(&resolved.stored)?;
                }
                if self.machine_uuid.is_none() && resolved.stored.contains_key(&pair) {
                    Err(StoreError::MachineUnknown)
                } else {
                    Ok((None, false))
                }
            } else {
                self.revoke_locked(&mut state, &mut resolved.stored, pair.clone())
            };
            let revoked = revoked.map(|(change, removed)| {
                let owed = change
                    .filter(|change| change.row_removed)
                    .map(|change| OwedNotice {
                        change,
                        generation: state.owe_notice(pair),
                    });
                (owed, capture(removed))
            });
            (resolved.changes, revoked)
        };
        changes.into_iter().for_each(publish);
        revoked
    }

    fn lookup_locked<T, E>(
        &self,
        state: &mut ProcessState,
        pair: &Pair,
        resolve: impl FnOnce() -> Lookup<T, E>,
        invalidate_offers: impl FnOnce(&str) -> BTreeSet<String>,
    ) -> Result<Resolved<T, E>, StoreError> {
        let mut stored = self.load_locked(state)?;
        let mut removal = match state.owed_removal(&pair.ability) {
            Some(owed) => {
                // Retry before consulting the resolver, even if the package is back.
                let mut publishing = self.grants.publish(state);
                Some(self.finish_removal(&mut publishing, &mut stored, &owed)?)
            }
            None => None,
        };
        let mut absent = false;
        let resolution = match resolve() {
            Lookup::Available(ability) => NamedResolution::Resolved {
                ability,
                grant: Box::new(self.tracked_snapshot_locked(state, &stored, pair)),
            },
            Lookup::NotOffered => NamedResolution::Missing(MissingAbility::Unknown),
            Lookup::Failed(error) => NamedResolution::Invalid(error),
            Lookup::Absent(uninstalled) => {
                if uninstalled.name() != pair.ability {
                    return Err(StoreError::DataHomeUnavailable);
                }
                absent = true;
                let removed = match &removal {
                    Some(removed) => removed,
                    None => {
                        let mut pending = state.offers.remove_ability(uninstalled.name());
                        pending.extend(invalidate_offers(uninstalled.name()));
                        // The offer callback runs before the publication starts.
                        let mut publishing = self.grants.publish(state);
                        publishing.owe_removal(uninstalled.clone(), pending);
                        removal.insert(self.finish_removal(
                            &mut publishing,
                            &mut stored,
                            &uninstalled,
                        )?)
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
        Ok(Resolved {
            resolution,
            absent,
            stored,
            changes: removal.map_or_else(Vec::new, |removed| removed.changes),
        })
    }

    /// Remove this computer's rows of an uninstalled ability, for every agent.
    fn finish_removal(
        &self,
        publishing: &mut Publishing<'_>,
        stored: &mut Rows,
        uninstalled: &Absent,
    ) -> Result<Removal, StoreError> {
        let ability = uninstalled.name();
        let rows = if self.machine_uuid.is_some() {
            &mut *stored
        } else {
            publishing.rows_mut()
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
                if publishing
                    .unconfirmed_revokes
                    .keys()
                    .any(|pair| pair.ability == ability)
                {
                    publishing.confirm_survivor(stored)?;
                }
            } else if let Err(error) = publishing.save(stored) {
                if matches!(error, ReplaceError::AfterRename(_)) {
                    for pair in removed {
                        publishing.bump(pair.clone());
                        publishing.owe_notice(pair);
                    }
                }
                return Err(error.into());
            }
            // Only report known removals once the surviving absence is durable.
            publishing.unconfirmed_revokes.retain(|pair, _| {
                if pair.ability != ability {
                    return true;
                }
                if !stored.contains_key(pair) {
                    removed.insert(pair.clone());
                }
                false
            });
        }
        let pending_agents = publishing.settle_removal(ability);
        let changes = removed
            .into_iter()
            .map(|pair| {
                publishing.bump(pair.clone());
                CommittedChange::new(pair, AccessState::None, true)
            })
            .collect();
        Ok(Removal {
            pending_agents,
            changes,
        })
    }
}
