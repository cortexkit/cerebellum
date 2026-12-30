//! Organizer change authority. The service supplies native facts and a final
//! route check; the change store and the grant store stay locked here.

use cerebellum_ability::changes::{
    approval::{self, Decision, RuleKey, RuleLookup, RuleRow, RuleVersion, SaveExpectation},
    target::{AuthorizedRead, GrantGeneration, TargetFacts},
    Change,
};

use super::{turn_on::AbilityVersion, AbilityGrants, GrantRow, Pair, Reach, Stamp, StoreError};
use crate::{
    ability_changes::{
        image::Labels,
        store::{
            mutations::RuleSaveError,
            withdrawals::{Attempt, AttemptRefusal},
            LoadError, LockedStore,
        },
        SaveError,
    },
    agent_grants::AgentGrants,
    cingulate_client::preview_card::StandingAnswer,
};

pub use crate::ability_changes::store::{
    reads::{ReadItem, ReadScope},
    withdrawals::{ChangeHandoff, HandoffEnd, Settlement as WithdrawalSettlement},
};

/// Handoffs that may still finish after a permission removal was saved.
#[must_use = "wait for running changes before confirming the removal"]
pub struct ChangeDrain(pub(super) crate::ability_changes::store::withdrawals::Drain);

impl ChangeDrain {
    pub async fn wait(self) -> WithdrawalSettlement {
        self.0.wait().await
    }
}

#[cfg(any(test, permission_fixtures))]
pub mod fixture;
#[cfg(test)]
mod tests;

pub struct ChangePermission {
    grant: GrantRow,
    stamp: Stamp,
    attempt: Attempt,
    read_scope: ReadScope,
}

impl ChangePermission {
    pub fn grant(&self) -> &GrantRow {
        &self.grant
    }
    pub fn stamp(&self) -> Stamp {
        self.stamp
    }
    pub fn generation(&self) -> GrantGeneration {
        self.attempt.generation()
    }
    pub fn is_withdrawn(&self) -> bool {
        self.attempt.is_withdrawn()
    }
    pub async fn withdrawn(&self) {
        self.attempt.withdrawn().await;
    }
    pub fn read_scope(&self) -> &ReadScope {
        &self.read_scope
    }
}

/// A standing option derived from the exact policy decision under this attempt.
pub struct ChangeOffer {
    attempt: Attempt,
    key: RuleKey,
    stamp: Stamp,
    pair: Pair,
}

impl ChangeOffer {
    pub(crate) fn is_withdrawn(&self) -> bool {
        self.attempt.is_withdrawn()
    }
}

#[derive(Debug)]
pub enum ChangeError {
    Stopped,
    Unavailable,
    NotAllowed,
    Withdrawn,
    Store(StoreError),
    InvalidDecision,
}

impl From<LoadError> for ChangeError {
    fn from(error: LoadError) -> Self {
        match error {
            LoadError::Stopped => Self::Stopped,
            LoadError::Unavailable => Self::Unavailable,
        }
    }
}

impl From<AttemptRefusal> for ChangeError {
    fn from(error: AttemptRefusal) -> Self {
        match error {
            AttemptRefusal::Withdrawn => Self::Withdrawn,
            AttemptRefusal::Unavailable => Self::Unavailable,
        }
    }
}

pub enum HandoffError<E> {
    Permission(ChangeError),
    LastCheck(E),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StandingSave {
    Saved,
    NotSaved,
    Unconfirmed,
}

impl AbilityGrants {
    pub fn begin_change(
        &self,
        agent: &str,
        ability: &str,
        reach: &Reach,
        acts: bool,
        live: impl Fn() -> bool,
    ) -> Result<ChangePermission, ChangeError> {
        let store = self
            .organizer_changes
            .as_ref()
            .filter(|_| self.supports_changes(ability))
            .ok_or(ChangeError::Unavailable)?;
        let changes = store.load(live)?;
        let pair = Pair::new(agent, ability);
        let mut state = self.lock().map_err(ChangeError::Store)?;
        let stored = self.load_locked(&mut state).map_err(ChangeError::Store)?;
        let snapshot = self.tracked_snapshot_locked(&mut state, &stored, &pair);
        let grant = snapshot
            .row
            .filter(|row| row.covers(reach, acts))
            .ok_or(ChangeError::NotAllowed)?;
        let attempt = changes
            .begin_attempt(&grant)
            .map_err(|_| ChangeError::Unavailable)?
            .ok_or(ChangeError::NotAllowed)?;
        let read_scope = changes.read_scope(&grant).ok_or(ChangeError::Unavailable)?;
        Ok(ChangePermission {
            grant,
            stamp: snapshot.stamp,
            attempt,
            read_scope,
        })
    }

