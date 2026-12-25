//! Remove every rule of an agent that no longer exists, its "Don't allow" rules
//! included: they protect against an agent that can never act again.

use std::collections::BTreeSet;

use super::{AddError, Effect, Error, Store};
use crate::mail_handoffs::Drain;

impl Store {
    /// Save nothing for the agents in this set, which the caller can add to, and
    /// let no saved rule of theirs allow an email.
    pub(crate) fn with_ended_agents(mut self, ended: crate::deleted_fonso::EndedAgents) -> Self {
        std::sync::Arc::get_mut(&mut self.state)
            .expect("a store that is being built isn't shared yet")
            .get_mut()
            .ended = ended;
        self
    }

    /// Every agent that the rule file names, those that no longer exist included:
    /// their rules are still to be removed.
    pub(crate) async fn agents_with_rules(&self) -> Result<BTreeSet<String>, Error> {
        Ok(self
            .list(None)
            .await?
            .into_iter()
            .map(|rule| rule.agent_id)
            .collect())
    }

    /// Remove the agent's rules in one edit and refuse every later one. Returns
    /// how many there were, and the Sends to wait for.
    pub(crate) async fn remove_agent(&self, agent: &str) -> Result<(usize, Drain), Error> {
        let mut state = self.state.lock().await;
        // A rule that is waiting for this lock must not be saved afterwards.
        state.ended.insert(agent);
        let (rows, present) = self.storage.load(&mut state, || true)?;
        let (removed, kept): (Vec<_>, Vec<_>) =
            rows.iter().cloned().partition(|row| row.agent_id == agent);
        if !removed.is_empty() {
            // If the edit is interrupted, no Allow of the agent comes back.
            let safe = rows
                .into_iter()
                .filter(|row| row.agent_id != agent || row.effect == Effect::Block)
                .collect();
            let saved = self.storage.write(&mut state, safe, kept, present);
            for row in &removed {
                if saved.is_ok()
                    || (saved == Err(AddError::SaveUnconfirmed) && row.effect == Effect::Allow)
                {
                    state.withdraw_reviews(row);
                    self.keep_listed(&mut state, row);
                }
            }
            saved.map_err(AddError::ordinary)?;
        } else if present {
            // An earlier removal may have failed only at its last sync.
            self.storage.sync_present_store()?;
        }
        Ok((removed.len(), self.handoffs.for_agent(agent)))
    }
}
