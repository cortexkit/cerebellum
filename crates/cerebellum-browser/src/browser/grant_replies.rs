use std::{future::Future, sync::Arc};

use serde_json::{json, Map, Value};

use super::{BrowserError, LateEvent};
use cerebellum_permissions::agent_grants::AgentGrants;

tokio::task_local! {
    static GRANT_REPLY_STORE: Option<Arc<AgentGrants>>;
}

/// Use the dispatcher's grant store when formatting typed refusals. The
/// ordinary finalizer only sees JSON, after the refusal's type has been erased.
#[doc(hidden)]
pub fn with_grant_reply_store<F: Future>(
    store: Option<Arc<AgentGrants>>,
    dispatch: F,
) -> impl Future<Output = F::Output> {
    GRANT_REPLY_STORE.scope(store, dispatch)
}

pub(super) fn error_reply(error: BrowserError, context: Value) -> Value {
    let may_need_grant = matches!(
        error,
        BrowserError::PageChangedSinceSnapshot { .. }
            | BrowserError::PageNavigatedDuringRead { .. }
    );
    let mut object = Map::new();
    object.insert("outcome".into(), Value::String(error.outcome().into()));
    object.insert("remedy".into(), Value::String(error.remedy()));
    object.insert("context".into(), context);
    if let Some(detail) = error.detail() {
        object.insert("detail".into(), detail);
    }
    if matches!(
        error,
        BrowserError::ClickUnconfirmed | BrowserError::TargetChanged { focused: true, .. }
    ) {
        object.insert("effect_status".into(), json!("effect_indeterminate"));
    }
    if matches!(error, BrowserError::TargetChanged { focused: false, .. }) {
        object.insert("effect_status".into(), json!("not_dispatched"));
    }
    if let BrowserError::SessionStateUnavailable = error {
        object.insert(
            "stage".into(),
            Value::String(crate::browser_session::BROWSER_SESSION_LOCK_STAGE.into()),
        );
    }
    if let BrowserError::HumanInControl {
        origin,
        expires_in_ms,
    } = error
    {
        object.insert("origin".into(), Value::String(origin));
        object.insert("expires_in_ms".into(), json!(expires_in_ms));
    }
    let mut reply = Value::Object(object);
    if may_need_grant {
        finalize_grant_advice(&mut reply);
    }
    reply
}

pub(super) fn late_event_reply(event: LateEvent) -> Value {
    let needs_grant = matches!(event, LateEvent::AuthorizationDenied { .. });
    let outcome = event.outcome();
    let remedy = event.remedy();
    let detail = match event {
        LateEvent::NavigationPolicyRejected { reason_code } => json!({"reason_code":reason_code}),
        LateEvent::AuthorizationDenied { reason } => json!({"reason":reason}),
        _ => json!({}),
    };
    let mut reply = json!({"outcome":outcome,"remedy":remedy,"detail":detail,"url_final":Value::Null,"lifecycle":[],"inflight_count":0});
    if needs_grant {
        finalize_grant_advice(&mut reply);
    }
    reply
}

fn finalize_grant_advice(reply: &mut Value) {
    let _ = GRANT_REPLY_STORE.try_with(|store| {
        if let Some(store) = store {
            cerebellum_permissions::permission_cards::finalize_known_grant_reply(reply, store);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_grants::{
        FilesystemAgentGrantStorage, LegacyGrantStores, AGENT_GRANT_STORE_FILE,
        PENDING_GRANT_RECOVERY_REMEDY,
    };

    async fn assert_remedy_only_changes_while_fenced(make_reply: impl Fn() -> Value) {
        let before = make_reply();
        let healthy = Arc::new(AgentGrants::in_memory(Some("test-machine".into())));
        let reply = with_grant_reply_store(Some(healthy), async { make_reply() }).await;
        assert_eq!(
            serde_json::to_vec(&reply).unwrap(),
            serde_json::to_vec(&before).unwrap()
        );

        let scratch = cortexkit_test_support::ScratchDir::new("fenced-own-browser-remedy");
        let path = scratch.path().join(AGENT_GRANT_STORE_FILE);
        std::fs::write(path.with_extension("json.pending"), b"corrupt marker").unwrap();
        let fenced = Arc::new(AgentGrants::open(
            Arc::new(
                FilesystemAgentGrantStorage::new(&path)
                    .with_format_floor(cerebellum_core::format_floor::FormatFloor::isolated()),
            ),
            &LegacyGrantStores::beside(&path),
            Some("test-machine".into()),
        ));
        assert!(fenced.pending_recovery_remedy().is_some());
        let reply = with_grant_reply_store(Some(fenced), async { make_reply() }).await;
        let mut expected = before;
        expected["remedy"] = json!(PENDING_GRANT_RECOVERY_REMEDY);
        assert_eq!(reply, expected);
    }

    #[tokio::test]
    async fn fenced_own_browser_snapshot_origin_change_uses_recovery() {
        assert_remedy_only_changes_while_fenced(|| {
            error_reply(
                BrowserError::PageChangedSinceSnapshot {
                    snapshot_origin: "https://example.com".into(),
                    live_origin: "https://other.example".into(),
                },
                json!({}),
            )
        })
        .await;
    }

    #[tokio::test]
    async fn fenced_own_browser_page_navigation_during_read_uses_recovery() {
        assert_remedy_only_changes_while_fenced(|| {
            error_reply(
                BrowserError::PageNavigatedDuringRead {
                    authorized_origin: "https://example.com".into(),
                    live_origin: "https://other.example".into(),
                },
                json!({}),
            )
        })
        .await;
    }

    #[tokio::test]
    async fn fenced_own_browser_late_authorization_denial_uses_recovery() {
        assert_remedy_only_changes_while_fenced(|| {
            late_event_reply(LateEvent::AuthorizationDenied {
                reason: "no_grant".into(),
            })
        })
        .await;
    }
}