    fn with_change<T>(
        &self,
        permission: &ChangePermission,
        live: impl Fn() -> bool,
        check: impl FnOnce(&LockedStore<'_, &dyn Fn() -> bool>, &GrantRow) -> Result<T, ChangeError>,
    ) -> Result<T, ChangeError> {
        let live: &dyn Fn() -> bool = &live;
        let store = self
            .organizer_changes
            .as_ref()
            .ok_or(ChangeError::Unavailable)?;
        let changes = store.load(live)?;
        let pair = Pair::from(&permission.grant);
        let mut state = self.lock().map_err(|_| ChangeError::Unavailable)?;
        let stored = self
            .load_locked(&mut state)
            .map_err(|_| ChangeError::Unavailable)?;
        let snapshot = self.snapshot_locked(&state, &stored, &pair);
        changes.recheck_attempt(&permission.attempt, snapshot.row.as_ref())?;
        let row = snapshot
            .row
            .filter(|_| snapshot.stamp == permission.stamp)
            .ok_or(ChangeError::Withdrawn)?;
        check(&changes, &row)
    }

    /// Use the policy's decision to register reliance or bind the standing option
    /// to the exact pending change. The caller cannot supply a rule key to offer.
    pub fn decide_change(
        &self,
        permission: &ChangePermission,
        change: Change,
        facts: &TargetFacts,
        attempt: approval::Attempt,
        live: impl Fn() -> bool,
    ) -> Result<(Decision, Option<ChangeOffer>), ChangeError> {
        self.with_change(permission, live, |changes, grant| {
            let rules = changes
                .live_rules(grant, &facts.caller.computer)
                .map_err(|_| ChangeError::Unavailable)?;
            let rows = rule_rows(&rules);
            let decision = approval::decide(change, facts, RuleLookup::Readable(&rows), attempt);
            if let Decision::AllowedByStandingRule { pending } = &decision {
                let version = pending.rule_version().map(|version| version.0);
                let rule = rules
                    .iter()
                    .find(|rule| Some(rule.rule_version) == version)
                    .ok_or(ChangeError::InvalidDecision)?;
                changes.rely_on_rule(&permission.attempt, rule);
            }
            let offer = decision.standing_offer_key().map(|key| ChangeOffer {
                attempt: permission.attempt.for_offer(),
                key: key.clone(),
                stamp: permission.stamp,
                pair: Pair::from(grant),
            });
            Ok((decision, offer))
        })
    }

    /// Run a synchronous policy check with read-only views of the current rules.
    pub fn check_change<T>(
        &self,
        permission: &ChangePermission,
        computer: &str,
        live: impl Fn() -> bool,
        check: impl FnOnce(&[RuleRow]) -> T,
    ) -> Result<T, ChangeError> {
        self.with_change(permission, live, |changes, grant| {
            let rules = changes
                .live_rules(grant, computer)
                .map_err(|_| ChangeError::Unavailable)?;
            Ok(check(&rule_rows(&rules)))
        })
    }

    /// Hand off under both store locks. `last_check` must not await, do I/O, or
    /// reenter a permission store. Nothing is awaited before the first apply byte.
    pub fn hand_over<E>(
        &self,
        permission: ChangePermission,
        by_rule: bool,
        agents: &AgentGrants,
        live: impl Fn() -> bool,
        last_check: impl FnOnce() -> Result<(), E>,
    ) -> Result<ChangeHandoff, HandoffError<E>> {
        let drain = &agents.revoke_drain;
        self.with_change(&permission, live, |changes, _| {
            if by_rule != permission.attempt.relied_on_rule() || (by_rule && !drain.ready()) {
                return Err(ChangeError::Withdrawn);
            }
            if let Err(error) = last_check() {
                return Ok(Err(HandoffError::LastCheck(error)));
            }
            drain.while_checking_ready(|ready| {
                if by_rule && !ready {
                    return Err(ChangeError::Withdrawn);
                }
                Ok(Ok(changes.hand_over_checked(&permission.attempt)?))
            })
        })
        .map_err(HandoffError::Permission)?
    }

    pub fn capture_read_scope(
        &self,
        grant: &GrantRow,
        live: impl Fn() -> bool,
    ) -> Option<ReadScope> {
        self.organizer_changes
            .as_ref()?
            .load(live)
            .ok()?
            .read_scope(grant)
    }

    pub fn holds_change_generation(
        &self,
        agent: &str,
        ability: &str,
        stamp: Stamp,
        version: &AbilityVersion,
        generation: GrantGeneration,
        live: impl Fn() -> bool,
    ) -> bool {
        let Some(store) = &self.organizer_changes else {
            return false;
        };
        let Ok(changes) = store.load(live) else {
            return false;
        };
        let Ok(mut state) = self.lock() else {
            return false;
        };
        let Ok(stored) = self.load_locked(&mut state) else {
            return false;
        };
        let current = self.snapshot_locked(&state, &stored, &Pair::new(agent, ability));
        current.stamp == stamp
            && current.row.is_some_and(|row| {
                row.covers(&version.reach, version.acts)
                    && changes
                        .live_opt_in(&row)
                        .is_ok_and(|live| live == Some(generation))
            })
    }

    pub fn authorized_read(
        &self,
        permission: &ChangePermission,
        item: ReadItem,
        live: impl Fn() -> bool,
    ) -> Result<Option<AuthorizedRead>, ChangeError> {
        self.with_change(permission, live, |changes, _| {
            Ok(changes.authorized_read(permission.read_scope(), item))
        })
    }

    pub fn record_reads(
        &self,
        scope: &ReadScope,
        agent: &str,
        ability: &str,
        items: Vec<(ReadItem, bool)>,
        live: impl Fn() -> bool,
    ) {
        if items.is_empty() {
            return;
        }
        let Some(store) = &self.organizer_changes else {
            return;
        };
        let Ok(changes) = store.load(live) else {
            return;
        };
        let Ok(mut state) = self.lock() else {
            return;
        };
        let Ok(stored) = self.load_locked(&mut state) else {
            return;
        };
        let grant = self
            .snapshot_locked(&state, &stored, &Pair::new(agent, ability))
            .row;
        changes.record_reads(scope, grant.as_ref(), items);
    }

    /// The verified answer is consumed whether or not its rule can be saved.
    /// The labels name the place and its account on the Permissions page.
    pub fn save_standing_approval(
        &self,
        answer: StandingAnswer,
        key: &RuleKey,
        expect: SaveExpectation,
        (place, account): (String, String),
        live: impl Fn() -> bool,
        will_write: impl FnOnce(),
    ) -> StandingSave {
        let offer = answer.into_offer();
        if &offer.key != key || key.generation() != offer.attempt.generation() {
            return StandingSave::NotSaved;
        }
        let Some(store) = &self.organizer_changes else {
            return StandingSave::NotSaved;
        };
        let Ok(mut changes) = store.load(live) else {
            return StandingSave::NotSaved;
        };
        let Ok(mut state) = self.lock() else {
            return StandingSave::NotSaved;
        };
        let Ok(stored) = self.load_locked(&mut state) else {
            return StandingSave::NotSaved;
        };
        let current = self.snapshot_locked(&state, &stored, &offer.pair);
        let Some(grant) = current.row.filter(|_| current.stamp == offer.stamp) else {
            return StandingSave::NotSaved;
        };
        if !offer.attempt.made_change() {
            return StandingSave::NotSaved;
        }
        will_write();
        let labels = Labels { place, account };
        let now = cerebellum_core::runtime::clock::wall_clock_ms();
        match changes.save_rule(&grant, &key.caller().computer, key, expect, labels, now) {
            Ok(_) => StandingSave::Saved,
            Err(RuleSaveError::Store(SaveError::Unconfirmed))
                if !changes.proves_rule_absent(key) =>
            {
                StandingSave::Unconfirmed
            }
            Err(_) => StandingSave::NotSaved,
        }
    }
}

fn rule_rows(rules: &[&crate::ability_changes::image::Rule]) -> Vec<RuleRow> {
    rules
        .iter()
        .map(|rule| RuleRow {
            key: rule.key.to_rule_key(),
            rule_version: RuleVersion(rule.rule_version),
        })
        .collect()
}
