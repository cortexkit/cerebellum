//! A worker's site approvals store thirty-minute permissions usable only by that worker.

use super::*;

fn worker_fixture() -> Fixture {
    let fixture = Fixture::new();
    crate::permission_scope_dispatch::test_support::describe(
        &fixture.planes,
        crate::permission_scope_dispatch::test_support::live_head(),
    );
    let mut facts = fixture.planes.routes.get(1, 1).unwrap();
    let mut stamp = crate::cingulate_client::worker_vectors::worker_stamp();
    stamp.attributes.agent_id = Some("test-project".into());
    facts = facts.with_scope(Some(stamp));
    fixture.planes.routes.insert(1, 1, facts);
    fixture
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
            .grants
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
    use crate::agent_grants::{AgentGrant, BrowserTarget, GrantHolder, GrantSubject};
    use subc_protocol::FrameType;

    let consent = ScriptedCingulate::new();
    let fixture = Fixture::scripted(&consent);
    // Populate the claimed-tab state with the fixture's launch-admitted route.
    // The parent-only worker will only ask to read the tab already held there.
    let tab = fixture.claim(1).await;
    let facts = worker();
    let scope_ref = facts.scope.as_ref().unwrap().scope_ref.clone();
    let head = worker_head();
    let agent_id = head["scope"]["attributes"]["agent_id"]
        .as_str()
        .unwrap()
        .to_owned();
    fixture.planes.routes.insert(1, 1, facts);
    let (_, descriptions) =
        crate::permission_scope_dispatch::test_support::describe(&fixture.planes, head);

    let store = fixture.planes.management.agent_grants();
    let now = store.now_ms();
    store
        .seed_grant(
            AgentGrant {
                id: String::new(),
                holder: GrantHolder::Worker {
                    agent_id,
                    scope_ref,
                },
                subject: GrantSubject::Domain("example.com".into()),
                browser_target: Some(BrowserTarget::UserBrowser),
                machine_uuid: store.machine_uuid().unwrap().into(),
                granted_at_ms: now,
                expires_at_ms: Some(now + 1_800_000),
                card_ref: Some("fixture-worker-grant".into()),
                max_level: 3,
                hazards: vec![],
                team_id: None,
                designated_requirement: None,
            },
            now,
        )
        .unwrap();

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
    use crate::agent_grants::{AgentGrant, BrowserTarget, GrantHolder, GrantSubject};
    let fixture = worker_fixture();
    let store = fixture.planes.management.agent_grants();
    let scope = fixture
        .planes
        .routes
        .get(1, 1)
        .unwrap()
        .scope
        .unwrap()
        .scope_ref;
    let now = store.now_ms();
    for (name, holder) in [
        (
            "head",
            GrantHolder::Head {
                agent_id: "test-project".into(),
            },
        ),
        (
            "caller",
            GrantHolder::Worker {
                agent_id: "test-project".into(),
                scope_ref: scope,
            },
        ),
        (
            "sibling",
            GrantHolder::Worker {
                agent_id: "test-project".into(),
                scope_ref: "another-worker".into(),
            },
        ),
    ] {
        for (prefix, target) in [
            ("agent", BrowserTarget::AgentProfile),
            ("user", BrowserTarget::UserBrowser),
        ] {
            store
                .seed_grant(
                    AgentGrant {
                        id: String::new(),
                        holder: holder.clone(),
                        subject: GrantSubject::Domain("example.com".into()),
                        browser_target: Some(target),
                        machine_uuid: store.machine_uuid().unwrap().into(),
                        granted_at_ms: now,
                        expires_at_ms: Some(now + 1_800_000),
                        card_ref: Some(format!("{prefix}-{name}")),
                        max_level: 3,
                        hazards: vec![],
                        team_id: None,
                        designated_requirement: None,
                    },
                    now,
                )
                .unwrap();
        }
    }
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
