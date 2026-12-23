//! Standing approvals for changes to Calendar, Contacts and Reminders, as
//! Permissions lists and removes them. A rule belongs to the opt-in of a grant,
//! so both stores are needed to say which rules are in force.

use super::{AbilityGrants, StoreError};
use crate::ability_changes::{
    image::Rule,
    store::{withdrawals::Drain, LockedStore, StoreState},
    SaveError,
};

#[derive(Default)]
pub(crate) struct ListedRules {
    pub(crate) rules: Vec<Rule>,
    /// The change store can't be read, or an interrupted save isn't finished.
    /// No rule is in force then, but that is not the same as having none.
    pub(crate) incomplete: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Removal {
    Removed,
    /// The rule couldn't be removed alone, so every opt-in and rule on this
    /// computer was.
    AllRemoved,
    /// Nothing to remove now, but this process removed the rule while a change
    /// it allowed was running, so that removal may still be unconfirmed.
    RemovedEarlier,
    NotFound,
}

impl AbilityGrants {
    /// The rules of every Fonso, or of `agent`. A removed rule stays listed
    /// while a change it allowed is still running.
    pub(crate) fn standing_rules(
        &self,
        agent: Option<&str>,
        request_live: impl Fn() -> bool,
    ) -> Result<ListedRules, StoreError> {
        let Some(store) = self
            .organizer_changes
            .as_ref()
            .filter(|_| self.has_machine_identity())
        else {
            return Ok(ListedRules::default());
        };
        let Ok(changes) = store.load(request_live) else {
            return Ok(ListedRules {
                rules: Vec::new(),
                incomplete: true,
            });
        };
        let incomplete = matches!(
            changes.state(),
            StoreState::Unreadable { .. } | StoreState::Recovering
        );
        let mut rules = self.rules_of_live_grants(&changes)?;
        for removed in changes.removed_rules() {
            if rules.iter().all(|rule| rule.id != removed.id) {
                rules.push(removed);
            }
        }
        if let Some(agent) = agent {
            rules.retain(|rule| rule.key.caller.agent_id == agent);
        }
        Ok(ListedRules { rules, incomplete })
    }

    fn rules_of_live_grants(
        &self,
        changes: &LockedStore<'_, impl Fn() -> bool>,
    ) -> Result<Vec<Rule>, StoreError> {
        if changes.image().is_none_or(|image| image.rules.is_empty()) {
            return Ok(Vec::new());
        }
        let mut state = self.lock()?;
        let stored = self.load_locked(&mut state)?;
        Ok(stored
            .values()
            .filter(|row| self.row_is_usable(&state, row))
            .flat_map(|row| changes.listed_rules(row))
            .collect())
    }

    /// Remove exactly this rule, never a later one for the same place. A store
    /// that can't be edited is emptied instead. An error means that nothing
    /// could be proven durable.
    ///
    /// The removal may be confirmed only after the returned changes have ended.
    pub(crate) fn remove_standing_rule(
        &self,
        id: &str,
        request_live: impl Fn() -> bool,
    ) -> Result<(Removal, Drain), SaveError> {
        // Without this computer's identity a stored rule allows nothing in this
        // run, but it can after a start that reads the identity again.
        let store = self
            .organizer_changes
            .as_ref()
            .filter(|_| self.has_machine_identity())
            .ok_or(SaveError::Unavailable)?;
        let mut changes = store
            .load(request_live)
            .map_err(|_| SaveError::Unavailable)?;
        let removal = match changes.state() {
            StoreState::Unreadable { .. } | StoreState::Recovering => {
                changes.empty(|| {})?;
                Removal::AllRemoved
            }
            StoreState::Usable | StoreState::Fresh => {
                if changes.remove_rule(id, |_| {})? {
                    Removal::Removed
                } else if changes.removed_while_running(id) {
                    Removal::RemovedEarlier
                } else {
                    Removal::NotFound
                }
            }
        };
        Ok((removal, changes.into_drain()))
    }
}
