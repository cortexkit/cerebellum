use super::*;
use crate::scope_watch::{ControlAnswer, ScopeKey};

async fn picture(fixture: &Fixture, tab: &str, choice: &str) -> String {
    let (reply, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"screenshot","tab":tab}),
            choice,
        )
        .await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    reply["image_handle"]
        .as_str()
        .expect("screenshot reference")
        .to_owned()
}

// Keep the session live so that only the website permission can stop a fetch.
async fn fetch(
    fixture: &Fixture,
    sent: &mut mpsc::Receiver<Frame>,
    handle: &str,
    during_lookup: impl FnOnce(),
) -> bool {
    let scopes = &fixture.planes.scopes;
    let stamp = crate::computer_grants::tests::stamp("test-project");
    let requested = crate::broker_scopes::Requested {
        scope: ScopeKey::from_stamp(&stamp),
        parent: None,
    };
    let answer = async {
        let frame = sent.recv().await.unwrap();
        let body: Value = serde_json::from_slice(&frame.body).unwrap();
        assert_eq!(body["op"], "scope.describe");
        during_lookup();
        assert!(scopes.control.deliver(
            frame.header.corr,
            ControlAnswer::Response(json!({
                "op":"scope.describe", "status":"live", "scope_epoch":1,
                "daemon_incarnation":"test", "owner_synced":true, "owner_configured":true,
                "scope":stamp,
            }))
        ));
    };
    let resolve = fixture
        .planes
        .image_handles
        .resolve_live(handle, &requested, scopes, None);
    let (result, ()) = tokio::time::timeout(crate::test_support::HANG_GUARD, async {
        tokio::join!(resolve, answer)
    })
    .await
    .expect("the active session was verified");
    result.is_some()
}

#[tokio::test]
async fn a_saved_picture_expires_with_its_site_while_the_handle_is_still_young() {
    let (store, wall, uptime) = elapsed_store();
    let fixture = Fixture::with_agent_grants(None, Some(store.clone()));
    *fixture.site.clock.lock().unwrap() = Some(wall);
    *fixture.site.elapsed.lock().unwrap() = Some(uptime.clone());
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, SITE).await;
    assert_eq!(snapshot["outcome"], "ok");
    uptime.advance_ms(29 * MINUTE);
    let handle = picture(&fixture, &tab, "deny").await;
    let (tx, mut sent) = mpsc::channel(4);
    assert!(fixture.planes.scopes.control.connect(&tx));
    assert!(fetch(&fixture, &mut sent, &handle, || {}).await);
    assert!(!fetch(&fixture, &mut sent, &handle, || uptime.advance_ms(MINUTE)).await);
    assert!(rows(&store).is_empty());
    assert_eq!(fixture.planes.image_handles.held(), 1);
}

#[tokio::test]
async fn ending_only_the_embedded_sites_permission_withholds_the_saved_picture() {
    let fixture = Fixture::new();
    fixture.state.lock().unwrap().child_url_override = Some(frame_privacy::CHILD_URL.into());
    let store = fixture
        .planes
        .management
        .websites
        .unified_agent_grants()
        .unwrap();
    let child = agent_enforcement::seed_level(
        store,
        BrowserTarget::UserBrowser,
        GrantSubject::Origin("https://ungranted.example".into()),
        authorization::OBSERVE,
    );
    let tab = fixture.claim(1).await;
    let handle = picture(&fixture, &tab, SITE).await;
    assert_eq!(rows(store).len(), 2);
    let (tx, mut sent) = mpsc::channel(4);
    assert!(fixture.planes.scopes.control.connect(&tx));
    assert!(fetch(&fixture, &mut sent, &handle, || {}).await);
    assert!(store.revoke(&child, store.now_ms()).unwrap());
    let [remaining] = rows(store).try_into().unwrap();
    assert_ne!(remaining.id, child);
    assert!(!fetch(&fixture, &mut sent, &handle, || {}).await);
}

#[tokio::test]
async fn a_new_site_approval_cannot_revive_a_picture_taken_before_revocation() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let handle = picture(&fixture, &tab, ALWAYS).await;
    let store = fixture
        .planes
        .management
        .websites
        .unified_agent_grants()
        .unwrap();
    let [original] = rows(store).try_into().unwrap();
    assert!(original.expires_at_ms.is_none());
    let (tx, mut sent) = mpsc::channel(4);
    assert!(fixture.planes.scopes.control.connect(&tx));
    assert!(fetch(&fixture, &mut sent, &handle, || {}).await);
    assert!(
        !fetch(&fixture, &mut sent, &handle, || {
            assert!(store.revoke(&original.id, store.now_ms()).unwrap());
        })
        .await
    );
    let fresh = picture(&fixture, &tab, ALWAYS).await;
    assert_ne!(fresh, handle);
    assert!(fetch(&fixture, &mut sent, &fresh, || {}).await);
    assert!(!fetch(&fixture, &mut sent, &handle, || {}).await);
}
