//! Questions about the route that admitted an ability call.

use std::sync::Arc;

use cerebellum_core::identity::AcceptedBindFacts;
use cerebellum_permissions::cingulate_client::live_call::{LiveCall, NotLive};

/// A reading of the exact bound route that admitted the call, not a route
/// that was bound later with the same agent or session.
#[cfg_attr(
    not(any(mail_command_worker, test, organizer_changes_reviewed)),
    allow(dead_code, reason = "unreviewed builds do not run change workers")
)]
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
    /// A route source unable to prove the exact bind cannot admit a change.
    #[cfg_attr(
        not(any(mail_command_worker, test, organizer_changes_reviewed)),
        allow(dead_code, reason = "unreviewed builds do not run change workers")
    )]
    fn bind(
        self: Arc<Self>,
        _facts: &AcceptedBindFacts,
        _route: (u16, u32),
    ) -> Result<Box<dyn BindProof>, NotLive> {
        Err(NotLive::CallEnded)
    }
    #[cfg(ability_package_host_reviewed)]
    fn suppress_nested_browser(&self, address: (u16, u32, u64), conversation_key: &str) -> bool;
}
