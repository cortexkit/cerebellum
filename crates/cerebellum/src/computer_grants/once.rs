//! An answer that allows one call is saved nowhere, so no removal can find it.
//! The call keeps whose it is and asks before each step whether that agent
//! still exists, and whether the person has refused the app since.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::agent_grants::{AgentGrants, GrantHolder};
#[cfg(takeover_timed_approval_reviewed)]
use crate::cingulate_client::answer_time::Applying;

struct Answer {
    holder: GrantHolder,
    /// Knows which agents no longer exist.
    agents: Arc<AgentGrants>,
    /// See [`super::ComputerGrants::app_refusal`].
    refused: Option<Arc<AtomicBool>>,
    /// When the person gave it, as far as that is known.
    #[cfg(takeover_timed_approval_reviewed)]
    answered: Option<Applying>,
}

#[derive(Clone)]
pub(crate) struct OnceUse(Arc<Answer>);

impl OnceUse {
    pub(super) fn new(
        holder: GrantHolder,
        agents: &Arc<AgentGrants>,
        refused: Option<Arc<AtomicBool>>,
        #[cfg(takeover_timed_approval_reviewed)] answered: Option<Applying>,
    ) -> Self {
        Self(Arc::new(Answer {
            holder,
            agents: Arc::clone(agents),
            refused,
            #[cfg(takeover_timed_approval_reviewed)]
            answered,
        }))
    }

    #[cfg(takeover_timed_approval_reviewed)]
    pub(super) fn answered(&self) -> Option<Applying> {
        self.0.answered
    }

    pub(crate) fn is_live(&self) -> bool {
        let refused = |app: &Arc<AtomicBool>| app.load(Ordering::Acquire);
        !self.0.agents.has_ended(self.0.holder.agent_id())
            && !self.0.refused.as_ref().is_some_and(refused)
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
