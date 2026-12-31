//! A worker's site approvals store thirty-minute permissions usable only by that worker.

use super::*;
use crate::agent_grants::{older_domains, GrantHolder};
use crate::permission_scope_dispatch::test_support::{describe, live_head};

fn worker_fixture() -> Fixture {
    let fixture = Fixture::new();
    bind_worker(&fixture, live_head());
    fixture
}

fn bind_worker(fixture: &Fixture, head: Value) {
    describe(&fixture.planes, head);
    let mut facts = fixture.planes.routes.get(1, 1).unwrap();
    let mut stamp = crate::cingulate_client::worker_vectors::worker_stamp();
    stamp.attributes.agent_id = Some("test-project".into());
    facts = facts.with_scope(Some(stamp));
    fixture.planes.routes.insert(1, 1, facts);
}

async fn assert_live_worker(fixture: &Fixture, head: Value, expected: &GrantHolder) {
    let facts = fixture.planes.routes.get(1, 1).unwrap();
    let worker = crate::permission_scope::resolve_worker(&facts, async |_, _| Some(head))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(worker.inspect_binding().1, expected);
}

#[tokio::test]
async fn worker_user_site_card_grants_thirty_minutes_but_never_offers_or_applies_always() {
    for (choice, expected) in [
        ("allow_30m", "ok"),
        ("allow_origin_always", "unrecognized_answer"),
    ] {
        let fixture = worker_fixture();
        let tab = fixture.claim(1).await;
        let (reply, cards) = fixture.snapshot(1, &tab, choice).await;
        assert_eq!(cards.len(), 1);
        assert_eq!(
            cards[0]["options"]
                .as_array()
                .unwrap()
                .iter()
                .map(|option| option["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["allow_30m", "deny"]
        );
        let key = if choice == "allow_30m" {
            "outcome"
        } else {
            "reason"
        };
        assert_eq!(reply[key], expected, "{reply}");
        assert!(fixture
            .planes
            .user_browser
            .target()
            .grants_for_test()
            .live_rows("test-project")
            .is_empty());
        let (reply, cards) = fixture.snapshot(1, &tab, "deny").await;
        if choice == "allow_30m" {
            assert!(
                cards.is_empty(),
                "the worker's temporary row should be reused"
            );
            assert_eq!(reply["outcome"], "ok");
        } else {
            assert_eq!(cards.len(), 1);
            assert_eq!(reply["reason"], "consent_declined");
        }
    }
}

#[tokio::test]
async fn worker_user_site_never_borrows_the_heads_standing_grant() {
    let fixture = worker_fixture();
    let head_tab = fixture.claim(2).await;
    let (reply, _) = fixture.snapshot(2, &head_tab, "allow_origin_always").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(
        fixture
            .planes
            .management
            .agent_grants()
            .live_rows(
                Some("test-project"),
                fixture.planes.management.agent_grants().now_ms()
            )
            .unwrap()
            .len(),
        1
    );
    let (closed, _) = fixture
        .call(2, json!({"browser":"user","action":"close"}), "deny")
        .await;
    assert_eq!(closed["outcome"], "closed");
    // The person hands the released tab back to the Agent group for the worker.
    {
        let mut state = fixture.state.lock().unwrap();
        let tab = state.tabs.get_mut("handed").unwrap();
        tab.group = true;
        tab.handed = true;
    }
    let worker_tab = fixture.claim(1).await;
    let (reply, cards) = fixture.snapshot(1, &worker_tab, "deny").await;
    assert_eq!(cards.len(), 1, "the worker must ask despite the head's row");
    assert_eq!(reply["reason"], "consent_declined", "{reply}");
}

#[tokio::test]
async fn released_parent_only_worker_cannot_repeat_a_granted_chrome_snapshot() {
    use crate::agent_data::tests::released_admission::{
        release_fixture_agent, worker, worker_head,
    };
    use subc_protocol::FrameType;

    let consent = ScriptedCingulate::new();
    let store = older_domains::Case::ReleasedWorkerSnapshot.isolated();
    let fixture = Fixture::with_agent_grants(
        Some(Arc::new(Arc::clone(&consent))),
        Some(Arc::clone(&store)),
    );
    // Populate the claimed-tab state with the fixture's launch-admitted route.
    // The parent-only worker will only ask to read the tab already held there.
    let tab = fixture.claim(1).await;
    let head = worker_head();
    fixture.planes.routes.insert(1, 1, worker());
    let (_, descriptions) = describe(&fixture.planes, head.clone());
    let rows = store.live_rows(None, store.now_ms()).unwrap();
    assert_live_worker(&fixture, head, &rows[0].holder).await;

    let args = json!({"browser":"user", "action":"snapshot", "tab":tab});
    let before = fixture.state.lock().unwrap().commands.len();
    let frame = fixture
        .finish_frame(fixture.start(1, args.clone(), "deny"))
        .await;
    let snapshot: Value = serde_json::from_slice(&frame.body).unwrap();
    assert_eq!(frame.header.ty, FrameType::Response, "{snapshot}");
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    assert_eq!(snapshot["tab"], tab);
    reference(&snapshot, "Go");
    let chrome_traffic = || {
        let state = fixture.state.lock().unwrap();
        (state.attaches, state.commands.len(), state.cancels)
    };
    let traffic = chrome_traffic();
    assert!(
        traffic.1 > before,
        "the granted snapshot never reached Chrome"
    );
    assert_eq!(consent.opens(), 0, "the fixture grant should avoid consent");
    assert_eq!(descriptions.lock().unwrap().len(), 1);

    release_fixture_agent(&fixture.planes).await;

    let frame = fixture.finish_frame(fixture.start(1, args, "deny")).await;
    let refusal: Value = serde_json::from_slice(&frame.body).unwrap();
    assert_eq!(frame.header.ty, FrameType::Error, "{refusal}");
    assert_eq!(refusal["code"], "agent_moved", "{refusal}");
    assert_eq!(chrome_traffic(), traffic, "the moved call reached Chrome");
    assert_eq!(consent.opens(), 0, "the moved call reached Cingulate");
    assert_eq!(descriptions.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn worker_user_revoke_preserves_head_sibling_and_agent_profile_rows() {
    let store = older_domains::Case::WorkerUserRevoke.isolated();
    let fixture = Fixture::with_agent_grants(None, Some(Arc::clone(&store)));
    let head = live_head();
    bind_worker(&fixture, head.clone());
    let now = store.now_ms();
    let rows = store.live_rows(None, now).unwrap();
    let caller = rows
        .iter()
        .find(|row| row.card_ref.as_deref() == Some("user-caller"))
        .unwrap();
    assert_live_worker(&fixture, head, &caller.holder).await;

    let (reply, cards) = fixture
        .call(
            1,
            json!({"browser":"user","action":"revoke_access"}),
            "deny",
        )
        .await;
    assert!(cards.is_empty());
    assert_eq!(
        reply,
        json!({"browser":"user","outcome":"revoked","revoked":1})
    );
    let mut remaining: Vec<_> = store
        .live_rows(None, now)
        .unwrap()
        .into_iter()
        .map(|row| row.card_ref.unwrap())
        .collect();
    remaining.sort();
    assert_eq!(
        remaining,
        [
            "agent-caller",
            "agent-head",
            "agent-sibling",
            "user-head",
            "user-sibling"
        ]
    );
    let (reply, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"revoke_access"}),
            "deny",
        )
        .await;
    assert_eq!(
        reply,
        json!({"browser":"user","outcome":"nothing_to_revoke","revoked":0})
    );
}
