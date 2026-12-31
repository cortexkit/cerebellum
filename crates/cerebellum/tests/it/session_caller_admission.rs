//! Only the agent's orchestrator may dispatch browser calls for an admitted agent.
//! Naming an agent or conversation in route metadata is not enough authority.
//!
//! These tests seed a site permission for one agent, bind a route from each
//! caller, and send real frames through `handle_frame_for_test`. An unauthorized
//! caller must be refused before it can use that agent's permission.

#![cfg_attr(
    all(windows, not(windows_agent_browser_reviewed)),
    allow(
        dead_code,
        unused_imports,
        reason = "browser test routes need the Windows release key"
    )
)]

use crate::support::HANG_GUARD;
use std::sync::Arc;
use std::time::Duration;

use cerebellum::{BrowserConfig, JournalPersistence, Planes};
use cerebellum_core::health::HealthState;
use serde_json::{json, Value};
use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeStamp};
use subc_protocol::session::{ModuleControlRequest, ModuleControlResponse};
use subc_protocol::{
    BindIdentity, ErrorBody, Flags, Frame, FrameType, Principal, Priority, RouteTarget,
    PROTOCOL_VERSION,
};
use tokio::sync::mpsc;

/// Shared conversation identifier on the test routes; it does not own the grant.
const CONVERSATION: &str = "conversation-with-a-grant";
const GRANTED_ORIGIN: &str = "https://granted.example";
const UNGRANTED_ORIGIN: &str = "http://localhost:8080";
const CHANNEL: u16 = 9;
const EPOCH: u32 = 3;

fn config() -> BrowserConfig {
    BrowserConfig {
        executable_path: None,
        expected_identity: None,
        launch_handshake_deadline_ms: 100,
        termination_grace_period_ms: 100,
        browser_idle_timeout_ms: 30_000,
        browser_exit_observation_deadline_ms: 100,
        navigation_settle_deadline_ms: 100,
    }
}

/// Browser and permission services with a seeded grant for `GRANTED_ORIGIN`
/// belonging to the agent `pj-session-admission`.
async fn planes_with_a_grant() -> Planes {
    let planes = super::support::permissions::planes(
        Arc::new(HealthState::new()),
        Some(config()),
        JournalPersistence::Isolated,
    );
    seed_granted_origin(&planes);
    planes
}

fn seed_granted_origin(planes: &Planes) {
    super::support::permissions::seed(
        planes.management.agent_grants(),
        "pj-session-admission",
        cerebellum::agent_grants::GrantSubject::Origin(GRANTED_ORIGIN.into()),
        3,
        vec![],
        None,
        "session-admission-card",
    );
    assert_eq!(super::support::permissions::count(planes), 1);
}

fn reserved(module_id: &str) -> Option<Principal> {
    Some(Principal::Reserved {
        module_id: module_id.to_string(),
    })
}

fn tool_route() -> RouteTarget {
    RouteTarget::ToolProvider {
        module_id: "cerebellum".to_string(),
    }
}

fn management_route() -> RouteTarget {
    RouteTarget::ManagementSurface {
        module_id: "cerebellum".to_string(),
    }
}

/// Send a real `route.bind` naming [`CONVERSATION`], with fully attested
/// admission facts, so that
/// nothing but the principal stands between the route and the grant. Returns
/// the control reply.
async fn bind(planes: &Planes, principal: Option<Principal>, target: RouteTarget) -> Frame {
    bind_with_scope(planes, principal, target, None).await
}

async fn bind_with_scope(
    planes: &Planes,
    principal: Option<Principal>,
    target: RouteTarget,
    scope: Option<subc_protocol::scope::ScopeStamp>,
) -> Frame {
    bind_with_facts(
        planes,
        CHANNEL,
        principal,
        target,
        scope,
        Some(json!({
            "agentProjectId": "pj-session-admission",
            "sessionKind": "primary",
            "effectiveCapabilityScope": ["*"],
            "browserControlOperations": ["browser.launch", "browser.status", "browser.close", "browser.capture_login"],
        })),
    )
    .await
}

