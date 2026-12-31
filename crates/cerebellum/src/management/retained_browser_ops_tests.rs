use cerebellum_permissions::retained_browser_ops::revoke_rows;
use crate::agent_grants::{
    older_domains, AgentGrantStoreError, AgentGrants, BrowserTarget, GrantHolder,
};
use crate::browser_standing_grants::RevokeTarget;
use serde_json::json;

#[tokio::test]
async fn revokes_preserve_holder_target_and_wire_shape() {
    let store = older_domains::Case::RetainedBrowserRevoke.isolated();
    let caller = GrantHolder::Worker {
        agent_id: "head".into(),
        scope_ref: "one".into(),
    };
    let own_browser_rows = |agent: &str| {
        store
            .shown_rows(Some(agent), store.now_ms())
            .unwrap()
            .into_iter()
            .filter(|row| row.browser_target == Some(BrowserTarget::AgentProfile))
            .count()
    };
    assert_eq!(own_browser_rows("head"), 3);
    let own = revoke_rows(
        &store,
        BrowserTarget::AgentProfile,
        &RevokeTarget::Domain("example.com".into()),
        |holder| holder == &caller,
    )
    .await;
    assert_eq!(own, json!({"outcome":"revoked","revoked":1}));
    assert_eq!(own_browser_rows("head"), 2);
    let whole_agent = revoke_rows(
        &store,
        BrowserTarget::AgentProfile,
        &RevokeTarget::Everything,
        |holder| holder.agent_id() == "head",
    )
    .await;
    assert_eq!(whole_agent, json!({"outcome":"revoked","revoked":2}));
    assert_eq!(own_browser_rows("head"), 0);
    let remaining = store.live_rows(None, store.now_ms()).unwrap();
    assert_eq!(remaining.len(), 2);
    assert!(remaining
        .iter()
        .any(|row| row.browser_target == Some(BrowserTarget::UserBrowser)));
    assert_eq!(own_browser_rows("other"), 1);
}

#[tokio::test]
async fn unreadable_agent_store_is_reported_by_a_revoke_and_never_mutated() {
    let store = AgentGrants::unavailable(AgentGrantStoreError::UnknownVersion { found: 99 });
    // The Permissions list reads the same rows: an error, not an empty list.
    assert_eq!(
        store.shown_rows(Some("head"), store.now_ms()),
        Err(AgentGrantStoreError::UnknownVersion { found: 99 })
    );
    let reply = revoke_rows(
        &store,
        BrowserTarget::AgentProfile,
        &RevokeTarget::Everything,
        |_| true,
    )
    .await;
    assert_eq!(reply["outcome"], "store_unavailable");
    assert_eq!(reply["reason"], "standing_grant_store_version_unknown");
    assert_eq!(reply["revoked"], 0);
    assert_eq!(
        store.store_error(),
        Some(AgentGrantStoreError::UnknownVersion { found: 99 })
    );
}
