use super::retained_browser_ops::revoke_rows;
use crate::agent_grants::{
    AgentGrant, AgentGrantStoreError, AgentGrants, BrowserTarget, GrantHolder, GrantSubject,
};
use crate::browser_standing_grants::RevokeTarget;
use serde_json::json;

#[tokio::test]
async fn revokes_preserve_holder_target_and_wire_shape() {
    let store = AgentGrants::in_memory(Some("machine-test".into())).with_test_website_clock();
    let head = GrantHolder::Head {
        agent_id: "head".into(),
    };
    let worker = |scope: &str| GrantHolder::Worker {
        agent_id: "head".into(),
        scope_ref: scope.into(),
    };
    let caller = worker("one");
    for (holder, target) in [
        (head.clone(), BrowserTarget::AgentProfile),
        (caller.clone(), BrowserTarget::AgentProfile),
        (worker("two"), BrowserTarget::AgentProfile),
        (head.clone(), BrowserTarget::UserBrowser),
        (
            GrantHolder::Head {
                agent_id: "other".into(),
            },
            BrowserTarget::AgentProfile,
        ),
    ] {
        // One reading of the clock per row: a worker grant may last at most
        // thirty minutes from its grant time, so reading the clock again for
        // the expiry can cross a millisecond and make the fixture invalid.
        let now = store.now_ms();
        store
            .seed_grant(
                AgentGrant {
                    id: String::new(),
                    holder,
                    subject: GrantSubject::Domain("example.com".into()),
                    browser_target: Some(target),
                    machine_uuid: "machine-test".into(),
                    granted_at_ms: now,
                    expires_at_ms: Some(now + 1_800_000),
                    card_ref: Some("card".into()),
                    max_level: 3,
                    hazards: vec![],
                    team_id: None,
                    designated_requirement: None,
                },
                now,
            )
            .unwrap();
    }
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
