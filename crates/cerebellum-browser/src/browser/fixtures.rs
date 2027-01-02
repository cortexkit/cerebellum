use super::{BrowserPlane, BrowserToolDefinition, ContextState, GrantStore, LateEvent};
use crate::snapshot_store::{RefCandidate, RefResolution, SnapshotError};
use cerebellum_core::identity::RouteIdentity;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

pub(super) mod refusals;
pub use refusals::browser_error_replies;

impl BrowserPlane {
    /// Supply fixture grants without replacing the plane's session gate.
    pub fn with_grants_installed(mut self, mut grants: GrantStore) -> Self {
        // Other grants change nothing about what the person has said no to.
        if let Ok(previous) = self.grants.try_lock() {
            grants = grants.with_declined_sites(Arc::clone(previous.declined_sites()));
        }
        self.grants = Arc::new(Mutex::new(grants));
        self
    }

    pub async fn queue_event(&self, identity: &RouteIdentity, event: LateEvent) {
        let mut state = self.state.lock().await;
        state
            .late_events
            .entry(identity.conversation_key.clone())
            .or_default()
            .push_back(event);
    }

    #[doc(hidden)]
    pub fn activity_lines_for_test(&self) -> String {
        assert!(self.activity.flush(Duration::from_secs(2)));
        self.activity.lines()
    }

    pub async fn snapshot_pin_count_for_test(
        &self,
        identity: &RouteIdentity,
        snapshot_id: &str,
    ) -> usize {
        self.state
            .lock()
            .await
            .contexts
            .get(&identity.conversation_key)
            .map(|context| context.snapshots.pin_count(snapshot_id))
            .unwrap_or_default()
    }

    pub async fn text_snapshot_pin_count_for_test(
        &self,
        identity: &RouteIdentity,
        snapshot_id: &str,
    ) -> usize {
        self.snapshot_pin_count_for_test(identity, snapshot_id)
            .await
    }
}

pub fn browser_tool_definitions_with(
    additional: Vec<BrowserToolDefinition>,
) -> Vec<BrowserToolDefinition> {
    let mut definitions = super::browser_tool_definitions();
    // Service-wide management operations stand between the browser's own.
    let capture = definitions
        .iter()
        .position(|row| row.name == super::operations::CAPTURE_LOGIN)
        .expect("capture has a browser result schema");
    let additional = additional.into_iter().map(|mut definition| {
        definition.result_schema = super::with_bounded_call_results(definition.result_schema);
        definition
    });
    definitions.splice(capture..capture, additional);
    definitions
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
