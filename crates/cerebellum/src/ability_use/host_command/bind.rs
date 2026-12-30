use std::sync::Arc;

use crate::{AcceptedBindFacts, RouteBindings};

/// Bind the exact admitted route, not another route with the same agent or session.
/// The request identity and validated key stay with this invocation.
pub(crate) struct Bind {
    routes: Arc<RouteBindings>,
    sequence: Option<u64>,
    facts: AcceptedBindFacts,
}

impl Bind {
    pub(in super::super) fn new(call: &super::Call<'_, '_>) -> Self {
        Self {
            routes: Arc::clone(&call.planes.routes),
            sequence: call
                .planes
                .routes
                .bind_sequence(call.frame.header.channel, call.frame.header.epoch),
            facts: call.facts.clone(),
        }
    }

    pub(in super::super) fn present(&self, channel: u16, epoch: u32) -> bool {
        self.routes.get(channel, epoch).is_some_and(|mut current| {
            // These are per-request annotations, not authority from route.bind.
            current.identity.witness = self.facts.identity.witness.clone();
            current.identity.origin = self.facts.identity.origin.clone();
            current == self.facts
        }) && self.sequence.is_some()
            && self.routes.bind_sequence(channel, epoch) == self.sequence
    }
}
