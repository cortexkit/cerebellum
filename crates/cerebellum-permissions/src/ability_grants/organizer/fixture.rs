//! Isolated organizer fixtures for tests of the service's wire handlers.

use std::{path::Path, sync::Arc};

use cerebellum_ability::changes::{
    approval::{RuleKey, SaveExpectation},
    target::GrantGeneration,
};

use super::{AbilityGrants, ChangeHandoff, GrantRow};
use crate::ability_changes::{
    self, image,
    store::{self, mutations, withdrawals},
};

mod values;
pub use values::{
    Attempt, Labels, Phase, Rule, RuleSaveError, SaveError, Step, StoreState, StoredAbility,
};
pub use withdrawals::AttemptRefusal;

pub enum Withdraw<'a> {
    Save(&'a [(&'a str, StoredAbility)]),
    Grant(&'a [(&'a str, StoredAbility)]),
    Rule(&'a str),
    Everything,
}

/// Owns an isolated store without giving tests an independent lock or image.
#[derive(Clone)]
pub struct Store(Arc<store::Store>);

impl Store {
    pub fn open(home: &Path) -> Self {
        Self(Arc::new(store::Store::open(home)))
    }

    pub fn bind(&self, grants: AbilityGrants) -> AbilityGrants {
        grants.with_organizer_changes(Some(Arc::clone(&self.0)))
    }

    pub fn bound(grants: &AbilityGrants) -> Self {
        Self(Arc::clone(grants.organizer_changes.as_ref().unwrap()))
    }

    pub fn fail_at(&self, faults: &[(Step, Phase)]) {
        self.0.fail_at(faults);
    }

    pub fn write_count(&self) -> usize {
        self.0.write_count()
    }

    pub fn state(&self) -> StoreState {
        self.0.load(|| true).unwrap().state().into()
    }

    pub fn while_locked<T>(&self, check: impl FnOnce() -> T) -> T {
        let _locked = self.0.load(|| true).unwrap();
        check()
    }

    pub fn highest_generation(&self) -> Option<u64> {
        self.0
            .load(|| true)
            .unwrap()
            .image()
            .map(|image| image.highest_generation)
    }

    pub fn has_opt_in(&self, agent: &str, ability: StoredAbility) -> bool {
        self.0
            .load(|| true)
            .unwrap()
            .image()
            .unwrap()
            .opt_ins
            .iter()
            .any(|row| row.agent_id == agent && row.ability == ability)
    }

    pub fn all_opt_ins_removed(&self) -> bool {
        self.0
            .load(|| true)
            .unwrap()
            .image()
            .is_some_and(|image| image.opt_ins.is_empty())
    }

    pub fn live_opt_in(&self, grant: &GrantRow) -> Result<Option<GrantGeneration>, SaveError> {
        self.0
            .load(|| true)
            .unwrap()
            .live_opt_in(grant)
            .map_err(Into::into)
    }

    pub fn enable_grants(&self, grants: &[&GrantRow], now: u64) -> Result<(), SaveError> {
        self.0
            .load(|| true)
            .unwrap()
            .enable_grants(grants, now)
            .map_err(Into::into)
    }

    pub fn replace_grants(&self, pairs: &[(&str, StoredAbility)]) -> Result<(), SaveError> {
        self.0
            .load(|| true)
            .unwrap()
            .replace_grants(pairs, || {}, || {})
            .map_err(Into::into)
    }

    pub fn begin_attempt(&self, grant: &GrantRow) -> Attempt {
        Attempt(
            self.0
                .load(|| true)
                .unwrap()
                .begin_attempt(grant)
                .unwrap()
                .unwrap(),
        )
    }

    pub fn begin_using_rule(&self, grant: &GrantRow, rule: Option<&Rule>) -> Attempt {
        let changes = self.0.load(|| true).unwrap();
        let attempt = changes.begin_attempt(grant).unwrap().unwrap();
        if let Some(rule) = rule {
            changes.rely_on_rule(&attempt, &rule.inner);
        }
        Attempt(attempt)
    }

    pub fn attempt_waits(&self, attempt: &Attempt, grant: Option<&GrantRow>) -> bool {
        self.0
            .load(|| true)
            .unwrap()
            .recheck_attempt(&attempt.0, grant)
            .is_ok()
    }

    pub fn hand_over(
        &self,
        attempt: Attempt,
        grant: Option<&GrantRow>,
        rule: Option<&Rule>,
    ) -> Option<ChangeHandoff> {
        let changes = self.0.load(|| true).unwrap();
        if let Some(rule) = rule {
            changes.rely_on_rule(&attempt.0, &rule.inner);
        }
        changes.hand_over(attempt.0, grant).ok()
    }

    pub fn hand_over_attempt(
        &self,
        attempt: Attempt,
        grant: &GrantRow,
    ) -> Result<ChangeHandoff, AttemptRefusal> {
        self.0
            .load(|| true)
            .unwrap()
            .hand_over(attempt.0, Some(grant))
    }

