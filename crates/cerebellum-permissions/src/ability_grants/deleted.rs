//! Remove every row of an agent that no longer exists. Its id never comes
//! back, so rows of other computers go too.

use std::collections::BTreeSet;

use super::{AbilityGrants, AccessState, CommittedChange, Pair, StoreError};
#[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
use crate::ability_changes::{
    store::{mutations::AgentRows, withdrawals::Drain},
    SaveError,
};
use cerebellum_core::file_replace::ReplaceError;

#[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
impl AbilityGrants {
    /// Every agent that may make changes, by the file with the opt-ins. A
    /// standing approval never outlives its opt-in, so that names all of them.
    /// A file that can't be read names none.
    pub fn agents_with_changes(&self) -> BTreeSet<String> {
        self.organizer_changes
            .as_ref()
            .and_then(|store| {
                let changes = store.load(|| true).ok()?;
                let opt_ins = changes.image()?.opt_ins.iter();
                Some(opt_ins.map(|row| row.agent_id.clone()).collect())
            })
            .unwrap_or_default()
    }

    /// Remove the agent's opt-ins and standing approvals, and refuse every
    /// later one. Call this before [`Self::remove_agent`]. The returned changes
    /// were already handed to the helper. Wait for them after every removal.
    ///
    /// A file that can't be read is left as it is, because emptying it would
    /// take the opt-ins of the other agents too.
    pub fn delete_agent_changes(
        &self,
        agent: &str,
    ) -> (Option<(usize, usize)>, super::organizer::ChangeDrain) {
        let (removed, drain) = self.remove_changes_of(agent);
        (
            removed.ok().map(|rows| (rows.opt_ins, rows.rules)),
            super::organizer::ChangeDrain(drain),
        )
    }

    pub(crate) fn remove_changes_of(&self, agent: &str) -> (Result<AgentRows, SaveError>, Drain) {
        let Some(store) = &self.organizer_changes else {
            return (Ok(AgentRows::default()), Drain::default());
        };
        let Ok(mut changes) = store.load_for_revoke(|| true) else {
            return (Err(SaveError::Unavailable), Drain::default());
        };
        // The grants stay until the next step. Without this, a save that
        // Settings has already confirmed could turn changes on again before it.
        if let Ok(mut state) = self.lock() {
            state.end_agent(agent);
        }
        let removed = changes.remove_agent(agent);
        (removed, changes.into_drain())
    }
}

impl AbilityGrants {
    /// Save nothing for the agents in this set, which the caller can add to, and
    /// let no saved row of theirs allow anything.
    pub fn with_ended_agents(mut self, ended: crate::deleted_fonso::EndedAgents) -> Self {
        self.grants.share_ended_agents(ended);
        self
    }

    /// The agent no longer exists. This works also while its rows can't be
    /// removed.
    pub fn end_agent(&self, agent: &str) -> Result<(), StoreError> {
        self.lock()?.end_agent(agent);
        Ok(())
    }

    /// Every agent that the grant file names, those that no longer exist
    /// included: their rows are still to be removed.
    pub fn agents_with_rows(&self) -> Result<BTreeSet<String>, StoreError> {
        let mut state = self.lock()?;
        let stored = self.load_locked(&mut state)?;
        Ok(stored
            .keys()
            .chain(state.rows().keys())
            .map(|pair| pair.agent_id.clone())
            .collect())
    }

    /// Remove the agent's rows in one write and refuse every later one, turn-on
    /// answers that are on their way included. `capture` runs before the lock
    /// is released, as for a person's removal.
    pub fn remove_agent<T>(
        &self,
        agent: &str,
        capture: impl FnOnce() -> T,
    ) -> Result<(Vec<CommittedChange>, T), StoreError> {
        let mut state = self.lock()?;
        state.end_agent(agent);
        let mut stored = self.load_locked(&mut state)?;
        let mut publishing = self.grants.publish(&mut state);
        let mut pairs: BTreeSet<Pair> = stored
            .keys()
            .chain(publishing.rows().keys())
            .filter(|pair| pair.agent_id == agent)
            .cloned()
            .collect();
        let named = stored.keys().any(|pair| pair.agent_id == agent);
        if named {
            stored.retain(|pair, _| pair.agent_id != agent);
            let changed: Vec<_> = pairs.iter().cloned().collect();
            if let Err(error) = Self::save_pairs(&mut publishing, &changed, &stored) {
                if matches!(error, ReplaceError::AfterRename(_)) {
                    for pair in changed {
                        publishing.owe_notice(pair);
                    }
                }
                return Err(error.into());
            }
        } else if publishing
            .unconfirmed_revokes
            .keys()
            .any(|pair| pair.agent_id == agent)
        {
            publishing.confirm_survivor(&stored)?;
        }
        publishing
            .rows_mut()
            .retain(|pair, _| pair.agent_id != agent);
        // A withdrawal whose save was uncertain is confirmed only now.
        publishing.unconfirmed_revokes.retain(|pair, _| {
            let other = pair.agent_id != agent;
            if !other {
                pairs.insert(pair.clone());
            }
            other
        });
        let changes = pairs
            .into_iter()
            .map(|pair| {
                publishing.bump(pair.clone());
                CommittedChange::new(pair, AccessState::None, true)
            })
            .collect();
        drop(publishing);
        Ok((changes, capture()))
    }
}
