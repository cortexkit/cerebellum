use super::{BrowserPlane, BrowserToolDefinition, ContextState};
use crate::snapshot_store::{RefCandidate, RefResolution, SnapshotError};
use cerebellum_core::identity::RouteIdentity;

pub(super) mod refusals;
pub use refusals::browser_error_replies;

pub fn browser_tool_definitions_with(
    additional: Vec<BrowserToolDefinition>,
) -> Vec<BrowserToolDefinition> {
    super::browser_tool_definitions_with(additional)
}

pub async fn insert_context(plane: &BrowserPlane, key: &str, identity: RouteIdentity) {
    plane
        .state
        .lock()
        .await
        .contexts
        .insert(key.into(), ContextState::new(identity));
}

pub async fn resolve_context_ref(
    plane: &BrowserPlane,
    identity: &RouteIdentity,
    snapshot: &str,
    reference: &str,
    candidates: &[RefCandidate],
) -> Option<Result<RefResolution, SnapshotError>> {
    let state = plane.state.lock().await;
    let context = state.contexts.get(&identity.conversation_key)?;
    Some(
        context
            .snapshots
            .resolve_ref(snapshot, reference, context.epoch.value(), candidates),
    )
}

pub async fn has_context(plane: &BrowserPlane, key: &str) -> bool {
    plane.state.lock().await.contexts.contains_key(key)
}

pub fn admit_current_browser_activity(
    identity: &RouteIdentity,
) -> Result<cerebellum_computer::dispatch::MayAct, cerebellum_computer::dispatch::MayNotAct> {
    super::activity::admit_current(identity)
}

pub fn perform_browser_activity<T>(
    admission: cerebellum_computer::dispatch::MayAct,
    effect: impl FnOnce() -> T,
) -> T {
    super::activity::perform(admission, effect)
}
