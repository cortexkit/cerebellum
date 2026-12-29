//! Remove every row of an agent that no longer exists. Its id never comes
//! back, so rows of other computers go too.

use std::collections::BTreeSet;

use super::{AbilityGrants, AccessState, CommittedChange, Pair, StoreError};
use cerebellum_core::file_replace::ReplaceError;

impl AbilityGrants {
    /// Save nothing for the agents in this set, which the caller can add to, and
    /// let no saved row of theirs allow anything.
    pub(crate) fn with_ended_agents(mut self, ended: crate::deleted_fonso::EndedAgents) -> Self {
        self.grants.share_ended_agents(ended);
        self
    }

    /// The agent no longer exists. This works also while its rows can't be
    /// removed.
    pub(crate) fn end_agent(&self, agent: &str) -> Result<(), StoreError> {
        self.lock()?.end_agent(agent);
        Ok(())
    }

    /// Every agent that the grant file names, those that no longer exist
    /// included: their rows are still to be removed.
    pub(crate) fn agents_with_rows(&self) -> Result<BTreeSet<String>, StoreError> {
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
    pub(crate) fn remove_agent<T>(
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
