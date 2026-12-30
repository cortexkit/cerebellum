//! A codemode run acts in the person's Chrome exactly as its head route does:
//! its claims, snapshots, refs and quarantine use the head session's bridge alias,
//! its site cards go to the head's session and are held rather than parked,
//! and withdrawing it cancels its extension work.

use super::*;
use crate::agent_grants::{AgentGrant, AgentGrants, BrowserTarget, GrantHolder, GrantSubject};
use crate::cingulate_client::desk::{ConsentDesk, UserBrowserGrant};
use subc_protocol::call_mode::CallMode;
use subc_protocol::scope::{ParentState, ScopeAttributes, ScopeKind, ScopeParent, ScopeStamp};
use subc_protocol::{Flags, FrameType, Priority};

mod carrier_restart;
mod program_card;
mod rejected_input;
mod replay_release;

/// The run route's channel. The fixture binds its head routes on channels 1
/// and 2, both under the `card-tests` head scope; a run borrows the first.
const RUN: u16 = 9;
const HEAD: Route = Route {
    channel: 1,
    epoch: 1,
};
const ROOT: &str = "https://example.com";
const LEASE: u64 = 1_800_000;

#[tokio::test]
async fn release_tab_shares_the_head_claim_but_refuses_a_foreign_session() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    bind_direct_head_scope(&fixture, 23, "other-head", 1).await;
    let (reply, _) = fixture.call(23, release_tab::args(&tab), "deny").await;
    assert_eq!(reply, refusal("tab_claimed_by_other_route"));
    assert!(fixture
        .state
        .lock()
        .unwrap()
        .commands
        .iter()
        .all(|plan| plan["action"] != "release_tab"));
    let (reply, _) = fixture
        .call(
            1,
            click(&tab, &snapshot, &reference(&snapshot, "Go")),
            "allow_30m",
        )
        .await;
    assert_eq!(reply["outcome"], "ok");
    bind_run(&fixture, false).await;
    let returned = fixture
        .finish(start_run(&fixture, release_tab::args(&tab), None))
        .await;
    assert_eq!(
        *structured(&returned),
        json!({"browser":"user","outcome":"ok","tab":tab,"input_dispatched":false})
    );
    let (next, _) = fixture.call(2, release_tab::args(&tab), "deny").await;
    assert_eq!(next, refusal("tab_not_claimed"));
    assert_eq!(
        fixture
            .state
            .lock()
            .unwrap()
            .commands
            .iter()
            .filter(|plan| plan["action"] == "release_tab")
            .count(),
        1
    );
}

/// A program that shows the person a tab goes on at once. No late answer
/// follows in their Chrome, so a held reply would park the program for good.
#[tokio::test]
async fn a_program_goes_on_after_presenting_a_tab() {
    for held in [true, false] {
        let fixture = Fixture::new();
        let tab = fixture.claim(1).await;
        bind_run(&fixture, held).await;
        for (action, outcome) in [("present", "presented"), ("resume", "resumed")] {
            let args = json!({"browser":"user","action":action,"tab":tab});
            let reply = fixture
                .finish(start_run(&fixture, args, Some(action)))
                .await;
            assert_eq!(reply.get("held"), None, "{reply}");
            assert_eq!(structured(&reply)["outcome"], outcome, "{reply}");
        }
    }
}

#[tokio::test]
async fn program_page_reads_unfold_with_large_default_and_explicit_lower_cap() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    {
        let mut state = fixture.state.lock().unwrap();
        state.top_level_only = true;
        let ids: Vec<_> = (0..800).map(|i| format!("item-{i}")).collect();
        let mut nodes = vec![
            json!({"nodeId":"root","ignored":false,"role":{"value":"RootWebArea"},"name":{"value":"Many items"},"backendDOMNodeId":1,"frameId":"main","childIds":ids}),
        ];
        nodes.extend((0..800).map(|i| json!({"nodeId":format!("item-{i}"),"ignored":false,"role":{"value":"button"},"name":{"value":format!("Item {i} {}", "label ".repeat(20))},"backendDOMNodeId":100+i})));
        state.ax_override = Some(json!({"nodes":nodes}));
    }
    let (direct, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    assert!(
        direct["state_text"].as_str().unwrap().contains("more"),
        "{direct}"
    );
    bind_run(&fixture, false).await;
    for action in ["snapshot", "navigate"] {
        let mut args = snapshot_args(&tab);
        if action == "navigate" {
            args = json!({"browser":"user","action":"navigate","tab":tab,"url":"https://example.com/go","intent":"read page","severity":{"tier":1,"credential":false,"financial":false},"read_page":true});
        }
        for max_bytes in [None, Some(7000)] {
            let mut args = args.clone();
            if let Some(max_bytes) = max_bytes {
                args["max_bytes"] = json!(max_bytes);
            }
            let wire = fixture.finish(start_run(&fixture, args, None)).await;
            let reply = structured(&wire);
            assert_eq!(reply["outcome"], "ok", "{wire}");
            let page = if action == "navigate" {
                &reply["read_page"]
            } else {
                reply
            };
            let text = page["state_text"].as_str().unwrap();
            assert!(!text.contains("more lines"), "{page}");
            if let Some(max_bytes) = max_bytes {
                assert!(text.len() <= max_bytes);
                assert!(text.contains("max_bytes"), "{page}");
            } else {
                assert!(text.len() > 65_536, "only {} bytes", text.len());
                assert!(text.contains("Item 799"));
                assert!(text.len() <= 262_144);
            }
        }
    }
}

fn core() -> subc_protocol::Principal {
    subc_protocol::Principal::Reserved {
        module_id: "prefrontal".into(),
    }
}

/// Bind a Basal codemode run on channel 9 under the fixture's head scope.
/// `held` declares the held-reply reader on the run's bind.
async fn bind_run(fixture: &Fixture, held: bool) {
    bind_run_under(fixture, held, "card-tests", 1).await;
}

/// Bind the run under the head scope `head_ref` at `head_epoch`.
async fn bind_run_under(fixture: &Fixture, held: bool, head_ref: &str, head_epoch: u64) {
    let stamp = ScopeStamp::new(core(), "run", 1, ScopeKind::Ephemeral)
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some("test-project".into()))
                .with_run_id(Some("run-test".into())),
        )
        .with_owner_authorized(true)
        .with_parent(Some(ScopeParent::new(core(), head_ref, head_epoch)))
        .with_parent_state(Some(ParentState::Linked));
    let mut capabilities =
        vec![cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.to_string()];
    if held {
        capabilities.push(cortexkit_role_tool_provider::HELD_REPLY_V1.into());
    }
    let bind = subc_protocol::session::ModuleControlRequest::RouteBind {
        route_channel: RUN,
        epoch: 1,
        principal: Some(subc_protocol::Principal::Reserved {
            module_id: "basal".into(),
        }),
        identity: subc_protocol::BindIdentity::new("run", "misleading-session"),
        admission_facts: None,
        consumer_capabilities: Some(capabilities),
        target: subc_protocol::RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
        scope: Some(stamp),
        role_versions: None,
        call_mode: Some(CallMode::Codemode),
    };
    let frame = Frame::build(
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        0,
        0,
        1,
        serde_json::to_vec(&bind).unwrap(),
    )
    .unwrap();
    let (writer, mut replies) = mpsc::channel(4);
    crate::handle_frame_for_test(frame, &writer, &fixture.planes)
        .await
        .unwrap();
    let ack = tokio::time::timeout(HANG_GUARD, replies.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ack.header.ty,
        FrameType::Response,
        "{}",
        String::from_utf8_lossy(&ack.body)
    );
    assert!(fixture
        .planes
        .routes
        .get(RUN, 1)
        .unwrap()
        .codemode_head
        .is_some());
}

