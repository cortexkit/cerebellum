//! Remove every row of an agent that no longer exists. Its id never comes
//! back, so rows of other computers and expired ones go too.

use std::collections::BTreeSet;

use super::{
    lock, AgentGrantStoreError, AgentGrantStoreState, AgentGrants, GrantState, LegacyGrantStores,
};
use crate::deleted_fonso::Counts;

impl AgentGrants {
    /// Every agent that a readable grant file names, those that no longer exist
    /// included: their rows are still to be removed.
    pub fn agents_with_rows(&self) -> BTreeSet<String> {
        let mut agents = BTreeSet::new();
        {
            let state = self.state.lock();
            if let Ok(stored) = state.stored() {
                agents.extend(
                    stored
                        .grants
                        .iter()
                        .map(|row| row.holder.agent_id().to_owned()),
                );
            }
            agents.extend(state.shared().iter().map(|row| row.agent_id().to_owned()));
            agents.extend(state.removals.agents());
        }
        agents.extend(self.fleet.agents_waiting());
        agents.extend(lock(&self.app_approval_exceptions).agents());
        if let Some(legacy) = &self.legacy {
            legacy.collect_agents(&mut agents);
        }
        agents
    }

    /// Remove the agent's rows from all grant files and refuse every later one.
    /// `counts` has what is durably gone, also when a later file fails.
    pub async fn remove_agent(
        &self,
        agent: &str,
        counts: &mut Counts,
    ) -> Result<(), AgentGrantStoreError> {
        let local = crate::blocking_permits::block_in_place_if_supported(|| {
            self.remove_local_agent(agent, counts)
        });
        // The agent has ended by now, so its signed records are refused for good
        // when all of them are looked at again.
        let shared = self.drop_shared_of_ended(agent, counts).await;
        local.and(shared)
    }

    fn remove_local_agent(
        &self,
        agent: &str,
        counts: &mut Counts,
    ) -> Result<(), AgentGrantStoreError> {
        // The same order as a person's removal: first the registry of running
        // uses, then the grants.
        let _active = lock(&self.active);
        let mut state = self.state.write();
        // An answer that is waiting for this lock must not add a row afterwards.
        self.ended.insert(agent);
        self.recover_for_write(&mut state)?;
        let mut next = state.stored().as_ref().map_err(Clone::clone)?.clone();
        let before = next.grants.len();
        next.grants.retain(|row| row.holder.agent_id() != agent);
        let removed = before - next.grants.len();
        if removed > 0 {
            self.publish(&mut state, next, self.now_ms(), &[], None)?;
            counts.add("agent_grants", removed);
        }
        // The exceptions go last. Without them a setting could grant an app.
        let removed = lock(&self.app_approval_exceptions).remove_agent(agent)?;
        counts.add("app_approval_exceptions", removed);
        let removed = state.removals.remove_agent(agent)?;
        counts.add("permission_removals", removed);
        match &self.legacy {
            Some(legacy) => legacy.remove_agent(agent, counts),
            None => Ok(()),
        }
    }

    /// Whether the agent no longer exists. A row it still has allows nothing,
    /// whether or not its removal worked. [`Self::usable_row`] and
    /// `live_grants`, through which every permission is found or checked again,
    /// ask this. Only what writes or removes rows reads them without it.
    pub fn has_ended(&self, agent: &str) -> bool {
        self.ended.contains(agent)
    }

    /// The agent has ended, and nothing of it was removed yet.
    #[cfg(any(test, permission_fixtures))]
    pub fn end_for_test(&self, agent: &str) {
        self.ended.insert(agent);
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn assert_ended_app_writes_are_refused(&self, agent: &str) {
        use super::{AgentGrant, GrantHolder, GrantSubject, SETTING_APP_APPROVAL};

        assert!(self.has_ended(agent), "the fixture Fonso must have ended");
        let now = self.now_ms();
        let mut row = AgentGrant {
            id: String::new(),
            holder: GrantHolder::Head {
                agent_id: agent.into(),
            },
            subject: GrantSubject::App("com.example.maps".into()),
            browser_target: None,
            machine_uuid: self
                .machine_uuid()
                .expect("fixture machine identity")
                .into(),
            granted_at_ms: now,
            expires_at_ms: None,
            card_ref: Some("card".into()),
            max_level: 4,
            hazards: vec![],
            team_id: Some("TEAM".into()),
            designated_requirement: Some("signed requirement".into()),
        };
        assert!(self.upsert_app_answer(row.clone(), now).is_err());
        row.card_ref = Some(SETTING_APP_APPROVAL.into());
        assert!(self.issue_from_app_setting(row, now).is_err());
    }

    /// Whether `next` has a new row for an agent that no longer exists.
    pub(super) fn adds_ended_agent(&self, state: &GrantState, next: &AgentGrantStoreState) -> bool {
        next.grants.iter().any(|row| {
            self.ended.contains(row.holder.agent_id())
                && !state
                    .stored()
                    .as_ref()
                    .is_ok_and(|current| current.grants.contains(row))
        })
    }
}

/// These files are read only until `agent-grants.json` exists, but they stay on
/// the disk with their rows.
impl LegacyGrantStores {
    fn collect_agents(&self, agents: &mut BTreeSet<String>) {
        for storage in [&self.browser, &self.user_browser] {
            if let Ok(state) = storage.load() {
                agents.extend(state.grants.into_iter().map(|row| row.agent_id));
            }
        }
        if let Ok(state) = self.apps.load() {
            agents.extend(state.records.into_iter().map(|row| row.agent_project_id));
        }
    }

    fn remove_agent(&self, agent: &str, counts: &mut Counts) -> Result<(), AgentGrantStoreError> {
        for (store, storage) in [
            ("browser", &self.browser),
            ("user_browser", &self.user_browser),
        ] {
            let failed = |error: crate::browser_standing_grants::StandingGrantStoreError| {
                legacy(store, error)
            };
            let mut state = storage.load().map_err(failed)?;
            let before = state.grants.len();
            state.grants.retain(|row| row.agent_id != agent);
            if state.grants.len() != before {
                storage.save(&state).map_err(failed)?;
                counts.add("browser_standing_grants", before - state.grants.len());
            }
        }
        let failed = |error: crate::computer_grants::GrantStoreError| legacy("apps", error);
        let mut state = self.apps.load().map_err(failed)?;
        let before = state.records.len();
        state.records.retain(|row| row.agent_project_id != agent);
        if state.records.len() != before {
            self.apps.save(&state).map_err(failed)?;
            counts.add("computer_grants", before - state.records.len());
        }
        Ok(())
    }
}

fn legacy(store: &'static str, error: impl std::fmt::Display) -> AgentGrantStoreError {
    AgentGrantStoreError::Legacy {
        store,
        detail: error.to_string(),
    }
}
