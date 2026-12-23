use cerebellum_ability::changes::approval::{RuleKey, SaveExpectation};
use cerebellum_ability::changes::target::GrantGeneration;
use sha2::{Digest, Sha256};

use super::{withdrawals::Scope, LockedStore, SaveError, Snapshot, StoreState};
use crate::ability_changes::image::{Image, Labels, OptIn, Rule, StoredAbility, StoredKey};
use crate::ability_grants::GrantRow;

#[cfg(test)]
mod tests;

const RULE_PREFIX: &str = "change-rule-";

pub(crate) fn is_rule_id(id: &str) -> bool {
    id.starts_with(RULE_PREFIX)
}

/// How many rows of one Fonso were removed.
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct AgentRows {
    pub(crate) opt_ins: usize,
    pub(crate) rules: usize,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum RuleSaveError {
    StaleGrant,
    AlreadyPresent,
    Store(SaveError),
}

impl<Live: Fn() -> bool> LockedStore<'_, Live> {
    /// `grant` must come from the live grant store (locked after the change
    /// store for a commit), not from an offer or an invocation's saved copy.
    pub(crate) fn live_opt_in(
        &self,
        grant: &GrantRow,
    ) -> Result<Option<GrantGeneration>, SaveError> {
        let pair = grant_pair(grant)?;
        let digest = grant_digest(grant)?;
        if self
            .storage
            .owed_withdrawals
            .contains(&(pair.0.to_owned(), pair.1))
        {
            return Err(SaveError::Unavailable);
        }
        let Some(image) = self.image() else {
            return if self.state() == StoreState::Fresh && (self.request_live)() {
                Ok(None)
            } else {
                Err(SaveError::Unavailable)
            };
        };
        Ok(stored_opt_in(image, pair, &digest))
    }

    /// The rules Permissions lists for this live grant: those of its opt-in.
    /// Unlike `live_rules`, this includes an opt-in whose withdrawal isn't
    /// durable yet. Its rules allow nothing now, but they could again after a
    /// restart, so the person must still see them.
    pub(crate) fn listed_rules(&self, grant: &GrantRow) -> Vec<Rule> {
        let (Some(image), Ok(pair), Ok(digest)) =
            (self.image(), grant_pair(grant), grant_digest(grant))
        else {
            return Vec::new();
        };
        let Some(generation) = stored_opt_in(image, pair, &digest) else {
            return Vec::new();
        };
        let bound = |rule: &&Rule| rule.key.pair() == pair && rule.key.generation == generation.0;
        image.rules.iter().filter(bound).cloned().collect()
    }

    /// Returns only rules bound to the live opt-in on this computer. Labels
    /// are carried to the caller for display and never used to find a rule.
    pub(crate) fn live_rules(
        &self,
        grant: &GrantRow,
        computer: &str,
    ) -> Result<Vec<&Rule>, SaveError> {
        let Some(generation) = self.live_opt_in(grant)? else {
            return Ok(Vec::new());
        };
        let pair = grant_pair(grant)?;
        Ok(self
            .image()
            .ok_or(SaveError::Unavailable)?
            .rules
            .iter()
            .filter(|row| {
                row.key.pair() == pair
                    && row.key.generation == generation.0
                    && row.key.caller.computer == computer
            })
            .collect())
    }

    /// Durably withdraw the changes of these pairs, then write their new grant
    /// rows. If the withdrawal isn't durable, `commit_grants` doesn't run. The
    /// caller has rechecked the grant stamps while holding both locks.
    ///
    /// This refuses the waiting attempts of these pairs and captures their
    /// handoffs for `into_drain`. `void` drops any other in-memory state.
    pub(crate) fn replace_grants<T>(
        &mut self,
        pairs: &[(&str, StoredAbility)],
        void: impl FnOnce(),
        commit_grants: impl FnOnce() -> T,
    ) -> Result<T, SaveError> {
        if !(self.request_live)() {
            return Err(SaveError::Unavailable);
        }
        // A durable empty image already withdrew every pair, even if the
        // format floor still prevents ordinary edits to the store.
        if !std::mem::take(&mut self.emptied) {
            let mark = self.drain.mark();
            let withdrawn = self.withdraw_grants(pairs, void);
            self.note_removal(mark, &withdrawn);
            withdrawn?;
        }
        if !(self.request_live)() {
            return Err(SaveError::Unavailable);
        }
        Ok(commit_grants())
    }

    /// Withdraw the changes of these pairs like `replace_grants`, then remove
    /// their grants. The grants are removed even if the withdrawal could not
    /// be saved, because an opt-in without its grant allows nothing. The next
    /// `replace_grants` for the pair removes what is left of it.
    pub(crate) fn revoke_grants<T>(
        &mut self,
        pairs: &[(&str, StoredAbility)],
        void: impl FnOnce(),
        remove_grants: impl FnOnce() -> T,
    ) -> T {
        let mark = self.drain.mark();
        let _ = self.withdraw_grants(pairs, void);
        self.registry.rules_removed(&self.drain, mark);
        remove_grants()
    }

    /// Durably withdraw every opt-in and rule of a Fonso that no longer exists,
    /// for each ability and whether or not its grant is still there. Returns how
    /// many there were.
    ///
    /// Like `revoke_grants`, this refuses its waiting attempts and captures its
    /// handoffs even if the withdrawal can't be saved. The caller then removes
    /// the grants, without which the rules that are left allow nothing.
    pub(crate) fn remove_agent(&mut self, agent: &str) -> Result<AgentRows, SaveError> {
        let pairs = StoredAbility::ALL.map(|ability| (agent, ability));
        let rows = self.image().map_or_else(AgentRows::default, |image| {
            let opt_ins = image.opt_ins.iter().filter(|row| row.agent_id == agent);
            let rules = image.rules.iter();
            AgentRows {
                opt_ins: opt_ins.count(),
                rules: rules
                    .filter(|rule| rule.key.caller.agent_id == agent)
                    .count(),
            }
        });
        let mark = self.drain.mark();
        let withdrawn = self.withdraw_grants(&pairs, || {});
        self.registry.rules_removed(&self.drain, mark);
        match withdrawn {
            // Finish the interrupted write now. The next load would do it too,
            // but then nobody would count these rows.
            Err(SaveError::Unconfirmed) if self.proves_opted_out(&pairs) => Ok(rows),
            withdrawn => withdrawn.map(|()| rows),
        }
    }

    /// Keep the removed rules in Permissions' list while the changes captured
    /// after `mark` still run. After an `Unavailable` save the rules are
    /// still stored. An `Unconfirmed` one either removed them or leaves work
    /// that removes them when it is finished.
    fn note_removal<T>(&self, mark: usize, saved: &Result<T, SaveError>) {
        if !matches!(saved, Err(SaveError::Unavailable)) {
            self.registry.rules_removed(&self.drain, mark);
        }
    }

    /// One replacement for the whole batch. Remove dead rows too: a grant
    /// with the same digest must not make an old opt-in live again.
    fn withdraw_grants(
        &mut self,
        pairs: &[(&str, StoredAbility)],
        void: impl FnOnce(),
    ) -> Result<(), SaveError> {
        for &(agent, ability) in pairs {
            self.storage
                .owed_withdrawals
                .insert((agent.into(), ability));
        }
        self.registry.withdraw(Scope::Pairs(pairs), &mut self.drain);
        void();
        if self.state() != StoreState::Fresh {
            let mut next = self.image().ok_or(SaveError::Unavailable)?.clone();
            let count = next.opt_ins.len();
            next.opt_ins.retain(|row| !pairs.contains(&row.pair()));
            next.rules.retain(|row| !pairs.contains(&row.key.pair()));
            if count != next.opt_ins.len() {
                self.save(next)?;
            }
        }
        for &(agent, ability) in pairs {
            self.storage
                .owed_withdrawals
                .remove(&(agent.into(), ability));
        }
        Ok(())
    }

    /// Enable after the grant write is durable, using its saved rows (which
    /// include the machine identity assigned by the grant store).
    pub(crate) fn enable_grants(
        &mut self,
        grants: &[&GrantRow],
        now_ms: u64,
    ) -> Result<(), SaveError> {
        if grants.is_empty() {
            return Ok(());
        }
        let mut next = match self.state() {
            StoreState::Fresh if (self.request_live)() => Default::default(),
            _ => self.image().ok_or(SaveError::Unavailable)?.clone(),
        };
        for grant in grants {
            let (agent_id, ability) = grant_pair(grant)?;
            if next
                .opt_ins
                .iter()
                .any(|row| row.pair() == (agent_id, ability))
                || self
                    .storage
                    .owed_withdrawals
                    .contains(&(agent_id.to_owned(), ability))
            {
                return Err(SaveError::Unavailable);
            }
            let grant_digest = grant_digest(grant)?;
            let generation = self
                .allocate_generation(now_ms)
                .ok_or(SaveError::Unavailable)?;
            next.opt_ins.push(OptIn {
                agent_id: agent_id.into(),
                ability,
                generation,
                grant_digest,
            });
        }
        self.save(next)
    }

    /// After a failed `enable_grants`, whether none of these pairs can have a
    /// live opt-in, now or after a restart. This first finishes the
    /// interrupted write, which keeps only what was already allowed before it.
    pub(crate) fn proves_opted_out(&mut self, pairs: &[(&str, StoredAbility)]) -> bool {
        self.refresh();
        match &self.snapshot {
            Snapshot::Fresh => true,
            Snapshot::Usable(image) => image.opt_ins.iter().all(|row| !pairs.contains(&row.pair())),
            _ => false,
        }
    }

    /// A completed change may add the exact rule it was offered only under
    /// the original generation, and only if nobody has saved that key since.
    pub(crate) fn save_rule(
        &mut self,
        grant: &GrantRow,
        computer: &str,
        key: &RuleKey,
        expect: SaveExpectation,
        labels: Labels,
        now_ms: u64,
    ) -> Result<Rule, RuleSaveError> {
        use RuleSaveError::{AlreadyPresent, StaleGrant, Store};
        let SaveExpectation::Absent = expect;
        let stored = StoredKey::from_rule_key(key)
            .filter(StoredKey::valid)
            .ok_or(StaleGrant)?;
        if stored.pair() != grant_pair(grant).map_err(Store)?
            || stored.caller.computer != computer
            || self.live_opt_in(grant).map_err(Store)? != Some(key.generation())
        {
            return Err(StaleGrant);
        }
        let mut next = self.image().ok_or(Store(SaveError::Unavailable))?.clone();
        if next.rules.iter().any(|row| row.key == stored) {
            return Err(AlreadyPresent);
        }
        // Use the same durable high-water mark to ensure a deleted and
        // recreated rule at the same key never gets its old version.
        let version = self
            .allocate_generation(now_ms)
            .ok_or(Store(SaveError::Unavailable))?;
        let id = random_rule_id(version).map_err(Store)?;
        if next.rules.iter().any(|row| row.id == id) {
            return Err(Store(SaveError::Unavailable));
        }
        let row = Rule {
            id,
            rule_version: version,
            created_at_ms: now_ms,
            key: stored,
            labels,
        };
        next.rules.push(row.clone());
        self.save(next).map_err(Store)?;
        Ok(row)
    }

    /// After a `save_rule` that wasn't confirmed, whether the rule can't be in
    /// force, now or after a restart. This first finishes the interrupted
    /// write, which keeps only what was already allowed before it.
    pub(crate) fn proves_rule_absent(&mut self, key: &RuleKey) -> bool {
        self.refresh();
        let Some(stored) = StoredKey::from_rule_key(key) else {
            return true;
        };
        match &self.snapshot {
            Snapshot::Usable(image) => image.rules.iter().all(|row| row.key != stored),
            _ => false,
        }
    }

    /// Remove only the named row, never a later rule for the same key. This
    /// refuses the waiting attempts that rely on it and captures their handoffs
    /// for `into_drain`, also when the row was already removed but a change it
    /// allowed is still running. The callback sees the row before it is removed.
    ///
    /// `Ok(false)` means that the row is durably absent.
    pub(crate) fn remove_rule(
        &mut self,
        id: &str,
        withdraw: impl FnOnce(&Rule),
    ) -> Result<bool, SaveError> {
        if !(self.request_live)() {
            return Err(SaveError::Unavailable);
        }
        let mark = self.drain.mark();
        self.registry.withdraw(Scope::Rule(id), &mut self.drain);
        if self.state() == StoreState::Fresh {
            return Ok(false);
        }
        let mut next = self.image().ok_or(SaveError::Unavailable)?.clone();
        let Some(index) = next.rules.iter().position(|row| row.id == id) else {
            self.storage.sync_absence().inspect_err(|_| {
                self.snapshot = Snapshot::Recovering;
            })?;
            return Ok(false);
        };
        let row = next.rules.remove(index);
        withdraw(&row);
        let saved = self.save(next);
        self.note_removal(mark, &saved);
        saved.map(|()| true)
    }
}