fn run_frame(corr: u64, args: Value, key: Option<&str>) -> Frame {
    let mut body = json!({"name":"browser_use","arguments":args});
    if let Some(key) = key {
        body["call_key"] = json!(key);
    }
    Frame::build(
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        RUN,
        1,
        corr,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

/// [`Fixture::start`] on the run route, with an optional `call_key`.
fn start_run(fixture: &Fixture, args: Value, key: Option<&str>) -> Started {
    start_run_named(fixture, "browser_use", args, key)
}

fn start_run_named(fixture: &Fixture, name: &str, args: Value, key: Option<&str>) -> Started {
    *fixture.site.decision.lock().unwrap() = "allow_30m".into();
    let corr = fixture.corr.fetch_add(1, Ordering::Relaxed);
    let mut frame = run_frame(corr, args, key);
    let mut body: Value = serde_json::from_slice(&frame.body).unwrap();
    body["name"] = json!(name);
    frame.body = serde_json::to_vec(&body).unwrap();
    let registration = fixture.planes.cancellations.register((RUN, 1, corr));
    let (writer, replies) = mpsc::channel(16);
    let planes = fixture.planes.clone();
    let arrival = crate::browser_queue::arrive(&frame, &planes);
    let task = tokio::spawn(crate::computer_grants::tests::with_live(async move {
        let _registration = registration;
        crate::browser_queue::scope(
            arrival,
            crate::handle_route_request(frame, &writer, &planes),
        )
        .await
        .unwrap();
    }));
    Started {
        corr,
        replies,
        task,
    }
}

/// Decode and validate every structured reply this suite records from a
/// tool-result/v1 route before a test inspects its person-browser payload.
fn validate_tool_result(reply: &Value) {
    let typed: cortexkit_role_tool_provider::result::ToolResult =
        serde_json::from_value(reply.clone())
            .unwrap_or_else(|error| panic!("not tool-result/v1: {error}: {reply}"));
    cortexkit_role_tool_provider::result::validate(&typed)
        .unwrap_or_else(|error| panic!("invalid tool-result/v1: {error}: {reply}"));
}

/// The user-browser reply inside the run's tool-result/v1 result.
fn structured(reply: &Value) -> &Value {
    validate_tool_result(reply);
    &reply["structuredContent"]
}

/// Close a route the way the daemon does, with a GOODBYE frame.
async fn goodbye(fixture: &Fixture, channel: u16) {
    let frame = Frame::build(
        FrameType::Goodbye,
        crate::control_flags(),
        channel,
        1,
        0,
        vec![],
    )
    .unwrap();
    let (writer, _replies) = mpsc::channel(4);
    crate::handle_frame_for_test(frame, &writer, &fixture.planes)
        .await
        .unwrap();
    assert!(fixture.planes.routes.get(channel, 1).is_none());
}

async fn bind_direct_head(fixture: &Fixture, channel: u16) {
    bind_direct_head_scope(fixture, channel, "direct-head", 1).await;
}

async fn bind_direct_head_scope(
    fixture: &Fixture,
    channel: u16,
    scope_ref: &str,
    scope_epoch: u64,
) {
    let owner = subc_protocol::Principal::Reserved {
        module_id: "prefrontal".into(),
    };
    let stamp = ScopeStamp::new(owner.clone(), scope_ref, scope_epoch, ScopeKind::Head)
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some("test-project".into()))
                .with_delegates(true),
        )
        .with_owner_authorized(true);
    let bind = subc_protocol::session::ModuleControlRequest::RouteBind {
        route_channel: channel,
        epoch: 1,
        principal: Some(owner),
        identity: subc_protocol::BindIdentity::new("direct", format!("call-{channel}")),
        admission_facts: Some(
            json!({"agentProjectId":"test-project","sessionKind":"primary",
            "effectiveCapabilityScope":["*"],"browserControlOperations":["browser.launch","browser.status","browser.close"]}),
        ),
        consumer_capabilities: None,
        target: subc_protocol::RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
        scope: Some(stamp),
        role_versions: None,
        call_mode: Some(CallMode::Classic),
    };
    let frame = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        0,
        0,
        1,
        serde_json::to_vec(&bind).unwrap(),
    )
    .unwrap();
    let (writer, mut replies) = mpsc::channel(4);
    crate::handle_frame_for_test(frame, &writer, &fixture.planes)
        .await
        .unwrap();
    let reply = replies.recv().await.unwrap();
    assert_eq!(
        reply.header.ty,
        FrameType::Response,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    let facts = fixture.planes.routes.get(channel, 1).unwrap();
    assert!(facts.agent_project_id_attested && facts.session_kind_attested);
}

