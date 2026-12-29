//! Resolve permission inputs over the module's live daemon connection.

use cerebellum_core::identity::AcceptedBindFacts;
use subc_protocol::{scope::ScopeKind, session::ModuleControlRequestFromModule};

use crate::permission_scope::{self, worker_parent, HeadRefusal, ResolvedWorker};
use crate::scope_watch::{ControlAnswer, ScopeRevocation};

/// The accepted route session and the head scope a call's badge belongs to.
/// A worker's scope follows the parent link the daemon stamped, so the head's
/// direct turn end covers its workers' badges too. The route session is what
/// a Broca event names. Neither is read from the request body.
pub(crate) fn cursor_session(
    facts: &AcceptedBindFacts,
) -> crate::computer_capability::cursor::BadgeSession {
    let facts = facts.head_context();
    use crate::computer_capability::cursor::{BadgeSession, SessionScope};
    let scope = facts.scope.as_ref().and_then(|stamp| match stamp.kind {
        ScopeKind::Head if stamp.owner_authorized => Some(SessionScope {
            scope_ref: stamp.scope_ref.clone(),
            epoch: stamp.scope_epoch,
        }),
        ScopeKind::Worker => worker_parent(facts).map(|parent| SessionScope {
            scope_ref: parent.scope_ref,
            epoch: parent.scope_epoch,
        }),
        _ => None,
    });
    BadgeSession {
        scope,
        #[cfg(any(target_os = "macos", test))]
        route_session: facts.identity.conversation_key.clone(),
    }
}

pub(crate) async fn resolve_worker(
    facts: &AcceptedBindFacts,
    scopes: &ScopeRevocation,
) -> Result<Option<ResolvedWorker>, HeadRefusal> {
    permission_scope::resolve_worker(facts, |owner, scope_ref| async move {
        let timeout = crate::call_context::CALL_DEADLINE
            .try_with(|deadline| deadline.saturating_duration_since(tokio::time::Instant::now()))
            .map_or(scopes.describe_timeout, |remaining| {
                remaining.min(scopes.describe_timeout)
            });
        let answer = scopes
            .control
            .request_connected(
                &ModuleControlRequestFromModule::ScopeDescribe { owner, scope_ref },
                timeout,
            )
            .await;
        match answer {
            Some(ControlAnswer::Response(body)) => Some(body),
            _ => None,
        }
    })
    .await
}

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod dispatch_tests;

#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::{Arc, Mutex};

    use serde_json::{json, Value};

    pub(crate) fn live_head() -> Value {
        json!({
            "op":"scope.describe", "status":"live", "scope_epoch":7,
            "daemon_incarnation":"daemon-test", "owner_synced":true, "owner_configured":true,
            "scope":{"owner":{"kind":"reserved","module_id":"prefrontal"},
                "owner_authorized":true, "ref":"sc_head_alf", "scope_epoch":7, "kind":"head",
                "attributes":{"agent_id":"test-project"}}
        })
    }

    /// Exercise the production channel-0 request tracker with a scripted daemon.
    pub(crate) fn describe(
        planes: &crate::Planes,
        answer: Value,
    ) -> (Arc<Mutex<Value>>, Arc<Mutex<Vec<Value>>>) {
        let answer = Arc::new(Mutex::new(answer));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (tx, mut rx) = tokio::sync::mpsc::channel::<subc_protocol::Frame>(8);
        if planes.scopes.control.connect(&tx) {
            let scopes = planes.scopes.clone();
            let answer = answer.clone();
            let requests = requests.clone();
            tokio::spawn(async move {
                let _connection = tx;
                while let Some(frame) = rx.recv().await {
                    assert_eq!(frame.header.channel, 0);
                    requests
                        .lock()
                        .unwrap()
                        .push(serde_json::from_slice(&frame.body).unwrap());
                    scopes.control.deliver(
                        frame.header.corr,
                        super::ControlAnswer::Response(answer.lock().unwrap().clone()),
                    );
                }
            });
        }
        (answer, requests)
    }
}
