//! An answer that allows one call is saved nowhere, so no removal can find it.
//! The call keeps whose it is and asks before each step whether that agent
//! still exists.

use std::sync::Arc;

use crate::agent_grants::{AgentGrants, GrantHolder};

#[derive(Clone)]
pub(crate) struct OnceUse {
    holder: GrantHolder,
    /// Knows which agents no longer exist.
    agents: Arc<AgentGrants>,
}

impl OnceUse {
    pub(super) fn new(holder: GrantHolder, agents: &Arc<AgentGrants>) -> Self {
        Self {
            holder,
            agents: Arc::clone(agents),
        }
    }

    pub(crate) fn is_live(&self) -> bool {
        !self.agents.has_ended(self.holder.agent_id())
    }
}

impl std::fmt::Debug for OnceUse {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OnceUse")
            .field("holder", &self.holder)
            .finish_non_exhaustive()
    }
}

impl PartialEq for OnceUse {
    fn eq(&self, other: &Self) -> bool {
        self.holder == other.holder && Arc::ptr_eq(&self.agents, &other.agents)
    }
}

impl Eq for OnceUse {}