async fn bind_with_facts(
    planes: &Planes,
    channel: u16,
    principal: Option<Principal>,
    target: RouteTarget,
    scope: Option<ScopeStamp>,
    admission_facts: Option<Value>,
) -> Frame {
    let request = ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode: None,
        route_channel: channel,
        epoch: EPOCH,
        target,
        identity: BindIdentity::new("test", CONVERSATION.to_string()),
        principal,
        consumer_capabilities: Some(vec!["elicitation".to_string()]),
        admission_facts,
        scope,
    };
    let frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Passive, false),
        0,
        0,
        77,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    let (tx, mut rx) = mpsc::channel(4);
    cerebellum::handle_frame_for_test(frame, &tx, planes)
        .await
        .expect("the bind is handled");
    rx.recv().await.expect("route.bind receives a reply")
}

async fn bind_acked(planes: &Planes, principal: Option<Principal>, target: RouteTarget) {
    let reply = bind(planes, principal, target).await;
    assert_bind_acked(&reply);
}

fn assert_bind_acked(reply: &Frame) {
    assert_eq!(
        reply.header.ty,
        FrameType::Response,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    let body: ModuleControlResponse = serde_json::from_slice(&reply.body).unwrap();
    assert!(matches!(body, ModuleControlResponse::RouteBindAck {}));
}

fn runner_head_stamp() -> ScopeStamp {
    ScopeStamp::new(
        reserved("prefrontal").unwrap(),
        "stamp-head",
        1,
        ScopeKind::Head,
    )
    .with_owner_authorized(true)
    .with_attributes(
        ScopeAttributes::new()
            .with_agent_id(Some("pj-session-admission".into()))
            .with_delegates(true),
    )
}

async fn runner_bind(planes: &Planes, module: &str, scope: Option<ScopeStamp>) -> Frame {
    bind_with_facts(planes, CHANNEL, reserved(module), tool_route(), scope, None).await
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn runner_scope_tools_bind_serves_catalog_and_browser_status() {
    use cortexkit_role_tool_provider::catalog::CatalogAnswer;

    for module in ["broca", "thalamus-harness"] {
        let planes = planes_with_a_grant().await;
        assert_bind_acked(&runner_bind(&planes, module, Some(runner_head_stamp())).await);
        let frames = frames_for(
            &planes,
            route_request(201, json!({"name":"tool.catalog", "arguments":{}})),
        )
        .await;
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].header.ty, FrameType::Response);
        let catalog: CatalogAnswer = serde_json::from_slice(&frames[0].body).unwrap();
        assert!(catalog.tools.iter().any(|tool| tool.name == "browser_use"));

        let frames = frames_for(
            &planes,
            route_request(
                202,
                json!({"name":"browser_use", "arguments":{"action":"status"}}),
            ),
        )
        .await;
        assert_eq!(frames.len(), 1);
        let body: Value = serde_json::from_slice(&frames[0].body).unwrap();
        assert_eq!(frames[0].header.ty, FrameType::Response, "{module}: {body}");
        assert_eq!(body["outcome"], "no_session", "{module}: {body}");
    }
}

#[tokio::test]
async fn runner_scope_tools_bind_refuses_worker_with_typed_reason() {
    for module in ["broca", "thalamus-harness"] {
        let planes = planes_with_a_grant().await;
        let mut stamp = runner_head_stamp();
        stamp.kind = ScopeKind::Worker;
        stamp.attributes =
            ScopeAttributes::new().with_on_behalf_of_agent(Some("pj-session-admission".into()));
        let reply = runner_bind(&planes, module, Some(stamp)).await;
        assert_eq!(reply.header.ty, FrameType::Error);
        let error: ErrorBody = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(
            error.code, "session_caller_not_admitted",
            "{module}: {error:?}"
        );
        assert!(error.message.contains("worker"), "{module}: {error:?}");
        assert!(planes
            .routes
            .accepted_bind_for_test(CHANNEL, EPOCH)
            .is_none());
    }
}

