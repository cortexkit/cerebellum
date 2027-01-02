use super::*;
use crate::agent_grants::{AgentGrants, BrowserTarget, GrantHolder, GrantSubject};
use crate::authorization::OBSERVE;

fn store() -> Arc<AgentGrants> {
    Arc::new(AgentGrants::in_memory(Some("test-machine".into())).with_test_website_clock())
}
async fn approve(store: &Arc<AgentGrants>, target: BrowserTarget, subject: GrantSubject) -> String {
    approve_level(store, target, subject, 3).await
}

pub(super) async fn approve_level(
    store: &Arc<AgentGrants>,
    target: BrowserTarget,
    subject: GrantSubject,
    level: u8,
) -> String {
    let holder = GrantHolder::Head {
        agent_id: "test-project".into(),
    };
    crate::isolated_grants_tests::approve_website(store, &holder, target, subject, level, None)
        .await
        .id
}

async fn all_sites_fixture(strict: bool) -> (Fixture, Arc<AgentGrants>) {
    let store = store();
    approve(&store, BrowserTarget::UserBrowser, GrantSubject::AllSites).await;
    let fixture = Fixture::with_agent_grants(None, Some(store.clone()));
    fixture
        .planes
        .user_browser
        .target()
        .require_document_peers_for_test(strict);
    (fixture, store)
}

#[tokio::test]
async fn revision_thirteen_refuses_document_peer_reads() {
    let (fixture, _) = all_sites_fixture(true).await;
    let tab = fixture.claim(1).await;
    {
        let mut state = fixture.state.lock().unwrap();
        state.top_level_only = true;
        state.main_peer = Some("8.8.8.8");
        state.extension_revision = Some(Some(13));
    }

    let (reply, _) = fixture.snapshot(1, &tab, "deny").await;
    assert_eq!(reply["reason"], "extension_outdated", "{reply}");
    assert_eq!(reply["detail"]["extension_revision"], 13, "{reply}");
    assert_eq!(reply["detail"]["required_revision"], 14, "{reply}");
    assert_eq!(reply["input_dispatched"], false, "{reply}");
    assert!(
        reply["remedy"].as_str().unwrap().contains("reload"),
        "{reply}"
    );
    assert_eq!(sent(&fixture, "status").len(), 1);
    assert!(sent(&fixture, "cdp").iter().all(|plan| {
        plan["commands"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|step| step["method"] != "Page.getFrameTree")
    }));
}

#[tokio::test]
async fn strict_all_sites_checks_the_held_documents_connected_address() {
    let (fixture, _) = all_sites_fixture(true).await;
    let tab = fixture.claim(1).await;
    for (peer, public) in [
        (None, false),
        (Some("not-an-address"), false),
        (Some("10.0.0.4"), false),
        (Some("172.16.0.4"), false),
        (Some("192.168.0.4"), false),
        (Some("127.3.2.1"), false),
        (Some("::1"), false),
        (Some("fc12::1"), false),
        (Some("fe80::1"), false),
        (Some("169.254.1.1"), false),
        (Some("8.8.8.8"), true),
        (Some("2606:4700::1111"), true),
    ] {
        {
            let mut state = fixture.state.lock().unwrap();
            state.top_level_only = true;
            state.main_peer = peer;
            state.captures.clear();
        }
        let (reply, cards) = fixture.snapshot(1, &tab, "deny").await;
        assert_eq!(reply["outcome"] == "ok", public, "{peer:?}: {reply}");
        assert!(cards.is_empty(), "{peer:?}: {cards:?}");
        if !public {
            assert!(fixture.state.lock().unwrap().captures.is_empty());
            let remedy = reply["remedy"].as_str().unwrap();
            assert!(remedy.contains("approve the site itself"), "{reply}");
            if peer.is_none() {
                assert!(remedy.contains("reload"), "{reply}");
            }
        }
    }
    fixture.state.lock().unwrap().main_peer = Some("10.0.0.4");
    let (approved, cards) = fixture.call(1, json!({"browser":"user","action":"open_grant","origins":["https://example.com"],"hazards":[],"severity_tier":1}), "allow_30m").await;
    assert_eq!(approved["outcome"], "ok", "{approved}");
    assert_eq!(
        cards.len(),
        1,
        "the existing AllSites row must not satisfy explicit site approval"
    );
    assert_eq!(fixture.snapshot(1, &tab, "deny").await.0["outcome"], "ok");
}