    pub fn withdraw(&self, withdrawal: Withdraw<'_>) -> super::ChangeDrain {
        let mut store = self.0.load(|| true).unwrap();
        match withdrawal {
            Withdraw::Save(pairs) => store.replace_grants(pairs, || {}, || ()).unwrap(),
            Withdraw::Grant(pairs) => store.revoke_grants(pairs, || {}, || ()),
            Withdraw::Rule(id) => {
                store.remove_rule(id, |_| {}).unwrap();
            }
            Withdraw::Everything => store.empty(|| {}).unwrap(),
        }
        super::ChangeDrain(store.into_drain())
    }

    pub fn live_rules(&self, grant: &GrantRow, computer: &str) -> Result<usize, SaveError> {
        self.0
            .load(|| true)
            .unwrap()
            .live_rules(grant, computer)
            .map(|rules| rules.len())
            .map_err(Into::into)
    }

    pub fn rule_id(&self, grant: &GrantRow, computer: &str) -> Option<String> {
        self.0
            .load(|| true)
            .unwrap()
            .live_rules(grant, computer)
            .ok()?
            .first()
            .map(|rule| rule.id.clone())
    }

    pub fn rules(&self) -> Vec<Rule> {
        self.0
            .load(|| true)
            .unwrap()
            .image()
            .map_or_else(Vec::new, |image| {
                image.rules.iter().cloned().map(Rule::new).collect()
            })
    }

    pub fn forget_reads(&self, grant: &GrantRow) {
        self.0.load(|| true).unwrap().forget_reads_for_test(grant);
    }

    pub fn hand_over_permission(&self, permission: super::ChangePermission) -> bool {
        self.hand_over(Attempt(permission.attempt), Some(&permission.grant), None)
            .is_some()
    }

    pub fn save_rule(
        &self,
        grant: &GrantRow,
        computer: &str,
        key: &RuleKey,
        expect: SaveExpectation,
        labels: Labels,
        now: u64,
    ) -> Result<Rule, RuleSaveError> {
        self.0
            .load(|| true)
            .unwrap()
            .save_rule(grant, computer, key, expect, labels, now)
            .map(Rule::new)
            .map_err(Into::into)
    }

    pub fn remove_rule(&self, id: &str) -> Result<bool, SaveError> {
        self.0
            .load(|| true)
            .unwrap()
            .remove_rule(id, |_| {})
            .map_err(Into::into)
    }
}

use super::super::settings_save::{OrganizerItem, SaveItem, SettingsSave};

/// A read-only trace of proposals that reached the real commit.
pub struct ObservedSave {
    pub row: GrantRow,
    pub stamp: super::Stamp,
    pub organizer: Option<(bool, Option<u64>)>,
}

pub fn reached(grants: &AbilityGrants) -> Vec<(StoreState, Vec<ObservedSave>)> {
    std::mem::take(&mut *grants.settings_save_probe.reached.lock().unwrap())
        .into_iter()
        .map(|(state, items)| {
            (
                state.into(),
                items
                    .into_iter()
                    .map(|item| ObservedSave {
                        row: item.row,
                        stamp: item.stamp,
                        organizer: item
                            .organizer
                            .map(|item| (item.changes, item.generation.map(|g| g.0))),
                    })
                    .collect(),
            )
        })
        .collect()
}

pub fn unsupported(grants: &AbilityGrants) -> &std::sync::atomic::AtomicBool {
    &grants.settings_save_probe.unsupported
}

pub fn revoke_stopped(grants: &AbilityGrants, agent: &str, ability: &str) -> bool {
    let (removed, _) =
        grants.revoke_with_changes(agent, ability, || false, || grants.revoke(agent, ability));
    removed.unwrap().unwrap().row_removed
}

/// Models a settings capture racing with another confirmed save or deletion.
pub struct FixtureSave {
    state: store::StoreState,
    item: SaveItem,
}

impl FixtureSave {
    pub fn capture(
        grants: &AbilityGrants,
        row: GrantRow,
        generation: Option<GrantGeneration>,
    ) -> Self {
        let stamp = grants.snapshot(&row.agent_id, &row.ability).unwrap().stamp;
        let state = grants
            .organizer_changes
            .as_ref()
            .unwrap()
            .load(|| true)
            .unwrap()
            .state();
        let organizer = Some(OrganizerItem {
            changes: true,
            generation,
        });
        Self {
            state,
            item: SaveItem {
                row,
                stamp,
                organizer,
            },
        }
    }

    pub fn passes(&self, grants: &AbilityGrants) -> bool {
        grants
            .with_checked_settings_save(
                None,
                super::super::settings_save::CapturedSave {
                    state: Some(self.state),
                    items: vec![self.item.clone()],
                },
                || true,
                None,
                |_, _| true,
                |_| Ok(()),
            )
            .unwrap()
            .is_some()
    }

    pub fn commit(self, grants: &AbilityGrants) -> bool {
        matches!(
            grants.with_checked_settings_save(
                None,
                super::super::settings_save::CapturedSave {
                    state: Some(self.state),
                    items: vec![self.item]
                },
                || true,
                None,
                |_, _| true,
                |checked| checked.commit(),
            ),
            Ok(Some(SettingsSave::Saved(_)))
        )
    }
}