#[tokio::test]
async fn runner_scope_tools_bind_refuses_nonqualifying_stamps() {
    for module in ["broca", "thalamus-harness"] {
        let planes = planes_with_a_grant().await;
        let head = runner_head_stamp();
        let mut other_owner = head.clone();
        other_owner.owner = reserved("aft").unwrap();
        let mut flow = head.clone();
        flow.attributes.flow_id = Some("flow".into());
        let mut run = head.clone();
        run.attributes.run_id = Some("run".into());
        let mut no_agent = head.clone();
        no_agent.attributes = ScopeAttributes::new();
        for (case, stamp) in [
            ("unscoped", None),
            (
                "unauthorized owner",
                Some(head.clone().with_owner_authorized(false)),
            ),
            ("wrong owner", Some(other_owner)),
            ("flow", Some(flow)),
            ("run", Some(run)),
            ("missing agent", Some(no_agent)),
        ] {
            let reply = runner_bind(&planes, module, stamp).await;
            assert_eq!(reply.header.ty, FrameType::Error, "{module}: {case}");
            let error: ErrorBody = serde_json::from_slice(&reply.body).unwrap();
            assert_eq!(
                error.code, "principal_denied",
                "{module}: {case}: {error:?}"
            );
        }
        assert_bind_acked(&runner_bind(&planes, module, Some(head)).await);
    }
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn runner_call_key_replay_is_limited_to_its_stamped_chat() {
    let planes = planes_with_a_grant().await;
    let head = runner_head_stamp();
    let bind = |channel, stamp| {
        bind_with_facts(
            &planes,
            channel,
            reserved("broca"),
            tool_route(),
            Some(stamp),
            None,
        )
    };
    assert_bind_acked(&bind(CHANNEL, head.clone()).await);
    assert_bind_acked(&bind(CHANNEL + 1, head.clone()).await);
    let mut other_head = head.clone();
    other_head.scope_ref = "other-head".into();
    assert_bind_acked(&bind(CHANNEL + 2, other_head).await);
    let send_tool = |channel, corr, name| {
        frames_for(
            &planes,
            route_request_on(
                channel,
                corr,
                json!({
                    "name":name, "arguments":{"action":"status"}, "call_key":"fixture/one",
                }),
            ),
        )
    };
    let first = send_tool(CHANNEL, 211, "browser_use").await;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].header.ty, FrameType::Response);
    let retry = send_tool(CHANNEL + 1, 212, "browser_use").await;
    assert_eq!(retry.len(), 1);
    assert_eq!(retry[0].body, first[0].body);

    let decode_error = |frames: Vec<Frame>| {
        assert_eq!(frames.len(), 1);
        assert_eq!(
            frames[0].header.ty,
            FrameType::Error,
            "{}",
            String::from_utf8_lossy(&frames[0].body)
        );
        serde_json::from_slice::<ErrorBody>(&frames[0].body).unwrap()
    };
    let assert_unknown = |frames| {
        let error = decode_error(frames);
        assert_eq!(error.code, "unknown_call");
        assert_eq!(
            error.message,
            "no call record with this call_key belongs to this scope"
        );
    };
    assert_unknown(send_tool(CHANNEL + 2, 213, "browser_use").await);
    // A scope mismatch takes precedence over a tool mismatch for runner heads.
    assert_unknown(send_tool(CHANNEL + 2, 214, "browser.status").await);
    assert_eq!(
        decode_error(send_tool(CHANNEL + 1, 215, "browser.status").await).code,
        "call_result_not_retained"
    );
    let mut new_chat = head;
    new_chat.scope_epoch += 1;
    assert_bind_acked(&bind(CHANNEL + 3, new_chat).await);
    let newer = planes
        .routes
        .accepted_bind_for_test(CHANNEL + 3, EPOCH)
        .unwrap();
    assert_eq!(
        newer.identity.conversation_key,
        "prefrontal-head:stamp-head:2"
    );
    assert_unknown(send_tool(CHANNEL + 3, 216, "browser_use").await);
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn runner_scope_and_relay_share_consent_session_and_standing_grants() {
    use cerebellum::agent_grants::AgentGrants;
    use cerebellum::browser_standing_grants::{ManualWallClock, WallClock};
    use cerebellum::cingulate_client::{live_call::SessionKey, ScriptedAnswer};
    use cerebellum_core::clock::MonotonicClock;

    let wall = ManualWallClock::at(1_700_000_000_000);
    let store =
        AgentGrants::in_memory(Some("test-machine".into())).with_clock(Arc::new(wall.clone()));
    let planes = super::support::permissions::planes_with_grants(
        Arc::new(HealthState::new()),
        Some(config()),
        JournalPersistence::Isolated,
        store,
    );
    seed_granted_origin(&planes);
    planes.lease_clock().pause_for_test();
    let service = super::support::computer::cingulate::ScriptedCarrier::default();
    let planes = service.install(planes);
    let stamp = runner_head_stamp();
    assert_bind_acked(
        &bind_with_scope(
            &planes,
            reserved("prefrontal"),
            tool_route(),
            Some(stamp.clone()),
        )
        .await,
    );
    let runner = CHANNEL + 1;
    assert_bind_acked(
        &bind_with_facts(
            &planes,
            runner,
            reserved("thalamus-harness"),
            tool_route(),
            Some(stamp),
            None,
        )
        .await,
    );
    let relay_facts = planes
        .routes
        .accepted_bind_for_test(CHANNEL, EPOCH)
        .unwrap();
    let runner_facts = planes.routes.accepted_bind_for_test(runner, EPOCH).unwrap();
    assert_eq!(relay_facts.identity.conversation_key, CONVERSATION);
    assert_eq!(
        runner_facts.identity.conversation_key,
        "prefrontal-head:stamp-head:1"
    );
    let expected_session = SessionKey {
        owner: serde_json::to_string(&reserved("prefrontal").unwrap()).unwrap(),
        scope_ref: "stamp-head".into(),
        scope_epoch: 1,
    };

    for (index, (raiser, reuser, site)) in [
        (CHANNEL, runner, UNGRANTED_ORIGIN),
        (runner, CHANNEL, "http://localhost:8081"),
    ]
    .into_iter()
    .enumerate()
    {
        let corr = 220 + 2 * index as u64;
        let call = frames_for(&planes, navigate_on(raiser, corr, site));
        tokio::pin!(call);
        let question = tokio::select! {
            frame = service.card(raiser, EPOCH) => frame,
            frames = &mut call => panic!("{site} should ask the person, got {}", String::from_utf8_lossy(&frames[0].body)),
        };
        let request: Value = serde_json::from_slice(&question.body).unwrap();
        let id = request["id"].as_str().unwrap();
        // The script observes the outbound request before the desk files it.
        let card = tokio::time::timeout(HANG_GUARD, async {
            loop {
                if let Some(card) = planes.consent.raised(id) {
                    break card;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the permission question was filed locally");
        assert_eq!(card.session, expected_session);
        assert_eq!(
            card.lifecycle.agent_id.as_deref(),
            Some("pj-session-admission")
        );
        let accepted = planes.lease_clock().suspend_inclusive_now();
        assert!(service.answer_id(
            id,
            ScriptedAnswer::Answered(json!({
                "decision": "allow_origin_always",
                "answered_at_ms": wall.now_ms(),
                "answered_uptime_ms": accepted.as_nanos() / 1_000_000,
            }))
        ));
        let raised = call.await;
        assert_eq!(raised.len(), 1);
        let raised_body: Value = serde_json::from_slice(&raised[0].body).unwrap();
        assert_eq!(raised_body["outcome"], "no_session", "{raised_body}");

        let call = navigate_on(reuser, corr + 1, site);
        let reused = frames_for(&planes, call).await;
        assert_eq!(reused.len(), 1);
        let body: Value = serde_json::from_slice(&reused[0].body).unwrap();
        assert_eq!(body["outcome"], "no_session", "{body}");
        assert_eq!(
            service.questions().len(),
            index + 1,
            "standing grant was reused"
        );
    }
    assert_eq!(super::support::permissions::count(&planes), 3);
}

fn route_request(corr: u64, body: Value) -> Frame {
    route_request_on(CHANNEL, corr, body)
}

fn route_request_on(channel: u16, corr: u64, body: Value) -> Frame {
    Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        channel,
        EPOCH,
        corr,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

fn navigate(corr: u64, origin: &str) -> Frame {
    navigate_on(CHANNEL, corr, origin)
}

fn navigate_on(channel: u16, corr: u64, origin: &str) -> Frame {
    route_request_on(
        channel,
        corr,
        json!({
            "name": "browser.navigate",
            "arguments": {
                "url": format!("{origin}/"),
                "intent": "read the page",
                "wait": "none",
                "severity": {"tier": 3, "credential": false, "financial": false},
            },
        }),
    )
}

/// Send one request on the bound route and collect every frame it produces
/// within a short window. Permission questions must not appear on this writer.
async fn frames_for(planes: &Planes, request: Frame) -> Vec<Frame> {
    let (tx, mut rx) = mpsc::channel(8);
    cerebellum::handle_frame_for_test(request, &tx, planes)
        .await
        .expect("the request is handled");
    let mut frames = vec![tokio::time::timeout(HANG_GUARD, rx.recv())
        .await
        .expect("the request is answered promptly")
        .expect("the writer stays open")];
    // Keep extra frames so tests can reject a request sent back to the caller
    // (including a permission question), or a duplicate reply.
    while let Ok(Some(frame)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
        frames.push(frame);
    }
    frames
}

/// Assert the frames are exactly one refusal naming `label`, with no question
/// put to anyone.
fn assert_refused_as_not_admitted(frames: &[Frame], label: &str) {
    let shapes: Vec<(FrameType, String)> = frames
        .iter()
        .map(|frame| {
            (
                frame.header.ty,
                String::from_utf8_lossy(&frame.body).into_owned(),
            )
        })
        .collect();
    assert_eq!(
        frames.len(),
        1,
        "{label}: exactly one frame, the refusal, and no question: {shapes:?}"
    );
    assert_eq!(frames[0].header.ty, FrameType::Error, "{label}: {shapes:?}");
    let error: ErrorBody = serde_json::from_slice(&frames[0].body).unwrap();
    assert_eq!(
        error.code, "session_caller_not_admitted",
        "{label}: {error:?}"
    );
    let detail = error.detail.expect("the refusal carries its facts");
    assert_eq!(detail["principal"], label, "{label}");
    assert!(
        detail["remedy"]
            .as_str()
            .is_some_and(|remedy| remedy.contains("Prefrontal's forwarding operations")),
        "{label}: the remedy names the caller that is admitted: {detail}"
    );
}

/// First-party principals other than the supervising module.
fn other_first_party_principals() -> Vec<(Option<Principal>, &'static str)> {
    vec![
        (Some(Principal::Direct), "direct"),
        (reserved("aft"), "reserved:aft"),
        (reserved("striatum"), "reserved:striatum"),
    ]
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn prefrontal_dispatches_through_tool_and_management_routes() {
    for (principal, admitted, bind_allowed) in [
        (reserved("prefrontal"), true, true),
        (reserved("prefrontalx"), false, false),
        (Some(Principal::Unverified), false, false),
        (Some(Principal::Direct), false, true),
    ] {
        for (target, request) in [
            (tool_route(), navigate(1, GRANTED_ORIGIN)),
            (
                management_route(),
                route_request(
                    1,
                    json!({"method": "browser.open_grant", "params": {
                        "origins": [UNGRANTED_ORIGIN], "hazards": []
                    }}),
                ),
            ),
        ] {
            let planes = planes_with_a_grant().await;
            let bound = bind(&planes, principal.clone(), target).await;
            assert_eq!(
                bound.header.ty == FrameType::Response,
                bind_allowed,
                "{principal:?}"
            );
            let frames = frames_for(&planes, request).await;
            assert_eq!(frames.len(), 1, "{principal:?}");
            assert_eq!(
                frames[0].header.ty == FrameType::Response,
                admitted,
                "{principal:?}"
            );
            if !admitted {
                let error: ErrorBody = serde_json::from_slice(&frames[0].body).unwrap();
                assert_eq!(
                    error.code,
                    if bind_allowed {
                        "session_caller_not_admitted"
                    } else {
                        "route_not_bound"
                    },
                    "{principal:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn retired_prefrontal_core_cannot_bind() {
    for target in [tool_route(), management_route()] {
        let planes = planes_with_a_grant().await;
        let reply = bind(&planes, reserved("prefrontal-core"), target).await;
        assert_eq!(
            reply.header.ty,
            FrameType::Error,
            "{}",
            String::from_utf8_lossy(&reply.body)
        );
        let error: ErrorBody = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(error.code, "principal_denied");
    }
}

/// The admitted caller reaches its agent's grant: navigating to the
/// granted site passes authorization and stops only because no browser is
/// running, while the ungranted site is put to the person instead.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn the_session_caller_acts_on_its_agents_grant() {
    let service = super::support::computer::cingulate::ScriptedCarrier::default();
    let planes = service.install(planes_with_a_grant().await);
    let bound = bind_with_scope(
        &planes,
        reserved("prefrontal"),
        tool_route(),
        Some(super::support::computer::cingulate::stamp(
            "pj-session-admission",
        )),
    )
    .await;
    assert_eq!(bound.header.ty, FrameType::Response);

    let granted = frames_for(&planes, navigate(1, GRANTED_ORIGIN)).await;
    assert_eq!(granted.len(), 1, "no question for a granted site");
    assert_eq!(granted[0].header.ty, FrameType::Response);
    let body: Value = serde_json::from_slice(&granted[0].body).unwrap();
    assert_eq!(body["outcome"], "no_session", "{body}");

    // Reversible-change severity (tier three) exceeds free public reading and
    // ordinary clicks. Only the seeded row can admit the first request; the
    // ungranted local service must ask.
    assert!(service.questions().is_empty());
    service.queue(cerebellum::cingulate_client::ScriptedAnswer::Answered(
        json!({"decision":"deny"}),
    ));
    let ungranted = frames_for(&planes, navigate(2, UNGRANTED_ORIGIN)).await;
    assert_eq!(ungranted.len(), 1);
    assert_eq!(
        ungranted[0].header.ty,
        FrameType::Response,
        "no reverse request"
    );
    let reply: Value = serde_json::from_slice(&ungranted[0].body).unwrap();
    assert_eq!(reply["detail"]["decision"], "declined");
    assert_eq!(
        service.questions().len(),
        1,
        "an ungranted site is put to the person through Cingulate"
    );
    assert_eq!(
        service.questions()[0]["params"]["scope"]["origins"],
        json!([UNGRANTED_ORIGIN])
    );
    assert_eq!(
        super::support::permissions::count(&planes),
        1,
        "declining grants nothing more"
    );
}

/// Every other first-party caller is refused with the typed code, and its
/// route's conversation's grant is not used: had the grant been read, the
/// navigation would have got as far as the admitted caller's did.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn other_first_party_callers_are_refused_before_their_conversations_grant() {
    for (principal, label) in other_first_party_principals() {
        let planes = planes_with_a_grant().await;
        bind_acked(&planes, principal, tool_route()).await;
        let frames = frames_for(&planes, navigate(1, GRANTED_ORIGIN)).await;
        assert_refused_as_not_admitted(&frames, label);
    }
}

/// A refused caller is refused before anything asks the person: a site its
/// conversation holds no grant for produces the refusal and no question. Had
/// the refusal come after the site grant was looked up, the missing grant
/// would have put a question to the person first.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))] // The Windows launcher is not compiled without a review binding.
async fn a_refused_caller_is_never_asked_about_a_site() {
    for (principal, label) in other_first_party_principals() {
        let planes = planes_with_a_grant().await;
        bind_acked(&planes, principal, tool_route()).await;
        let frames = frames_for(&planes, navigate(1, UNGRANTED_ORIGIN)).await;
        assert_refused_as_not_admitted(&frames, label);
    }
}

/// The management surface refuses the same callers: asking the person for a
/// new site grant is a call in the conversation's name, so it is refused to
/// every caller but the supervising module, without a question being put.
#[tokio::test]
async fn a_refused_caller_cannot_open_a_grant_on_the_management_surface() {
    for (principal, label) in other_first_party_principals() {
        let planes = planes_with_a_grant().await;
        bind_acked(&planes, principal, management_route()).await;
        let frames = frames_for(
            &planes,
            route_request(
                1,
                json!({
                    "method": "browser.open_grant",
                    "params": {"origins": [UNGRANTED_ORIGIN], "hazards": []},
                }),
            ),
        )
        .await;
        assert_refused_as_not_admitted(&frames, label);
    }
}

/// Principals that resemble the admitted one are not it. None of these is
/// first-party either, so each is refused at bind, and the route it named
/// serves nothing afterwards: a later request finds no route, never the grant.
#[tokio::test]
async fn principals_resembling_the_session_caller_are_refused() {
    for module_id in [
        "prefronta",
        "prefrontal-x",
        "Prefrontal",
        "prefrontal ",
        "xprefrontal",
    ] {
        let planes = planes_with_a_grant().await;
        let reply = bind(&planes, reserved(module_id), tool_route()).await;
        assert_eq!(reply.header.ty, FrameType::Error, "{module_id:?}");
        let error: ErrorBody = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(error.code, "principal_denied", "{module_id:?}: {error:?}");

        let frames = frames_for(&planes, navigate(1, GRANTED_ORIGIN)).await;
        assert_eq!(frames.len(), 1, "{module_id:?}");
        let error: ErrorBody = serde_json::from_slice(&frames[0].body).unwrap();
        assert_eq!(error.code, "route_not_bound", "{module_id:?}: {error:?}");
    }
}

/// The operator's own operations (clearing a kept launch record, rebinding the
/// profile root) are served to a `direct` desk route, even though that
/// route names a conversation. That they run outside the conversation is shown
/// in `profile_root_rebind.rs`, where the rebind records which conversation it
/// was made in.
#[tokio::test]
async fn operator_operations_are_served_to_a_direct_route() {
    let planes = planes_with_a_grant().await;
    bind_acked(&planes, Some(Principal::Direct), management_route()).await;

    // Nothing is kept by startup recovery on these planes, so the clear
    // answers that there is nothing to clear rather than being refused.
    let cleared = frames_for(
        &planes,
        route_request(
            3,
            json!({
                "method": "browser.clear_launch_recovery",
                "params": {"agent_project_id": "pj-other"},
            }),
        ),
    )
    .await;
    assert_eq!(cleared.len(), 1);
    assert_eq!(
        cleared[0].header.ty,
        FrameType::Response,
        "{}",
        String::from_utf8_lossy(&cleared[0].body)
    );

    let rebind = frames_for(
        &planes,
        route_request(
            4,
            json!({"method": "browser.rebind_profile_root", "params": {}}),
        ),
    )
    .await;
    assert_eq!(rebind.len(), 1);
    assert_eq!(
        rebind[0].header.ty,
        FrameType::Response,
        "{}",
        String::from_utf8_lossy(&rebind[0].body)
    );
}

/// What a local program without an agent session gets for every management
/// operation, over the real dispatch. Its route names a conversation and an
/// agent that holds a grant, which must not help it. Only two operations are
/// served; each of the others refuses the caller.
///
/// A new operation fails this test until its row is written here. Before
/// writing `SERVED`, decide that any program of the same user may call it.
#[tokio::test]
async fn only_two_management_operations_are_served_outside_a_conversation() {
    const SERVED: &str = "served";
    const SESSION: &str = "session_caller_not_admitted";
    const OPERATOR: &str = "operator_authority_required";
    let decided = std::collections::BTreeMap::from([
        ("browser.rebind_profile_root", SERVED),
        ("browser.clear_launch_recovery", SERVED),
        // It is there for scripts on this computer, but this caller names an
        // agent.
        #[cfg(all(target_os = "macos", permission_notice_reviewed))]
        ("macos.permission_windows", OPERATOR),
        ("computer.open_target", SESSION),
        ("browser.open_grant", SESSION),
        ("browser.import_login", SESSION),
        ("browser.present", SESSION),
        ("browser.resume", SESSION),
        ("browser.capture_login", SESSION),
        ("browser.revoke_access", SESSION),
        ("grants.would_ask", "principal_denied"),
        ("private_content.query", "principal_denied"),
        ("image.resolve", "principal_denied"),
        ("session.turn_ended", "principal_denied"),
        ("fleet.record_deliver", "principal_denied"),
        ("fleet.records_held", "principal_denied"),
        ("fleet.recovery_inventory", "principal_denied"),
        ("fleet.records_caught_up", "principal_denied"),
        ("permissions.list", "permissions_operator_required"),
        ("permissions.revoke", "permissions_operator_required"),
        ("permissions.record", "permissions_operator_required"),
        (
            cortexkit_role_tool_display::DISPLAY_READ,
            cortexkit_role_tool_display::DISPLAY_READ_DENIED,
        ),
        ("ability_access.choices", OPERATOR),
        ("ability_access.grant", OPERATOR),
        ("ability_access.revoke", OPERATOR),
        ("ability_access.get", OPERATOR),
        ("ability_access.list", OPERATOR),
        ("ability_access.guides", OPERATOR),
        ("ability_access.automations", OPERATOR),
        ("browser.detect", OPERATOR),
        ("restore.here", OPERATOR),
        ("permission.status", OPERATOR),
        ("permission.request", OPERATOR),
        #[cfg(mail_source_reviewed)]
        ("mail.source_addresses", "principal_denied"),
        #[cfg(mail_source_reviewed)]
        ("mail.source_state", "principal_denied"),
        #[cfg(mail_source_reviewed)]
        ("mail.source_state_watch", "principal_denied"),
        #[cfg(mail_source_reviewed)]
        ("mail.gap_seen", "principal_denied"),
        #[cfg(mail_source_reviewed)]
        ("mail.next_batch", "principal_denied"),
    ]);

    // The manifest leaves out operations this build can't serve, so take the
    // names from both lists.
    let manifest = cerebellum::manifest::build("cerebellum");
    let mut operations: std::collections::BTreeSet<String> = cerebellum::management::OPERATIONS
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut advertised = 0;
    for role in &manifest.provides {
        if let subc_protocol::manifest::ProviderRole::ManagementSurface {
            operations: declared,
            ..
        } = role
        {
            advertised += declared.len();
            operations.extend(declared.iter().map(|operation| operation.name.clone()));
        }
    }
    assert!(advertised > 0, "the manifest declares a management surface");
    // These are answered, too, but stand in neither list.
    operations
        .extend(["image.resolve", "permission.status", "permission.request"].map(str::to_owned));
    #[cfg(all(target_os = "macos", permission_notice_reviewed))]
    operations.insert("macos.permission_windows".to_owned());

    let planes = planes_with_a_grant().await;
    bind_acked(&planes, Some(Principal::Direct), management_route()).await;
    let mut observed = std::collections::BTreeMap::new();
    for (corr, method) in (1..).zip(&operations) {
        let frames = frames_for(
            &planes,
            route_request(corr, json!({"method": method, "params": {}})),
        )
        .await;
        let [frame] = &frames[..] else {
            panic!("{method}: expected one reply, got {}", frames.len())
        };
        let reply: Value = serde_json::from_slice(&frame.body).unwrap();
        let got = if frame.header.ty == FrameType::Error {
            reply["code"].as_str().unwrap()
        } else if let Some(code) = reply["error"]["code"].as_str() {
            code
        } else if reply["outcome"] == OPERATOR {
            OPERATOR
        } else {
            SERVED
        };
        observed.insert(method.as_str(), got.to_owned());
    }
    let decided: std::collections::BTreeMap<_, _> = decided
        .into_iter()
        .map(|(method, reply)| (method, reply.to_owned()))
        .collect();
    assert_eq!(observed, decided);
    assert_eq!(super::support::permissions::count(&planes), 1);
}

#[tokio::test]
async fn an_unscoped_session_route_cannot_raise_login_cards() {
    let script = cerebellum::cingulate_client::ScriptedCingulate::new();
    let root = std::env::temp_dir().join(format!(
        "unscoped-login-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    for (method, params) in [
        (
            "browser.import_login",
            json!({"origin":"https://example.com"}),
        ),
        (
            "browser.capture_login",
            json!({"credential_domain":"example.com","account":"work","fetch_url":"https://example.com/settings","login_url":"https://example.com/login"}),
        ),
    ] {
        let capture = method == "browser.capture_login";
        let planes = planes_with_a_grant().await.with_cingulate(
            Arc::new(script.clone()),
            Arc::new(cerebellum::cingulate_client::desk::FileRegistryStore::new(
                root.join("registry.json"),
            )),
        );
        bind_acked(
            &planes,
            reserved("prefrontal"),
            if capture {
                tool_route()
            } else {
                management_route()
            },
        )
        .await;
        let body = if capture {
            let mut arguments = params;
            arguments["action"] = json!("capture_login");
            json!({"name":"browser_use", "call_key":"pf:unscoped-capture", "arguments":arguments})
        } else {
            json!({"method":method,"params":params})
        };
        let frames = frames_for(&planes, route_request(80, body)).await;
        assert_eq!(frames.len(), 1, "no reverse question frame");
        let reply: Value = serde_json::from_slice(&frames[0].body).unwrap();
        if cfg!(windows) && (!capture || !cfg!(windows_agent_browser_reviewed)) {
            assert_eq!(frames[0].header.ty, FrameType::Error);
            let expected = match (method, cfg!(windows_agent_browser_reviewed)) {
                ("browser.import_login", true) => "login_import_blocked_by_chrome",
                ("browser.capture_login", false) => "tool_disabled",
                _ => "browser_action_not_supported",
            };
            assert_eq!(reply["code"], expected, "{method}: {reply}");
        } else {
            assert_eq!(frames[0].header.ty, FrameType::Response);
            assert_eq!(reply["outcome"], "consent_unavailable", "{method}: {reply}");
            assert_eq!(reply["detail"]["reason"], "no_agent_session", "{reply}");
            cerebellum::browser::validate_browser_result(method, &reply).unwrap();
        }
    }
    assert_eq!(script.opens(), 0);
    assert!(script.calls().is_empty());
    std::fs::remove_dir_all(root).unwrap();
}