#[tokio::test]
async fn strict_all_sites_omits_nonpublic_frames_and_blacks_them_out() {
    let (fixture, _) = all_sites_fixture(true).await;
    let tab = fixture.claim(1).await;
    fixture.state.lock().unwrap().child_url_override = Some("https://example.org/secret".into());
    for (peer, readable) in [
        (Some("10.0.0.4"), false),
        (None, false),
        (Some("8.8.4.4"), true),
    ] {
        {
            let mut state = fixture.state.lock().unwrap();
            state.main_peer = Some("8.8.8.8");
            state.child_peer = peer;
        }
        let (reply, _) = fixture.snapshot(1, &tab, "deny").await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        assert_eq!(
            reply.to_string().contains("Child message"),
            readable,
            "{reply}"
        );
        if !readable {
            assert_eq!(reply["omitted_frames"], 1, "{reply}");
        }
        let image = all_sites_picture(&fixture, &tab).await;
        assert_eq!(image["outcome"], "ok", "{peer:?}: {image}");
        assert_eq!(frame_privacy::pixel(&image, 10, 10), [255, 0, 0]);
        let embedded = if readable { [255, 0, 0] } else { [0, 0, 0] };
        assert_eq!(frame_privacy::pixel(&image, 40, 35), embedded, "{peer:?}");
    }
    fixture.state.lock().unwrap().child_peer = None;
    for main_peer in [Some("10.0.0.4"), None] {
        fixture.state.lock().unwrap().main_peer = main_peer;
        let image = all_sites_picture(&fixture, &tab).await;
        assert_eq!(image["reason"], "landing_site_not_authorized", "{image}");
        assert!(image.get("image").is_none(), "{main_peer:?}: {image}");
    }
    fixture.state.lock().unwrap().main_peer = Some("8.8.8.8");
    fixture.state.lock().unwrap().incomplete_frame_coverage = true;
    let (image, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"screenshot","tab":tab}),
            "deny",
        )
        .await;
    assert_eq!(image["reason"], "landing_site_not_authorized", "{image}");
    assert!(image.get("image").is_none());
}

async fn all_sites_picture(fixture: &Fixture, tab: &str) -> Value {
    {
        let mut state = fixture.state.lock().unwrap();
        state.screenshot_metrics = Some(image_frames::screenshot_metrics(100, 100));
        state.screenshot_images = [frame_privacy::red_png(100)].into();
    }
    let (image, cards) = fixture
        .call(
            1,
            json!({"browser":"user","action":"screenshot","tab":tab}),
            "deny",
        )
        .await;
    assert!(cards.is_empty(), "{cards:?}");
    image
}

#[tokio::test]
async fn chat_site_in_a_public_frame_can_be_read_but_typing_needs_its_own_grant() {
    const CHAT: &str = "https://web.telegram.org";
    let (fixture, store) = all_sites_fixture(true).await;
    let tab = fixture.claim(1).await;
    {
        let mut state = fixture.state.lock().unwrap();
        state.child_url_override = Some(format!("{CHAT}/"));
        state.main_peer = Some("8.8.8.8");
        state.child_peer = Some("8.8.4.4");
    }
    let (snapshot, cards) = fixture.snapshot(1, &tab, "deny").await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    assert!(cards.is_empty());
    let edit = json!({"browser":"user","action":"type","tab":tab,
        "ref":reference(&snapshot,"Child message"),"text":"hello"});
    let (refused, cards) = fixture.call(1, edit.clone(), "deny").await;
    assert_eq!(refused["reason"], "consent_declined", "{refused}");
    let [card] = cards.as_slice() else {
        panic!("expected one chat site card: {cards:?}")
    };
    assert_eq!(card["target"]["label"], CHAT);
    assert!(fixture.state.lock().unwrap().inputs.is_empty());

    approve(
        &store,
        BrowserTarget::UserBrowser,
        GrantSubject::Origin(CHAT.into()),
    )
    .await;
    let (typed, cards) = fixture.call(1, edit, "deny").await;
    assert_eq!(typed["outcome"], "ok", "{typed}");
    assert!(cards.is_empty());
    assert!(!fixture.state.lock().unwrap().inputs.is_empty());
}

