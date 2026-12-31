//! Questions about the route that admitted an ability call.

use std::sync::Arc;

use cerebellum_core::identity::AcceptedBindFacts;
use cerebellum_permissions::cingulate_client::live_call::{LiveCall, NotLive};

/// A reading of the exact bound route that admitted the call, not a route
/// that was bound later with the same agent or session.
#[cfg(any(mail_command_worker, test, organizer_changes_reviewed))]
pub(crate) trait BindProof: Send + Sync {
    fn present(&self, channel: u16, epoch: u32) -> bool;
}

pub(crate) trait AbilityRoutes: Send + Sync {
    fn is_bound(&self, channel: u16, epoch: u32) -> bool;
    fn live(
        self: Arc<Self>,
        facts: &AcceptedBindFacts,
        route: (u16, u32),
    ) -> Result<LiveCall, NotLive>;
    #[cfg(any(mail_command_worker, test, organizer_changes_reviewed))]
    fn bind(self: Arc<Self>, facts: &AcceptedBindFacts, route: (u16, u32)) -> Box<dyn BindProof>;
    #[cfg(ability_package_host_reviewed)]
    fn suppress_nested_browser(&self, address: (u16, u32, u64), conversation_key: &str) -> bool;
}
