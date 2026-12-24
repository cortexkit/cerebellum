//! An answer that allows one call is saved nowhere, so no removal can find it.
//! The call keeps whose it is and asks before each step whether that agent
//! still exists.

use std::sync::Arc;

use crate::agent_grants::{AgentGrants, GrantHolder};

struct Answer {
    holder: GrantHolder,
    /// Knows which agents no longer exist.
    agents: Arc<AgentGrants>,
}

#[derive(Clone)]
pub(crate) struct OnceUse(Arc<Answer>);

impl OnceUse {
    pub(super) fn new(holder: GrantHolder, agents: &Arc<AgentGrants>) -> Self {
        let agents = Arc::clone(agents);
        Self(Arc::new(Answer { holder, agents }))
    }

    pub(crate) fn is_live(&self) -> bool {
        !self.0.agents.has_ended(self.0.holder.agent_id())
    }
}

impl std::fmt::Debug for OnceUse {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OnceUse")
            .field("holder", &self.0.holder)
            .finish_non_exhaustive()
    }
}

impl PartialEq for OnceUse {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for OnceUse {}