/// The picture is made under the permission for all public sites, which leaves
/// out what the text leaves out, even if the part's own site is approved.
#[tokio::test]
async fn strict_all_sites_blacks_out_an_approved_part_with_an_unknown_address() {
    let (fixture, store) = all_sites_fixture(true).await;
    let site = GrantSubject::Origin("https://example.org".into());
    approve(&store, BrowserTarget::UserBrowser, site).await;
    let tab = fixture.claim(1).await;
    {
        let mut state = fixture.state.lock().unwrap();
        state.child_url_override = Some("https://example.org/secret".into());
        state.main_peer = Some("8.8.8.8");
        state.child_peer = None;
    }
    let image = all_sites_picture(&fixture, &tab).await;
    assert_eq!(image["outcome"], "ok", "{image}");
    assert_eq!(frame_privacy::pixel(&image, 40, 35), [0, 0, 0]);

    // The part moved between the two measurements around the picture.
    fixture.state.lock().unwrap().frame_change = frame_privacy::FrameChange::OwnerMoved;
    let image = all_sites_picture(&fixture, &tab).await;
    assert_eq!(image["outcome"], "ok", "{image}");
    assert_eq!(frame_privacy::pixel(&image, 10, 10), [0, 0, 0]);
    assert_eq!(frame_privacy::pixel(&image, 40, 35), [0, 0, 0]);
}

#[tokio::test]
async fn strict_all_sites_rechecks_the_redirect_and_new_tab_landing_peer() {
    for action in ["navigate", "open_tab"] {
        let (fixture, _) = all_sites_fixture(true).await;
        let tab = fixture.claim(1).await;
        for (peer, allowed) in [
            (Some("127.0.0.1"), false),
            (None, false),
            (Some("8.8.8.8"), true),
        ] {
            {
                let mut state = fixture.state.lock().unwrap();
                state.redirect = Some("https://example.org/landed".into());
                state.main_peer = peer;
            }
            let mut args = json!({"browser":"user","action":action,"url":"https://example.com/go"});
            if action == "navigate" {
                args["tab"] = json!(tab);
                args["intent"] = json!("read");
                args["severity"] = json!({"tier":1,"credential":false,"financial":false});
                args["read_page"] = json!(true);
            }
            let (reply, cards) = fixture.call(1, args, "deny").await;
            assert_eq!(
                reply["outcome"] == "ok",
                allowed,
                "{action}: {peer:?}: {reply}"
            );
            assert!(cards.is_empty(), "{cards:?}");
            if !allowed {
                assert!(reply.get("read_page").is_none(), "{reply}");
                assert!(
                    reply["remedy"]
                        .as_str()
                        .unwrap()
                        .contains("approve the site itself"),
                    "{reply}"
                );
            }
        }
    }
}

#[tokio::test]
async fn all_sites_default_refuses_rebinding_and_loopback_dns_names() {
    let store = store();
    approve(&store, BrowserTarget::UserBrowser, GrantSubject::AllSites).await;
    let fixture = Fixture::with_agent_grants(None, Some(store));
    let tab = fixture.claim(1).await;
    for (url, peer, allowed) in [
        ("http://example.com", "8.8.8.8", true),
        ("http://example.com", "192.168.0.4", false),
        ("http://127.0.0.1.nip.io", "127.0.0.1", false),
    ] {
        assert!(crate::browser_standing_grants::origin_is_public(url));
        {
            let mut state = fixture.state.lock().unwrap();
            state.top_level_only = true;
            let document = state.tabs.get_mut(&tab).unwrap();
            document.url = url.into();
            document.loader += 1;
            state.main_peer = Some(peer);
            state.captures.clear();
        }
        let (reply, cards) = fixture.snapshot(1, &tab, "deny").await;
        assert!(cards.is_empty(), "{url}: {cards:?}");
        if allowed {
            assert_eq!(reply["outcome"], "ok", "{url}: {reply}");
        } else {
            assert_eq!(
                reply["reason"], "landing_site_not_authorized",
                "{url}: {reply}"
            );
            assert!(fixture.state.lock().unwrap().captures.is_empty(), "{url}");
        }
    }
}