#[tokio::test]
async fn real_route_bind_direct_head_calls_share_claims_while_the_oldest_route_lives() {
    let fixture = Fixture::new();
    bind_direct_head(&fixture, 20).await;
    let tab = fixture.claim(20).await;
    bind_direct_head(&fixture, 21).await;
    let (snapshot, _) = fixture.snapshot(21, &tab, "allow_30m").await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    assert_eq!(
        fixture
            .planes
            .user_browser
            .target()
            .state()
            .claim_owner(&tab),
        Some(Route {
            channel: 20,
            epoch: 1
        })
    );
    goodbye(&fixture, 21).await;
    let (reply, _) = fixture.snapshot(20, &tab, "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
}

#[tokio::test]
async fn real_route_bind_direct_head_claim_survives_between_per_call_routes() {
    let fixture = Fixture::new();
    bind_direct_head(&fixture, 20).await;
    let tab = fixture.claim(20).await;
    goodbye(&fixture, 20).await;
    assert!(fixture
        .planes
        .user_browser
        .target()
        .state()
        .claims
        .contains_key(&tab));
    bind_direct_head(&fixture, 21).await;
    let (reply, _) = fixture.snapshot(21, &tab, "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert!(fixture.state.lock().unwrap().inputs.is_empty());
    assert_eq!(fixture.claim(21).await, tab);
    let (reply, _) = fixture.snapshot(21, &tab, "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
}

#[tokio::test]
async fn real_route_bind_direct_head_claim_survives_a_move_to_a_new_scope_epoch() {
    let fixture = Fixture::new();
    bind_direct_head_scope(&fixture, 20, "moving-head", 1).await;
    let tab = fixture.claim(20).await;
    bind_direct_head_scope(&fixture, 21, "moving-head", 2).await;
    let (reply, _) = fixture.snapshot(21, &tab, "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    goodbye(&fixture, 20).await;
    let (reply, _) = fixture.snapshot(21, &tab, "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    bind_direct_head_scope(&fixture, 22, "different-head", 2).await;
    let (reply, _) = fixture.snapshot(22, &tab, "allow_30m").await;
    assert_eq!(reply["reason"], "tab_not_claimed_by_route", "{reply}");
}

#[tokio::test]
async fn a_legacy_browser_claim_session_is_reused_by_current_routes() {
    let fixture = Fixture::new();
    bind_direct_head_scope(&fixture, 21, "rename-head", 1).await;
    let mut stored_scope = fixture.planes.routes.get(21, 1).unwrap().scope.unwrap();
    stored_scope.owner = subc_protocol::Principal::Reserved {
        module_id: "prefrontal-core".into(),
    };
    let alias = Route {
        channel: 20,
        epoch: 1,
    };
    fixture
        .planes
        .user_browser
        .target()
        .session_route(&stored_scope, alias);

    let tab = fixture.claim(21).await;
    assert_eq!(
        fixture
            .planes
            .user_browser
            .target()
            .state()
            .claim_owner(&tab),
        Some(alias)
    );
    let (reply, _) = fixture.snapshot(21, &tab, "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    bind_direct_head_scope(&fixture, 22, "rename-head", 2).await;
    let (reply, _) = fixture.snapshot(22, &tab, "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    bind_direct_head_scope(&fixture, 23, "different-head", 2).await;
    let (reply, _) = fixture.snapshot(23, &tab, "allow_30m").await;
    assert_eq!(reply["reason"], "tab_not_claimed_by_route", "{reply}");
}

#[tokio::test]
async fn real_route_bind_another_head_can_claim_only_after_lazy_staleness() {
    let fixture = Fixture::new();
    let start = std::time::Instant::now();
    fixture.planes.user_browser.target().set_claim_clock(start);
    bind_direct_head(&fixture, 20).await;
    let tab = fixture.claim(20).await;
    bind_direct_head_scope(&fixture, 21, "other-head", 1).await;
    let claim = json!({"browser":"user","action":"claim_tab","tab":tab});
    fixture
        .planes
        .user_browser
        .target()
        .set_claim_clock(start + Duration::from_secs(1801));
    let (reply, _) = fixture.call(21, claim.clone(), "allow_30m").await;
    assert_eq!(
        reply["reason"], "tab_already_claimed",
        "live route: {reply}"
    );
    // The last call above belongs to the other head, not the claim owner.
    goodbye(&fixture, 20).await;
    fixture
        .planes
        .user_browser
        .target()
        .set_claim_clock(start + Duration::from_secs(1799));
    let (reply, _) = fixture.call(21, claim.clone(), "allow_30m").await;
    assert_eq!(
        reply["reason"], "tab_already_claimed",
        "not idle long enough: {reply}"
    );
    fixture
        .planes
        .user_browser
        .target()
        .set_claim_clock(start + Duration::from_secs(1800));
    let (reply, _) = fixture.call(21, claim, "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    let (reply, _) = fixture.snapshot(21, &tab, "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
}

async fn answer_last_head_close(fixture: &Fixture, tab: &str, status: &str, scope_epoch: u64) {
    let (writer, mut replies) = mpsc::channel(8);
    let close = Frame::build(FrameType::Goodbye, crate::control_flags(), 20, 1, 0, vec![]).unwrap();
    crate::handle_frame_for_test(close, &writer, &fixture.planes)
        .await
        .unwrap();
    let question = tokio::time::timeout(HANG_GUARD, replies.recv())
        .await
        .unwrap()
        .unwrap();
    let body: Value = serde_json::from_slice(&question.body).unwrap();
    assert_eq!(body["op"], "scope.describe");
    assert_eq!(body["owner"]["module_id"], "prefrontal");
    assert_eq!(body["ref"], "direct-head");
    assert!(fixture
        .planes
        .user_browser
        .target()
        .state()
        .claims
        .contains_key(tab));
    let response = Frame::build(FrameType::Response, crate::control_flags(), 0, 0, question.header.corr,
     serde_json::to_vec(&json!({"op":"scope.describe","status":status,"scope_epoch":scope_epoch,"daemon_incarnation":"test","owner_synced":true,"owner_configured":true})).unwrap()).unwrap();
    crate::handle_frame_for_test(response, &writer, &fixture.planes)
        .await
        .unwrap();
}

#[tokio::test]
async fn real_route_bind_session_end_releases_claims_after_the_last_route_closed() {
    let fixture = Fixture::new();
    bind_direct_head(&fixture, 20).await;
    let tab = fixture.claim(20).await;
    answer_last_head_close(&fixture, &tab, "ended", 1).await;
    until_frozen(|| {
        !fixture
            .planes
            .user_browser
            .target()
            .state()
            .claims
            .contains_key(&tab)
    })
    .await;
    bind_direct_head_scope(&fixture, 21, "other-head", 1).await;
    assert_eq!(fixture.claim(21).await, tab);
}

#[tokio::test]
async fn real_route_bind_newer_live_scope_answer_preserves_claim_before_rebind() {
    let fixture = Fixture::new();
    bind_direct_head(&fixture, 20).await;
    let tab = fixture.claim(20).await;
    let key = crate::scope_watch::ScopeKey::from_stamp(
        fixture
            .planes
            .routes
            .get(20, 1)
            .unwrap()
            .scope
            .as_ref()
            .unwrap(),
    );
    answer_last_head_close(&fixture, &tab, "live", 2).await;
    until_frozen(|| fixture.planes.scopes.conversations(&key).is_empty()).await;
    assert!(fixture
        .planes
        .user_browser
        .target()
        .state()
        .claims
        .contains_key(&tab));
    bind_direct_head_scope(&fixture, 21, "direct-head", 2).await;
    let (reply, _) = fixture.snapshot(21, &tab, "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
}

#[tokio::test]
async fn a_run_acts_on_the_tab_its_head_claimed() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (head_read, cards) = fixture.snapshot(1, &tab, "allow_30m").await;
    assert_eq!(head_read["outcome"], "ok", "{head_read}");
    assert_eq!(cards.len(), 1);
    bind_run(&fixture, false).await;
    let reply = fixture
        .finish(start_run(&fixture, snapshot_args(&tab), None))
        .await;
    assert_eq!(structured(&reply)["outcome"], "ok", "{reply}");
    assert!(structured(&reply)["state_text"]
        .as_str()
        .is_some_and(|text| text.contains("Go")));
    assert_eq!(
        fixture.site.cards.lock().unwrap().len(),
        1,
        "the run reads under the head's site grant"
    );
    let status = fixture
        .finish(start_run(
            &fixture,
            json!({"browser":"user","action":"status"}),
            None,
        ))
        .await;
    assert_eq!(
        structured(&status)["tabs"],
        json!([{"tab":tab,"claim":"claimed_by_this_route"}]),
        "{status}"
    );
}

#[tokio::test]
async fn a_run_acts_on_a_tab_claimed_on_its_heads_newer_tools_route() {
    let fixture = Fixture::new();
    let tab = fixture.claim(2).await;
    let (snapshot, _) = fixture.snapshot(2, &tab, "allow_30m").await;
    bind_run(&fixture, false).await;
    let reply = fixture
        .finish(start_run(
            &fixture,
            click(&tab, &snapshot, &reference(&snapshot, "Go")),
            None,
        ))
        .await;
    assert_eq!(structured(&reply)["outcome"], "ok", "{reply}");
    assert_eq!(
        fixture
            .planes
            .user_browser
            .target()
            .state()
            .claim_owner(&tab),
        Some(HEAD)
    );
    assert!(!fixture.state.lock().unwrap().inputs.is_empty());
}

#[tokio::test]
async fn other_scopes_and_unattested_routes_cannot_borrow_a_heads_tab() {
    for change in [
        "owner",
        "ref",
        "worker",
        "flow",
        "unscoped",
        "unauthorized",
        "unattested",
        "principal",
    ] {
        let fixture = Fixture::new();
        let tab = fixture.claim(1).await;
        let mut facts = fixture.planes.routes.get(2, 1).unwrap();
        let mut scope = facts.scope.clone().unwrap();
        match change {
            "owner" => {
                scope.owner = subc_protocol::Principal::Reserved {
                    module_id: "another-owner".into(),
                }
            }
            "ref" => scope.scope_ref = "other-head".into(),
            "epoch" => scope.scope_epoch += 1,
            "worker" => {
                scope.kind = ScopeKind::Worker;
                scope.parent = Some(ScopeParent::new(core(), "card-tests", 1));
                scope.parent_state = Some(ParentState::Linked);
            }
            "flow" => scope.attributes.flow_id = Some("flow".into()),
            "unauthorized" => scope.owner_authorized = false,
            "unattested" => {}
            "principal" => {
                facts.principal = Some(subc_protocol::Principal::Reserved {
                    module_id: "basal".into(),
                })
            }
            "unscoped" => {}
            _ => unreachable!(),
        }
        facts = facts.with_scope((change != "unscoped").then_some(scope));
        if change == "unattested" {
            facts.agent_project_id_attested = false;
        }
        // An identical conversation label must not bridge distinct authorities.
        facts.identity.conversation_key = fixture
            .planes
            .routes
            .get(1, 1)
            .unwrap()
            .identity
            .conversation_key;
        fixture.planes.routes.insert(2, 1, facts);
        assert_eq!(
            crate::codemode::user_browser_route(&fixture.planes, 2, 1).unwrap(),
            Route {
                channel: 2,
                epoch: 1
            },
            "{change}"
        );
        let (reply, _) = fixture.snapshot(2, &tab, "allow_30m").await;
        // Worker and flow admission can refuse before the tab-ownership check.
        assert_ne!(reply["outcome"], "ok", "{change}: {reply}");
        assert!(fixture.state.lock().unwrap().inputs.is_empty());
    }
}

#[tokio::test]
async fn a_noncanonical_head_route_goodbye_keeps_claims_and_refs_for_the_run() {
    let fixture = Fixture::new();
    let tab = fixture.claim(2).await;
    let (snapshot, _) = fixture.snapshot(2, &tab, "allow_30m").await;
    bind_run(&fixture, false).await;
    goodbye(&fixture, 2).await;
    assert_eq!(
        fixture
            .planes
            .user_browser
            .target()
            .state()
            .claim_owner(&tab),
        Some(HEAD)
    );
    let reply = fixture
        .finish(start_run(
            &fixture,
            click(&tab, &snapshot, &reference(&snapshot, "Go")),
            None,
        ))
        .await;
    assert_eq!(structured(&reply)["outcome"], "ok", "{reply}");
}

#[tokio::test]
async fn closing_the_original_head_route_keeps_the_sessions_claim_and_refs() {
    let fixture = Fixture::new();
    let tab = fixture.claim(2).await;
    let (snapshot, _) = fixture.snapshot(2, &tab, "allow_30m").await;
    bind_run(&fixture, false).await;
    goodbye(&fixture, HEAD.channel).await;
    {
        let state = fixture.planes.user_browser.target().state();
        assert!(state.claims.contains_key(&tab));
        assert!(state
            .snapshots
            .contains_key(snapshot["snapshot_id"].as_str().unwrap()));
    }
    for reply in [
        fixture.snapshot(2, &tab, "allow_30m").await.0,
        structured(
            &fixture
                .finish(start_run(&fixture, snapshot_args(&tab), None))
                .await,
        )
        .clone(),
    ] {
        assert_eq!(reply["outcome"], "ok", "{reply}");
    }
    let reclaimed = fixture.claim(2).await;
    assert_eq!(reclaimed, tab);
    assert_eq!(
        fixture
            .planes
            .user_browser
            .target()
            .state()
            .claim_owner(&tab),
        Some(Route {
            channel: 1,
            epoch: 1
        })
    );
    let reply = fixture
        .finish(start_run(&fixture, snapshot_args(&tab), None))
        .await;
    assert_eq!(structured(&reply)["outcome"], "ok", "{reply}");
}

#[tokio::test]
async fn only_a_definitive_head_scope_end_releases_its_claims_and_refs() {
    for status in ["ended", "unreadable", "uncertain"] {
        let fixture = Fixture::new();
        let tab = fixture.claim(2).await;
        let (snapshot, _) = fixture.snapshot(2, &tab, "allow_30m").await;
        let key = crate::scope_watch::ScopeKey::from_stamp(
            fixture
                .planes
                .routes
                .get(1, 1)
                .unwrap()
                .scope
                .as_ref()
                .unwrap(),
        );
        // A separate head with the same conversation label must retain its tab.
        let mut other = fixture.planes.routes.get(2, 1).unwrap();
        other.scope.as_mut().unwrap().scope_ref = "other-head".into();
        fixture.planes.routes.insert(3, 1, other);
        let mut other_tab = fixture.state.lock().unwrap().tabs[&tab].clone();
        other_tab.owner = None;
        fixture
            .state
            .lock()
            .unwrap()
            .tabs
            .insert("other-tab".into(), other_tab);
        let (claimed, _) = fixture
            .call(
                3,
                json!({"browser":"user","action":"claim_tab","tab":"other-tab"}),
                "allow_30m",
            )
            .await;
        assert_eq!(claimed["outcome"], "ok", "{claimed}");

        let (writer, mut replies) = mpsc::channel(8);
        let close =
            Frame::build(FrameType::Goodbye, crate::control_flags(), 2, 1, 0, vec![]).unwrap();
        crate::handle_frame_for_test(close, &writer, &fixture.planes)
            .await
            .unwrap();
        let question = tokio::time::timeout(HANG_GUARD, replies.recv())
            .await
            .unwrap()
            .unwrap();
        let body: Value = serde_json::from_slice(&question.body).unwrap();
        assert_eq!(body["op"], "scope.describe");
        assert_eq!(body["owner"]["module_id"], "prefrontal");
        assert_eq!(body["ref"], "card-tests");
        let (ty, answer) = match status {
            "unreadable" => (
                FrameType::Error,
                json!({"code":"unavailable","message":"try again"}),
            ),
            "uncertain" => (
                FrameType::Response,
                json!({"op":"scope.describe","status":"not_live","daemon_incarnation":"test","owner_synced":false,"owner_configured":true}),
            ),
            _ => (
                FrameType::Response,
                json!({"op":"scope.describe","status":"ended","scope_epoch":1,"daemon_incarnation":"test","owner_synced":true,"owner_configured":true}),
            ),
        };
        let response = Frame::build(
            ty,
            crate::control_flags(),
            0,
            0,
            question.header.corr,
            serde_json::to_vec(&answer).unwrap(),
        )
        .unwrap();
        crate::handle_frame_for_test(response, &writer, &fixture.planes)
            .await
            .unwrap();
        until_frozen(|| fixture.planes.scopes.conversations(&key).is_empty()).await;
        {
            let state = fixture.planes.user_browser.target().state();
            assert_eq!(
                state.claims.contains_key(&tab),
                status != "ended",
                "{status}"
            );
            assert_eq!(
                state
                    .snapshots
                    .contains_key(snapshot["snapshot_id"].as_str().unwrap()),
                status != "ended",
                "{status}"
            );
            assert_eq!(
                state.claim_owner("other-tab"),
                Some(Route {
                    channel: 3,
                    epoch: 1
                })
            );
        }
        let (read, _) = fixture.snapshot(1, &tab, "allow_30m").await;
        if status == "ended" {
            assert_eq!(read["reason"], "tab_not_claimed_by_route", "{read}");
            // The extension processed the existing Goodbye before this inventory.
            let (inventory, _) = fixture
                .call(3, json!({"browser":"user","action":"status"}), "deny")
                .await;
            assert!(
                inventory["tabs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["tab"] == tab && row["claim"] == "unclaimed_handed"),
                "{inventory}"
            );
            let state = fixture.state.lock().unwrap();
            assert!(state.tabs[&tab].group);
            assert!(state.tabs[&tab].handed);
            assert!(state.tabs[&tab].owner.is_none());
        } else {
            assert_eq!(read["outcome"], "ok", "{status}: {read}");
        }
    }
}

#[tokio::test]
async fn a_tab_the_run_claims_is_still_the_heads_after_the_run_route_goodbye() {
    let fixture = Fixture::new();
    bind_run(&fixture, false).await;
    let claimed = fixture
        .finish(start_run(
            &fixture,
            json!({"browser":"user","action":"claim_tab","tab":"handed"}),
            None,
        ))
        .await;
    assert_eq!(structured(&claimed)["outcome"], "ok", "{claimed}");
    let tab = structured(&claimed)["tab"].as_str().unwrap().to_owned();
    goodbye(&fixture, RUN).await;
    assert_eq!(
        fixture
            .planes
            .user_browser
            .target()
            .state()
            .claim_owner(&tab),
        Some(HEAD)
    );
    // The extension saw the run's GOODBYE before this read, and the read
    // reaches the tab only while the extension still counts it as the head's.
    let (read, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    assert_eq!(read["outcome"], "ok", "{read}");
}

#[tokio::test]
async fn a_run_route_goodbye_leaves_the_heads_claims_and_snapshots_untouched() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let snapshot_id = snapshot["snapshot_id"].as_str().unwrap().to_owned();
    bind_run(&fixture, false).await;
    let status = fixture
        .finish(start_run(
            &fixture,
            json!({"browser":"user","action":"status"}),
            None,
        ))
        .await;
    assert_eq!(structured(&status)["outcome"], "ok", "{status}");
    goodbye(&fixture, RUN).await;
    {
        let state = fixture.planes.user_browser.target().state();
        assert_eq!(state.claim_owner(&tab), Some(HEAD));
        assert!(state.snapshots.contains_key(&snapshot_id));
        assert!(!state.ended_routes.contains(&HEAD));
    }
    // The head still acts on a ref from its earlier read, with no new card.
    let (clicked, cards) = fixture
        .call(
            1,
            click(&tab, &snapshot, &reference(&snapshot, "Go")),
            "allow_30m",
        )
        .await;
    assert_eq!(clicked["outcome"], "ok", "{clicked}");
    assert!(cards.is_empty(), "{cards:?}");
}

#[tokio::test]
async fn held_approval_and_an_ordinary_next_browser_call_do_not_deadlock() {
    let script = ScriptedCingulate::new()
        .accept_execution_reports()
        .advertise_answer_uptime();
    let fixture = Fixture::scripted(&script);
    fixture.planes.approvals.write().unwrap().website_access =
        crate::website_access::WebsiteAccessMode::FullSite;
    bind_run(&fixture, true).await;
    let open = json!({"browser":"user","action":"open_tab","url":"https://example.com/start"});
    script.then(
        wire::CONSENT_REQUEST,
        Reply::Result(json!({"elicitation_id":"el_site_run"})),
    );
    let tabs = fixture.state.lock().unwrap().tabs.len();
    let held = fixture
        .finish(start_run(&fixture, open.clone(), Some("run-open")))
        .await;
    assert_eq!(held["held"]["reason"], "consent", "{held}");
    assert_eq!(held["held"]["detail"]["ask_id"], "el_site_run", "{held}");
    assert_eq!(held["held"]["detail"]["origin"], "https://example.com");
    assert_ne!(held["isError"], true, "{held}");
    // Raised to the head's session and never waited on in place. The program
    // resumes on the answer, so the card isn't detached and says so.
    assert_eq!(script.methods(), [wire::CONSENT_REQUEST]);
    let saved = crate::cingulate_client::desk::RegistryStore::load(&FileRegistryStore::new(
        fixture.registry.join("registry.json"),
    ))
    .unwrap();
    assert!(!saved[0].lifecycle.user_browser_detached);
    assert!(saved[0].lifecycle.program_waits);
    let intent = saved[0].lifecycle.user_browser_grant.as_ref().unwrap();
    assert_eq!(intent.severity, Severity::new(4, true, true));
    assert_eq!(intent.hazards, BTreeSet::from(HazardClass::ALL));
    let card = &script.calls()[0].1;
    assert_eq!(
        card["prompt"],
        "Your Chrome: allow Full site access, including sign-in and payment forms?"
    );
    assert_eq!(
        card["scope"],
        json!({"browser":"user","origins":["https://example.com"],"severity_tier":4,"hazards":HazardClass::ALL})
    );
    for scope in script.scopes() {
        assert_eq!(scope.scope_ref, "card-tests");
    }
    assert!(fixture.planes.calls.has_pending_consents());
    assert_eq!(
        fixture.state.lock().unwrap().tabs.len(),
        tabs,
        "a held card opens no tab"
    );

    // The next browser request already has a queue position when it drains
    // approval. The original held action must not block that request while
    // waiting behind its queue position.
    fixture.planes.approvals.write().unwrap().website_access =
        crate::website_access::WebsiteAccessMode::ByLevel;
    let store = fixture.planes.management.agent_grants();
    let answered_at = store.now_ms();
    assert!(store.live_rows(None, answered_at).unwrap().is_empty());
    let answer = super::website_reader::answer_accepted(
        store,
        "el_site_run",
        "allow_30m",
        Some(answered_at),
    );
    script
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({"records":[answer],"cursor":1})),
        )
        .then(wire::CONSENT_ACK, Reply::Result(json!({"cursor":1})));
    let retry = fixture
        .finish(start_run(&fixture, open, Some("run-open-retry")))
        .await;
    assert!(retry.get("held").is_none(), "{retry}");
    assert_eq!(structured(&retry)["outcome"], "ok", "{retry}");
    let rows = store.live_rows(None, store.now_ms()).unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.max_level, 4);
    assert_eq!(row.hazards, HazardClass::ALL);
    assert_eq!(row.expires_at_ms, Some(answered_at + 1_800_000));
    let opened = structured(&retry)["tab"].as_str().unwrap();
    assert_eq!(
        fixture.state.lock().unwrap().tabs[opened].url,
        "https://example.com/start"
    );
    assert_eq!(
        script
            .methods()
            .iter()
            .filter(|method| *method == wire::CONSENT_REQUEST)
            .count(),
        1,
        "the approved retry raised a second card"
    );
    let original = tokio::time::timeout(HANG_GUARD, async {
        loop {
            let reply = fixture
                .finish(start_run_named(
                    &fixture,
                    "late_results",
                    json!({"since":null}),
                    None,
                ))
                .await;
            if let Some(entry) = reply["entries"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["call_key"] == "run-open")
            {
                return entry.clone();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the original held browser call settles");
    assert_eq!(original["kind"], "result", "{original}");
    assert_eq!(
        structured(&original["result"])["outcome"],
        "ok",
        "{original}"
    );
    assert_eq!(
        fixture.state.lock().unwrap().tabs.len(),
        tabs + 2,
        "both explicit requests open exactly one tab"
    );
    assert!(!fixture.planes.calls.has_pending_consents());
}

#[tokio::test]
async fn user_navigate_terminal_reply_is_tool_result_v1_after_an_origin_refusal() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let navigate = |url: &str| {
        json!({"browser":"user","action":"navigate","tab":tab,
            "url":url,"intent":"read the page",
            "severity":{"tier":1,"credential":false,"financial":false}})
    };
    let mut facts = fixture.planes.routes.get(1, 1).unwrap();
    facts.consumer_capabilities =
        vec![cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.to_string()];
    fixture.planes.routes.insert(1, 1, facts);
    let refused = fixture
        .finish(fixture.start_arbitrated(navigate("about:blank")))
        .await;
    validate_tool_result(&refused);
    assert_eq!(
        structured(&refused)["reason"],
        "ungrantable_origin",
        "{refused}"
    );

    fixture.state.lock().unwrap().hang_method = Some("Page.navigate");
    tokio::time::pause();
    let reply = clocked_reply(
        fixture.start_arbitrated_with_limit(
            navigate("https://github.com/cortexkit"),
            Duration::from_secs(1),
        ),
        8,
    )
    .await;
    validate_tool_result(&reply);
    assert_eq!(
        structured(&reply)["outcome"],
        "dispatch_outcome_unknown",
        "{reply}"
    );
    assert_eq!(
        structured(&reply)["detail"]["reason"],
        "action_deadline_exceeded",
        "{reply}"
    );
}

/// A checked receipt can wait to be applied while its elapsed lease runs down.
struct AcceptedSite<'a> {
    store: &'a AgentGrants,
    desk: ConsentDesk,
    card: RaisedCard,
    record: wire::Record,
    subject: GrantSubject,
}

impl AcceptedSite<'_> {
    fn settle(self, remaining_ms: u64) -> AgentGrant {
        let settlement = self.desk.settlement_lock(&self.card.session);
        let _guard = settlement.try_lock().unwrap();
        assert!(self
            .desk
            .settle_website(&self.card, &self.record, self.store, false)
            .unwrap());
        let row = self
            .store
            .live_rows(None, self.store.now_ms())
            .unwrap()
            .into_iter()
            .find(|row| {
                row.subject == self.subject
                    && row.card_ref.as_deref() == Some(self.card.elicitation_id.as_str())
            })
            .unwrap();
        assert_eq!(row.expires_at_ms, Some(row.granted_at_ms + remaining_ms));
        row
    }
}

/// Issue and read a real site card on a separate desk, so setting up an
/// approval doesn't add calls or card activity to the fixture under test.
async fn accept_site<'a>(store: &'a AgentGrants, origin: &str) -> AcceptedSite<'a> {
    use crate::cingulate_client::{card::GrantCardRequest, subject};
    use crate::permission_cards::website_subject::{encode, WebsiteGrantTerms};
    use crate::website_grants::BrowserGrantChoice::SiteThirtyMinutes;

    let script = ScriptedCingulate::new().advertise_answer_uptime();
    let desk = ConsentDesk::new(Arc::new(script.clone())).with_receipt_clock(store.website_clock());
    let stamp = ScopeStamp::new(core(), "fixture-approval", 1, ScopeKind::Head)
        .with_attributes(ScopeAttributes::new().with_agent_id(Some("test-project".into())))
        .with_owner_authorized(true);
    let (live, _guard) = crate::test_support::live_call::inbound_call(Some(&stamp));
    let intent = UserBrowserGrant {
        holder: GrantHolder::Head {
            agent_id: "test-project".into(),
        },
        origin: origin.into(),
        severity: crate::website_access::WebsiteAccessOffer::Edit.severity(),
        hazards: Default::default(),
        first_insert_choices: Vec::new(),
    };
    let choice = SiteThirtyMinutes.option_id();
    let ids = vec![choice.into()];
    let subject = encode(
        &subject::user_browser_site(origin),
        ids.clone(),
        WebsiteGrantTerms {
            severity: intent.severity,
            hazards: intent.hazards.clone(),
        },
        false,
    )
    .unwrap();
    let body = crate::user_browser::website_offer::requested_site_question(
        origin,
        intent.severity.tier,
        &intent.hazards,
        &[SiteThirtyMinutes],
    );
    let request =
        GrantCardRequest::user_browser_site(&body, Duration::from_secs(60), None, None).unwrap();
    let observed = desk
        .begin_website_raise(live.session(), &subject, &ids, &intent, store)
        .unwrap();
    script.then(
        wire::CONSENT_REQUEST,
        Reply::Result(json!({"elicitation_id":"fixture-card"})),
    );
    let mut session = desk.session(&live).await.unwrap();
    let id = session
        .raise_with_grant_ids(request, &subject, &ids, store)
        .await
        .unwrap();
    let card = observed
        .register(&desk.raised(&id).unwrap(), store)
        .unwrap();
    let answer = super::website_reader::answer_accepted(store, &id, choice, Some(store.now_ms()));
    script.then(wire::CONSENT_GET, Reply::Result(answer));
    let record = session.get(&id).await.unwrap();
    drop(session);
    AcceptedSite {
        store,
        desk,
        card,
        record,
        subject: GrantSubject::Origin(origin.into()),
    }
}

/// A fixture whose head already holds a site grant in the person's Chrome,
/// so a run's reads there need no card.
async fn granted_fixture() -> Fixture {
    let store = Arc::new(
        crate::agent_grants::AgentGrants::in_memory(Some("test-machine".into()))
            .with_test_website_clock(),
    );
    accept_site(&store, ROOT).await.settle(LEASE);
    Fixture::with_agent_grants(None, Some(store))
}

#[tokio::test]
async fn withdrawing_a_run_call_cancels_its_in_flight_extension_plan() {
    // The head's standing site grant lets the run's open_tab reach its
    // first page read without a card.
    let fixture = granted_fixture().await;
    bind_run(&fixture, false).await;
    {
        let mut state = fixture.state.lock().unwrap();
        state.plan_count = 0;
        state.cancels = 0;
        state.hang_action = Some("cdp");
    }
    let started = start_run(
        &fixture,
        json!({"browser":"user","action":"open_tab","url":"https://example.com/start"}),
        Some("run-hang"),
    );
    until(|| fixture.state.lock().unwrap().plan_count == 1).await;
    // The hanging plan would also be cancelled when its action deadline
    // passes. Freeze the clock so only the withdrawal can cancel it here.
    tokio::time::pause();
    let (writer, mut replies) = mpsc::channel(4);
    let withdraw = Frame::build(
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        RUN,
        1,
        900,
        serde_json::to_vec(&json!({"name":"tool.withdraw","arguments":{"call_key":"run-hang"}}))
            .unwrap(),
    )
    .unwrap();
    crate::handle_frame_for_test(withdraw, &writer, &fixture.planes)
        .await
        .unwrap();
    until_frozen(|| fixture.state.lock().unwrap().cancels == 1).await;
    let answer = tokio::time::timeout(HANG_GUARD, replies.recv())
        .await
        .unwrap()
        .unwrap();
    let answer: Value = serde_json::from_slice(&answer.body).unwrap();
    assert_eq!(answer["answer"], "already_started", "{answer}");
    let reply = fixture.finish(started).await;
    assert_eq!(reply["code"], "cancelled", "{reply}");
}

/// Wait for `check` on a paused clock without letting it move: this loop never
/// leaves the runtime idle, so the clock never auto-advances and no timer can
/// fire meanwhile. The real-clock bound is only a hang guard.
async fn until_frozen(mut check: impl FnMut() -> bool) {
    let started = std::time::Instant::now();
    while !check() {
        assert!(
            started.elapsed() < HANG_GUARD,
            "the step was not reached while the clock was frozen"
        );
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn a_run_is_held_back_by_a_quarantine_on_its_heads_tab() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    bind_run(&fixture, false).await;
    // A head click whose mouse input was never confirmed leaves the tab
    // quarantined under the head's route.
    let args = click(&tab, &json!({"snapshot_id":"s1"}), "e1");
    let budget = crate::budgets::user_browser_call("click", &args).unwrap();
    let stuck = fixture
        .planes
        .user_browser
        .target()
        .execution(HEAD, "click", &args, budget);
    stuck.begin(true);
    stuck.finish(true, false);
    // The head's own call on that tab is refused, and the run's call is
    // refused the same way.
    for (channel, corr) in [(HEAD.channel, 901), (RUN, 902), (2, 903)] {
        let frame = Frame::build(
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            channel,
            1,
            corr,
            serde_json::to_vec(&json!({"name":"browser_use","arguments":snapshot_args(&tab)}))
                .unwrap(),
        )
        .unwrap();
        let _registration = fixture.planes.cancellations.register((channel, 1, corr));
        let arrival = crate::browser_queue::arrive(&frame, &fixture.planes);
        let entered = crate::browser_queue::scope(
            arrival,
            crate::browser_queue::enter(&frame, &fixture.planes),
        )
        .await;
        assert!(
            matches!(
                entered,
                Err(crate::browser_queue::QueueRefusal::TargetBusy {
                    reason: Some(crate::browser_session::HELD_INPUT_UNCONFIRMED),
                    ..
                })
            ),
            "channel {channel} was not held back by the head's quarantine"
        );
    }
}

/// Make the fixture's head route on `channel` a management-surface route.
fn set_surface(fixture: &Fixture, channel: u16, surface: crate::RouteSurface) {
    let mut facts = fixture.planes.routes.get(channel, 1).unwrap();
    facts.surface = surface;
    fixture.planes.routes.insert(channel, 1, facts);
}

/// The head's direct calls on `head_channel` claim and read a tab; the run must
/// act on that tab, and a tab the run claims must be the head's on that route.
async fn run_shares_the_heads_route(fixture: &Fixture, head_channel: u16) {
    fixture.state.lock().unwrap().tabs.insert(
        "handed2".into(),
        DoubleTab {
            owner: None,
            handed: true,
            group: true,
            url: "https://example.com/".into(),
            loader: 1,
            interaction: 1,
        },
    );
    let head = Route {
        channel: head_channel,
        epoch: 1,
    };
    let tab = fixture.claim(head_channel).await;
    let (read, cards) = fixture.snapshot(head_channel, &tab, "allow_30m").await;
    assert_eq!(read["outcome"], "ok", "{read}");
    assert_eq!(cards.len(), 1);
    bind_run(fixture, false).await;

    let run_read = fixture
        .finish(start_run(fixture, snapshot_args(&tab), None))
        .await;
    assert_eq!(structured(&run_read)["outcome"], "ok", "{run_read}");
    let claimed = fixture
        .finish(start_run(
            fixture,
            json!({"browser":"user","action":"claim_tab","tab":"handed2"}),
            None,
        ))
        .await;
    assert_eq!(structured(&claimed)["outcome"], "ok", "{claimed}");
    let run_tab = structured(&claimed)["tab"].as_str().unwrap().to_owned();
    assert_eq!(
        fixture
            .planes
            .user_browser
            .target()
            .state()
            .claim_owner(&run_tab),
        Some(head)
    );
    let (head_read, cards) = fixture.snapshot(head_channel, &run_tab, "allow_30m").await;
    assert_eq!(head_read["outcome"], "ok", "{head_read}");
    assert!(cards.is_empty(), "{cards:?}");
}

#[tokio::test]
async fn the_heads_oldest_bound_tools_route_keeps_its_chrome_work_over_a_newer_lower_channel() {
    let fixture = Fixture::new();
    // Rebind channel 1 so it is newer than channel 2 while keeping the lower
    // channel number, as a short-lived tools route opened after the head's
    // long-lived one would be.
    let facts = fixture.planes.routes.remove(1, 1).unwrap();
    fixture.planes.routes.insert(1, 1, facts);
    assert!(fixture.planes.routes.bind_sequence(2, 1) < fixture.planes.routes.bind_sequence(1, 1));
    run_shares_the_heads_route(&fixture, 2).await;
}

#[tokio::test]
async fn a_head_management_route_bound_first_does_not_take_the_runs_chrome_work() {
    let fixture = Fixture::new();
    // Channel 1, the head's oldest route, becomes a management route; its
    // tools route is channel 2.
    set_surface(&fixture, 1, crate::RouteSurface::Management);
    run_shares_the_heads_route(&fixture, 2).await;
}

#[tokio::test]
async fn a_run_whose_head_has_no_tools_route_is_refused_before_the_extension() {
    let fixture = Fixture::new();
    set_surface(&fixture, 1, crate::RouteSurface::Management);
    set_surface(&fixture, 2, crate::RouteSurface::Management);
    bind_run(&fixture, false).await;
    let reply = fixture
        .finish(start_run(
            &fixture,
            json!({"browser":"user","action":"status"}),
            None,
        ))
        .await;
    assert_eq!(reply["code"], "run_parent_unavailable", "{reply}");
    assert!(
        reply["message"]
            .as_str()
            .is_some_and(|message| message.contains("no open tool route")),
        "{reply}"
    );
    let state = fixture.state.lock().unwrap();
    assert!(state.commands.is_empty(), "{:?}", state.commands);
    assert_eq!(state.attaches, 0);
}

#[tokio::test]
async fn a_run_route_goodbye_cancels_its_hanging_plan_and_keeps_the_heads_claims() {
    let fixture = granted_fixture().await;
    let tab = fixture.claim(1).await;
    bind_run(&fixture, false).await;
    {
        let mut state = fixture.state.lock().unwrap();
        state.plan_count = 0;
        state.cancels = 0;
        state.hang_action = Some("cdp");
    }
    let mut started = start_run(&fixture, snapshot_args(&tab), None);
    until(|| fixture.state.lock().unwrap().plan_count == 1).await;
    // As in the withdraw test: with the clock frozen, the plan's action
    // deadline cannot be what cancels it.
    tokio::time::pause();
    goodbye(&fixture, RUN).await;
    until_frozen(|| fixture.state.lock().unwrap().cancels == 1).await;
    assert_eq!(
        fixture
            .planes
            .user_browser
            .target()
            .state()
            .claim_owner(&tab),
        Some(HEAD)
    );
    tokio::time::timeout(HANG_GUARD, &mut started.task)
        .await
        .expect("the run's call ends when its route closes")
        .unwrap();
    assert!(
        started.replies.try_recv().is_err(),
        "a closed route got a reply"
    );
}

#[tokio::test]
async fn a_codemode_site_answer_that_beats_detach_does_not_prove_recovery() {
    let script = ScriptedCingulate::new();
    let fixture = Fixture::scripted(&script);
    // Only a caller that can't suspend still has its card detached at once.
    bind_run(&fixture, false).await;
    let id = "el_site_settled";
    script
        .then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id":id})),
        )
        .then(
            wire::CONSENT_DETACH,
            Reply::Result(json!({"elicitation_id":id,
            "state":"answered","answered_choice_id":"allow_30m"})),
        );
    let open = json!({"browser":"user","action":"open_tab","url":"https://example.com/start"});
    let held = fixture
        .finish(start_run(&fixture, open, Some("settled-card")))
        .await;
    assert_eq!(held["errorCode"], "held_unsupported", "{held}");
    let live = fixture.planes.consent.raised(id).unwrap();
    assert!(
        live.lifecycle.user_browser_grant.is_some(),
        "the live drain can still settle it"
    );
    let saved = crate::cingulate_client::desk::RegistryStore::load(&FileRegistryStore::new(
        fixture.registry.join("registry.json"),
    ))
    .unwrap();
    assert_eq!(saved[0].elicitation_id, id);
    assert!(!saved[0].lifecycle.user_browser_detached);
    assert!(saved[0].lifecycle.user_browser_grant.is_none());
}

#[tokio::test]
async fn a_run_without_the_held_reader_gets_held_unsupported_for_a_site_card() {
    let script = ScriptedCingulate::new();
    let fixture = Fixture::scripted(&script);
    let tab = fixture.claim(1).await;
    bind_run(&fixture, false).await;
    script
        .then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id":"el_site_old"})),
        )
        .then(
            wire::CONSENT_DETACH,
            Reply::Result(
                json!({"elicitation_id":"el_site_old","state":"pending","detached":true}),
            ),
        );
    let reply = fixture
        .finish(start_run(&fixture, snapshot_args(&tab), Some("old-key")))
        .await;
    assert_eq!(reply["errorCode"], "held_unsupported", "{reply}");
    assert_eq!(reply["isError"], true);
    assert!(reply.get("held").is_none(), "{reply}");
    let detail = &structured(&reply)["detail"];
    assert_eq!(detail["step"], "consent", "{reply}");
    assert_eq!(detail["origin"], "https://example.com", "{reply}");
    assert_eq!(detail["ask_id"], "el_site_old", "{reply}");
    assert!(!fixture.planes.calls.has_pending_consents());
    assert_eq!(
        script.methods(),
        [wire::CONSENT_REQUEST, wire::CONSENT_DETACH]
    );
    assert!(fixture.state.lock().unwrap().captures.is_empty());
}

/// What Your Chrome tells the agent while a site card waits for the person.
mod waiting_site_card {
    use super::*;

    /// The next step a waiting website card gives, written out here so the
    /// expected replies do not reuse the code under test.
    const REMEDY: &str =
        "Wait for the person's answer. If the request was stopped, re-read before acting.";

    const SITE: &str = "https://example.com";

    /// Two cards a waiting call can leave open.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Case {
        /// A first read, on a card offering Full site access on the site and
        /// Edit on all public websites.
        Mixed,
        /// A Fonso with read access requests Edit before changing a field.
        /// Its settings offer Full site access for that site.
        Partial,
    }

    /// The fixture for `case` and the request that leaves its card waiting.
    async fn waiting_fixture(script: &Arc<ScriptedCingulate>, case: Case) -> (Fixture, Value) {
        script.report_features(Some(crate::cingulate_client::features::CingulateFeatures {
            option_group: true,
            card_picks: true,
            ..Default::default()
        }));
        let fixture = Fixture::scripted(script);
        *fixture.planes.approvals.write().unwrap() = crate::settings::ApprovalSettings {
            website_access: crate::website_access::WebsiteAccessMode::FullSite,
            user_browser_all_sites: true,
            ..Default::default()
        };
        if case == Case::Mixed {
            // A public site seen through a public address can be offered
            // with the other public sites.
            let mut state = fixture.state.lock().unwrap();
            state.top_level_only = true;
            state.main_peer = Some("8.8.8.8");
        }
        let tab = fixture.claim(1).await;
        if case == Case::Mixed {
            return (fixture, snapshot_args(&tab));
        }
        let store = fixture.planes.management.agent_grants();
        let now = store.now_ms();
        store
            .upsert(
                AgentGrant {
                    id: String::new(),
                    holder: GrantHolder::Head {
                        agent_id: "test-project".into(),
                    },
                    subject: GrantSubject::Origin(SITE.into()),
                    browser_target: Some(BrowserTarget::UserBrowser),
                    machine_uuid: "test-machine".into(),
                    granted_at_ms: now,
                    expires_at_ms: None,
                    card_ref: Some("earlier-answer".into()),
                    max_level: 2,
                    hazards: vec![],
                    team_id: None,
                    designated_requirement: None,
                },
                now,
            )
            .unwrap();
        let edit = json!({"browser":"user","action":"open_grant",
            "origins":[SITE],"severity_tier":3,"hazards":[]});
        (fixture, edit)
    }

    /// Neither the site nor any word of the levels and choices the card
    /// offers appears.
    fn assert_no_offer(said: &str) {
        for word in [
            "example.com",
            "Full",
            "Edit",
            "all public websites",
            "hazard",
            "severity",
            "tier",
            "credential",
            "financial",
        ] {
            assert!(!said.contains(word), "{word} in {said}");
        }
    }

    /// The text and structured result say only that approval is pending,
    /// which request the person was shown and what to do next, with the
    /// browser it is about and that no input was sent. A held reply also
    /// keeps the fields the held call is routed by: the request id, the
    /// kind of card and the site the agent itself named.
    fn assert_waiting(reply: &Value, ask_id: &str, held: bool) {
        let expected = json!({
            "outcome": "consent_pending",
            "ask_id": ask_id,
            "remedy": REMEDY,
            "browser": "user",
            "input_dispatched": false,
        });
        let structured = structured(reply);
        assert_eq!(*structured, expected);
        assert_no_offer(&structured.to_string());
        let [text] = reply["content"].as_array().unwrap().as_slice() else {
            panic!("one text part: {reply}")
        };
        let text = text["text"].as_str().unwrap();
        assert_eq!(
            text,
            format!(
                "Waiting for the person to answer a consent question (ask_id {ask_id}).\n{REMEDY}"
            )
        );
        assert_no_offer(text);
        if held {
            assert_eq!(reply["held"]["reason"], "consent", "{reply}");
            let detail = &reply["held"]["detail"];
            assert_eq!(detail["ask_id"], ask_id, "{reply}");
            assert_eq!(detail["kind"], "user_browser_site", "{reply}");
            assert_eq!(detail["origin"], SITE, "{reply}");
            assert_ne!(reply["isError"], true, "{reply}");
        } else {
            assert!(reply.get("held").is_none(), "{reply}");
            // A route that cannot hold the call reads a waiting card as a
            // result that did not run, as it always has.
            assert_eq!(reply["errorCode"], "consent_pending", "{reply}");
        }
    }

    /// A call that finds the card still waiting reads the answers feed first.
    fn no_answers_yet(script: &Arc<ScriptedCingulate>) {
        script
            .then(
                wire::CONSENT_ANSWERS,
                Reply::Result(json!({"records":[],"cursor":0})),
            )
            .then(wire::CONSENT_ACK, Reply::Result(json!({"cursor":0})));
    }

    /// The one card put to the person keeps the terms the replies leave out,
    /// and nothing new is granted while it waits.
    fn assert_one_card(script: &ScriptedCingulate, fixture: &Fixture, case: Case) {
        let requests: Vec<_> = script
            .calls()
            .into_iter()
            .filter(|(method, _)| method == wire::CONSENT_REQUEST)
            .collect();
        let [(_, card)] = requests.as_slice() else {
            panic!("{case:?}: one card: {requests:?}")
        };
        assert_eq!(
            card["prompt"],
            match case {
                Case::Mixed => "Your Chrome: allow Full site access on the sites named on this card, including sign-in and payment forms, or Edit on all public websites?",
                Case::Partial => "Your Chrome: switch to Full site access, including sign-in and payment forms?",
            },
            "{case:?}"
        );
        assert_eq!(
            card["scope"],
            json!({"browser":"user","origins":[SITE],"severity_tier":4,"hazards":HazardClass::ALL}),
            "{case:?}"
        );
        let options = card["options"].as_array().unwrap();
        let site = options.iter().find(|o| o["id"] == "allow_30m").unwrap();
        assert_eq!(
            site["label"],
            "Allow on example.com for up to 30 minutes, without subdomains"
        );
        assert_eq!(site["detail"], "Full site access: Read, click, fill in forms and make lasting changes. This includes saving, sending, posting and submitting sign-in forms, payment forms and forms the browser can't fully check. Ends early if Browser and Computer Use restarts.");
        assert_eq!(
            options.iter().any(|o| o["id"] == "allow_all_sites_30m"),
            case == Case::Mixed,
            "{case:?}"
        );
        let store = fixture.planes.management.agent_grants();
        let rows = store.live_rows(None, store.now_ms()).unwrap();
        assert_eq!(rows.len(), usize::from(case == Case::Partial), "{case:?}");
        if let [earlier] = rows.as_slice() {
            assert_eq!(earlier.max_level, 2, "{case:?}");
            assert!(earlier.hazards.is_empty(), "{case:?}");
        }
        assert!(
            fixture.state.lock().unwrap().captures.is_empty(),
            "{case:?}"
        );
    }

    fn pending(id: &str) -> Reply {
        Reply::Result(json!({"elicitation_id":id,"state":"pending"}))
    }

    fn detached(id: &str) -> Reply {
        Reply::Result(json!({"elicitation_id":id,"state":"pending","detached":true}))
    }

    /// A direct call whose card is still open when it stops waiting, and the
    /// same call again while the card still waits.
    #[tokio::test]
    async fn a_direct_call_and_its_retry_name_only_the_request_and_the_next_step() {
        for case in [Case::Mixed, Case::Partial] {
            let script = ScriptedCingulate::new();
            let (fixture, request) = waiting_fixture(&script, case).await;
            let mut facts = fixture.planes.routes.get(1, 1).unwrap();
            facts.consumer_capabilities =
                vec![cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.to_string()];
            fixture.planes.routes.insert(1, 1, facts);
            let id = "el_site_waiting";
            for retry in [false, true] {
                if retry {
                    no_answers_yet(&script);
                } else {
                    script.then(
                        wire::CONSENT_REQUEST,
                        Reply::Result(json!({"elicitation_id":id})),
                    );
                }
                script
                    .then(wire::CONSENT_AWAIT, pending(id))
                    .then(wire::CONSENT_DETACH, detached(id));
                let reply = fixture
                    .finish(fixture.start_arbitrated(request.clone()))
                    .await;
                assert_waiting(&reply, id, false);
            }
            assert_one_card(&script, &fixture, case);
        }
    }

    /// A codemode run held on the card, and a second held call while the
    /// card still waits.
    #[tokio::test]
    async fn a_held_call_and_its_retry_name_only_the_request_and_the_next_step() {
        for case in [Case::Mixed, Case::Partial] {
            let script = ScriptedCingulate::new();
            let (fixture, request) = waiting_fixture(&script, case).await;
            bind_run(&fixture, true).await;
            let id = "el_site_held";
            script.then(
                wire::CONSENT_REQUEST,
                Reply::Result(json!({"elicitation_id":id})),
            );
            for key in ["waiting-run", "waiting-run-again"] {
                if key == "waiting-run-again" {
                    no_answers_yet(&script);
                }
                let reply = fixture
                    .finish(start_run(&fixture, request.clone(), Some(key)))
                    .await;
                assert_waiting(&reply, id, true);
            }
            assert_one_card(&script, &fixture, case);
        }
    }
}