/// The opt-in bound to exactly this grant row, whether or not a withdrawal of
/// it is still owed.
fn stored_opt_in(
    image: &Image,
    pair: (&str, StoredAbility),
    digest: &str,
) -> Option<GrantGeneration> {
    image.opt_ins.iter().find_map(|row| {
        (row.pair() == pair && row.grant_digest == digest)
            .then_some(GrantGeneration(row.generation))
    })
}

pub(super) fn grant_pair(grant: &GrantRow) -> Result<(&str, StoredAbility), SaveError> {
    let ability = StoredAbility::for_grant(&grant.ability).ok_or(SaveError::Unavailable)?;
    Ok((&grant.agent_id, ability))
}

// Serialize an explicit binding rather than the whole grant row, so adding a
// field to the grant file can't silently change what a saved opt-in means.
// An older build doesn't clear opt-ins. If it recreates the same grant after
// its clock was reset to the exact same millisecond, the rows are indistinguishable.
fn grant_digest(grant: &GrantRow) -> Result<String, SaveError> {
    let machine = grant
        .machine_uuid
        .as_deref()
        .ok_or(SaveError::Unavailable)?;
    let binding = serde_json::to_vec(&(
        "cerebellum.organizer-grant.v1",
        &grant.agent_id,
        &grant.ability,
        machine,
        &grant.picks,
        &grant.reach_digest,
        grant.granted_at_ms,
    ))
    .map_err(|_| SaveError::Unavailable)?;
    Ok(format!("sha256:{:x}", Sha256::digest(binding)))
}

fn random_rule_id(version: u64) -> Result<String, SaveError> {
    let mut random = [0; 16];
    getrandom::getrandom(&mut random).map_err(|_| SaveError::Unavailable)?;
    let mut digest = Sha256::new();
    digest.update(b"cerebellum.organizer-rule-id.v1");
    digest.update(version.to_be_bytes());
    digest.update(random);
    Ok(format!("{RULE_PREFIX}{:x}", digest.finalize()))
}