#[tokio::test]
async fn thirty_minute_site_answer_stays_exact_while_always_covers_subdomains() {
    for (choice, always) in [("allow_30m", false), ("allow_origin_always", true)] {
        let store = store();
        let fixture = Fixture::with_agent_grants(None, Some(store.clone()));
        let tab = fixture.claim(1).await;
        let (reply, cards) = fixture.snapshot(1, &tab, choice).await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0]["scope"]["origins"], json!(["https://example.com"]));
        let rows = store.live_rows(None, store.now_ms()).unwrap();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(
            row.subject,
            if always {
                GrantSubject::Domain("example.com".into())
            } else {
                GrantSubject::Origin("https://example.com".into())
            }
        );
        assert_eq!(
            row.expires_at_ms,
            (!always).then_some(row.granted_at_ms + 1_800_000)
        );
        for (origin, covered) in [
            ("https://example.com", true),
            ("https://mail.example.com", always),
            ("https://example.com:8443", false),
            ("http://example.com", false),
        ] {
            assert_eq!(
                crate::agent_grants::GrantDemand::Browser {
                    target: BrowserTarget::UserBrowser,
                    origin: origin.into(),
                    severity: Severity::new(OBSERVE, false, false),
                    hazards: Default::default(),
                }
                .covers(row),
                covered,
                "{choice}: {origin}"
            );
        }
    }
}

#[tokio::test]
async fn user_browser_dispatch_uses_only_its_target_and_never_the_profile_row() {
    for target in [BrowserTarget::AgentProfile, BrowserTarget::UserBrowser] {
        let store = store();
        approve(
            &store,
            target,
            GrantSubject::Origin("https://example.com".into()),
        )
        .await;
        let fixture = Fixture::with_agent_grants(None, Some(store));
        let tab = fixture.claim(1).await;
        let (reply, cards) = fixture.call(1, json!({"browser":"user","action":"navigate","tab":tab,"url":"https://example.com/new","intent":"load page","severity":{"tier":3,"credential":false,"financial":false}}), "deny").await;
        if target == BrowserTarget::UserBrowser {
            assert_eq!(reply["outcome"], "ok", "{reply}");
            assert!(cards.is_empty());
        } else {
            assert_ne!(reply["outcome"], "ok", "{reply}");
            assert_eq!(cards.len(), 1);
        }
    }
}

#[tokio::test]
async fn user_browser_retains_the_authorizing_row_and_rechecks_it_before_plan_dispatch() {
    let store = store();
    let selected = approve(
        &store,
        BrowserTarget::UserBrowser,
        GrantSubject::Origin("https://example.com".into()),
    )
    .await;
    approve(&store, BrowserTarget::UserBrowser, GrantSubject::AllSites).await;
    let fixture = Fixture::with_agent_grants(None, Some(store.clone()));
    let facts = fixture.planes.test_routes().get(1, 1).unwrap();
    let cancellation = |request| fixture.planes.test_cancellations().get(request);
    let services = fixture.planes.test_chrome_services(&cancellation);
    let context = PolicyContext::new(
        &services,
        &facts,
        Route {
            channel: 1,
            epoch: 1,
        },
        CancelHandle::pending(),
        fixture.epoch,
        "navigate",
    );
    let severity = Severity::new(3, false, false);
    crate::grant_enforcement::scope(CancelHandle::pending(), async {
        let grant = context
            .authorize("https://example.com", severity, Default::default())
            .await
            .unwrap();
        assert_eq!(grant.authorizing_row_for_test().unwrap().row().id, selected);
        assert!(grant.checked_coverage_for_test(
            "https://example.com",
            severity,
            &Default::default()
        ));
        store.revoke(&selected, store.now_ms()).unwrap();
        assert!(!grant.checked_coverage_for_test(
            "https://example.com",
            severity,
            &Default::default()
        ));
        assert!(
            !context.granted(
                "https://example.com",
                severity,
                &Default::default(),
                Some(&grant)
            ),
            "the all-sites row cannot substitute within a dispatch"
        );
        let result = empty_plan_for_test(
            &fixture.planes.user_browser,
            Route {
                channel: 1,
                epoch: 1,
            },
            "handed",
            fixture.epoch,
            &CancelHandle::pending(),
        )
        .await;
        assert_eq!(result.err().unwrap()["reason"], "grant_revoked");
    })
    .await;
}

#[tokio::test]
async fn deleted_fonso_gives_back_its_tabs_and_another_fonso_keeps_its_own() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let owner = || {
        let target = fixture.planes.user_browser.target();
        let owner = target.state_for_test().claim_owner_for_test(&tab);
        owner
    };
    let first = owner();
    assert!(first.is_some());

    crate::deleted_fonso::remove_for_test(&fixture.planes, "agent-that-is-not-here").await;
    assert_eq!(owner(), first);

    let agent = fixture.planes.test_routes().get(1, 1).unwrap().identity;
    crate::deleted_fonso::remove_for_test(&fixture.planes, &agent.agent_project_id).await;
    assert_eq!(owner(), None);
}
