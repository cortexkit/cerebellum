//! A run's route lifetime must not outlive its in-flight browser calls.

use crate::test_support::HANG_GUARD;
use crate::*;

#[path = "classic_stop_tests.rs"]
pub(crate) mod classic_stop;
#[path = "held_reply_tests.rs"]
pub(crate) mod held_reply_tests;
use subc_protocol::call_mode::CallMode;
use subc_protocol::scope::{ParentState, ScopeAttributes, ScopeKind, ScopeParent, ScopeStamp};

fn request(channel: u16, corr: u64, body: Value) -> Frame {
    Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        channel,
        if channel == 0 { 0 } else { 3 },
        corr,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn ending_a_run_cancels_its_queued_call_without_ending_the_head() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    bind_head(&planes).await;
    let bind = run_bind(run_stamp());
    let (tx, mut rx) = mpsc::channel(8);
    handle_frame_for_test(
        request(0, 1, serde_json::to_value(bind).unwrap()),
        &tx,
        &planes,
    )
    .await
    .unwrap();
    assert_eq!(rx.recv().await.unwrap().header.ty, FrameType::Response);
    let facts = planes.routes.get(9, 3).unwrap();
    assert_eq!(facts.identity.conversation_key, "head-conversation");
    assert_eq!(
        facts.identity.session_kind,
        cerebellum_core::identity::SessionKind::Primary
    );
    let (guard, _) = planes
        .browser_queue
        .arrive("head-conversation".into(), None)
        .acquire()
        .await;
    handle_frame_for_test(
        request(
            9,
            2,
            json!({"name":"browser_use", "arguments":{"action":"snapshot"}}),
        ),
        &tx,
        &planes,
    )
    .await
    .unwrap();
    assert!(planes.browser_queue.has_users(2));
    assert!(planes.cancellations.get((9, 3, 2)).is_some());
    tokio::task::yield_now().await;
    let goodbye = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Goodbye,
        control_flags(),
        9,
        3,
        0,
        vec![],
    )
    .unwrap();
    handle_frame_for_test(goodbye, &tx, &planes).await.unwrap();
    drop(tx);
    assert!(
        tokio::time::timeout(HANG_GUARD, rx.recv())
            .await
            .unwrap()
            .is_none(),
        "a closed run route must emit neither a result nor an elicitation frame"
    );
    assert!(planes.cancellations.get((9, 3, 2)).is_none());
    assert!(planes.browser_queue.has_users(1));
    drop(guard);
    assert!(planes.browser_queue.is_empty());
}

fn run_stamp() -> ScopeStamp {
    ScopeStamp::new(
        session_caller_principal_for_test().unwrap(),
        "run",
        1,
        ScopeKind::Ephemeral,
    )
    .with_attributes(
        ScopeAttributes::new()
            .with_agent_id(Some("test-project".into()))
            .with_run_id(Some("run-test".into())),
    )
    .with_owner_authorized(true)
    .with_parent(Some(ScopeParent::new(
        session_caller_principal_for_test().unwrap(),
        "head",
        7,
    )))
    .with_parent_state(Some(ParentState::Linked))
}

fn run_bind(scope: ScopeStamp) -> ModuleControlRequest {
    ModuleControlRequest::RouteBind {
        route_channel: 9,
        epoch: 3,
        principal: Some(subc_protocol::Principal::Reserved {
            module_id: "basal".into(),
        }),
        identity: subc_protocol::BindIdentity::new("run", "misleading-session"),
        admission_facts: None,
        consumer_capabilities: Some(vec![
            cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.into(),
        ]),
        target: subc_protocol::RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
        scope: Some(scope),
        role_versions: None,
        call_mode: Some(CallMode::Codemode),
    }
}

async fn exchange(planes: &Planes, channel: u16, corr: u64, body: Value) -> Frame {
    let (tx, mut rx) = mpsc::channel(16);
    handle_frame_for_test(request(channel, corr, body), &tx, planes)
        .await
        .unwrap();
    tokio::time::timeout(HANG_GUARD, rx.recv())
        .await
        .unwrap()
        .unwrap()
}

fn with_program_detail<F: std::future::Future>(
    planes: &Planes,
    detail: Option<Value>,
    request: F,
) -> impl std::future::Future<Output = F::Output> {
    codemode::CALL_DETAIL.scope(
        std::cell::RefCell::new(detail),
        codemode::with_program_wait(Arc::clone(&planes.calls), request),
    )
}

async fn bind_head(planes: &Planes) {
    let scope = ScopeStamp::new(
        session_caller_principal_for_test().unwrap(),
        "head",
        7,
        ScopeKind::Head,
    )
    .with_attributes(
        ScopeAttributes::new()
            .with_agent_id(Some("test-project".into()))
            .with_delegates(true),
    )
    .with_owner_authorized(true);
    let bind = ModuleControlRequest::RouteBind {
        route_channel: 8,
        epoch: 3,
        principal: session_caller_principal_for_test(),
        identity: subc_protocol::BindIdentity::new("test", "head-conversation"),
        admission_facts: None,
        consumer_capabilities: Some(vec!["elicitation".into()]),
        target: subc_protocol::RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
        scope: Some(scope),
        role_versions: None,
        call_mode: None,
    };
    assert_eq!(
        exchange(planes, 0, 1, serde_json::to_value(bind).unwrap())
            .await
            .header
            .ty,
        FrameType::Response
    );
}

async fn refused_run(planes: &Planes, bind: ModuleControlRequest, code: &str) {
    let reply = exchange(planes, 0, 1, serde_json::to_value(bind).unwrap()).await;
    assert_eq!(reply.header.ty, FrameType::Error);
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body).unwrap()["code"],
        code
    );
    assert!(
        planes.routes.get(9, 3).is_none(),
        "a refused run must resolve no context"
    );
}

#[tokio::test]
async fn run_parent_must_be_linked() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    bind_head(&planes).await;
    for state in [None, Some(ParentState::Pending), Some(ParentState::Ended)] {
        refused_run(
            &planes,
            run_bind(run_stamp().with_parent_state(state)),
            "run_parent_not_linked",
        )
        .await;
    }
}

#[tokio::test]
async fn run_agent_must_match_attested_head() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    bind_head(&planes).await;
    let mut stamp = run_stamp();
    stamp.attributes.agent_id = Some("other-agent".into());
    refused_run(&planes, run_bind(stamp), "run_agent_mismatch").await;
}

#[tokio::test]
async fn run_requires_live_head_at_parent_epoch() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    refused_run(&planes, run_bind(run_stamp()), "run_parent_unavailable").await;
    bind_head(&planes).await;
    let mut stamp = run_stamp();
    stamp.parent.as_mut().unwrap().scope_epoch += 1;
    refused_run(&planes, run_bind(stamp), "run_parent_unavailable").await;
    planes.routes.remove(8, 3);
    refused_run(&planes, run_bind(run_stamp()), "run_parent_unavailable").await;
}

#[tokio::test]
async fn run_head_identity_requires_provider_attestation() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    bind_head(&planes).await;
    let mut head = planes.routes.get(8, 3).unwrap();
    head.agent_project_id_attested = false;
    planes.routes.insert(8, 3, head);
    refused_run(&planes, run_bind(run_stamp()), "run_parent_unavailable").await;
}

#[tokio::test]
async fn basal_requires_run_id_and_codemode() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    bind_head(&planes).await;
    let mut stamp = run_stamp();
    stamp.attributes.run_id = None;
    refused_run(&planes, run_bind(stamp), "principal_denied").await;
    for mode in [None, Some(CallMode::Classic), Some(CallMode::Flow)] {
        let mut bind = run_bind(run_stamp());
        if let ModuleControlRequest::RouteBind { call_mode, .. } = &mut bind {
            *call_mode = mode;
        }
        refused_run(&planes, bind, "principal_denied").await;
    }
}

#[tokio::test]
async fn run_ignores_bind_session_and_borrows_head_authority() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    bind_head(&planes).await;
    let ack = exchange(
        &planes,
        0,
        1,
        serde_json::to_value(run_bind(run_stamp())).unwrap(),
    )
    .await;
    assert_eq!(ack.header.ty, FrameType::Response);
    let run = planes.routes.get(9, 3).unwrap();
    let head = planes.routes.get(8, 3).unwrap();
    assert_eq!(run.identity, head.identity);
    assert!(run.admits_session_calls());
    assert!(run.flow_id.is_none());
    assert_eq!(permission_scope::card_stamp(&run), head.scope.as_ref());
    assert_eq!(
        permission_scope::authorizing_holder(&run),
        permission_scope::authorizing_holder(&head)
    );
    planes.routes.remove(8, 3);
    let reply = exchange(
        &planes,
        9,
        9,
        json!({"name":"browser_use", "arguments":{"action":"status"}}),
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body).unwrap()["code"],
        "run_parent_unavailable"
    );
}

fn attach_consent(mut planes: Planes, consent: &tests::ScriptedConsent) -> Planes {
    planes.management = Arc::new(
        ManagementPlane::new(Arc::new(
            crate::computer_capability::apps::PlatformResolver::new(),
        ))
        .with_agent_grants(Arc::new(
            agent_grants::AgentGrants::in_memory(Some("test-machine".into()))
                .with_lease_clock(planes.lease_clock.clone()),
        )),
    );
    planes.with_synthetic_browser_dispatch().with_cingulate(
        Arc::new(Arc::clone(&consent.script)),
        Arc::new(consent.store()),
    )
}

pub(crate) fn detach(consent: &tests::ScriptedConsent, id: &str) {
    consent.raises(id);
    detached(consent, id);
}

/// Cingulate detaches the open card `id`.
pub(crate) fn detached(consent: &tests::ScriptedConsent, id: &str) {
    consent.script.then(
        cingulate_client::wire::CONSENT_DETACH,
        cingulate_client::Reply::Result(
            json!({"elicitation_id":id,"state":"pending","detached":true}),
        ),
    );
}

#[tokio::test]
async fn codemode_consent_asks_the_head_without_parking() {
    let consent = tests::ScriptedConsent::new();
    detach(&consent, "run-site");
    let planes = attach_consent(
        isolated_test_planes(&Arc::new(HealthState::new())),
        &consent,
    );
    bind_head(&planes).await;
    assert_eq!(
        exchange(
            &planes,
            0,
            2,
            serde_json::to_value(run_bind(run_stamp())).unwrap()
        )
        .await
        .header
        .ty,
        FrameType::Response
    );
    let reply = exchange(
        &planes,
        9,
        3,
        json!({"name":"browser_use","arguments":{
        "action":"open_grant","origins":["https://example.com"],"hazards":[]}}),
    )
    .await;
    assert_eq!(reply.header.ty, FrameType::Response);
    let reply: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply["errorCode"], "held_unsupported", "{reply}");
    assert_eq!(reply["isError"], true);
    assert_eq!(reply["structuredContent"]["detail"]["step"], "consent");
    assert_eq!(
        reply["structuredContent"]["detail"]["origin"],
        "https://example.com"
    );
    assert_eq!(consent.cards().len(), 1);
    assert!(!consent.script.scopes().is_empty());
    for scope in consent.script.scopes() {
        assert_eq!(scope.scope_ref, "head");
        assert_eq!(scope.scope_epoch, Some(7));
        assert_eq!(scope.owner, session_caller_principal_for_test().unwrap());
    }
    assert!(!consent
        .methods()
        .iter()
        .any(|method| method == cingulate_client::wire::CONSENT_AWAIT));
}

#[tokio::test]
async fn a_linked_management_run_detaches_app_consent_without_parking() {
    let consent = tests::ScriptedConsent::new();
    detach(&consent, "run-app");
    let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
    planes.management = Arc::new(ManagementPlane::new(Arc::new(
        crate::computer_grants_wire_tests::Running,
    )));
    let planes = planes.with_cingulate(Arc::new(consent.script.clone()), Arc::new(consent.store()));
    bind_head(&planes).await;
    let mut bind = run_bind(run_stamp());
    let ModuleControlRequest::RouteBind { target, .. } = &mut bind else {
        unreachable!();
    };
    *target = subc_protocol::RouteTarget::ManagementSurface {
        module_id: "cerebellum".into(),
    };
    let bound = exchange(&planes, 0, 2, serde_json::to_value(bind).unwrap()).await;
    assert_eq!(bound.header.ty, FrameType::Response, "{:?}", bound.body);
    let facts = planes.routes.get(9, 3).unwrap();
    assert!(facts.codemode_head.is_some());
    assert!(!cortexkit_role_tool_provider::consumer_reads_held_reply_v1(
        facts.consumer_capabilities()
    ));

    let reply = exchange(
        &planes,
        9,
        3,
        json!({"method":management::OPEN_TARGET,"params":{"bundle_identity":"com.example.Editor"}}),
    )
    .await;
    assert_eq!(reply.header.ty, FrameType::Response);
    let reply: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply["outcome"], "held_unsupported", "{reply}");
    assert_eq!(
        reply["detail"],
        json!({"action":management::OPEN_TARGET,"app":"com.example.Editor","ask_id":"run-app","step":"consent"})
    );
    assert_eq!(
        consent.methods(),
        [
            cingulate_client::wire::CONSENT_REQUEST,
            cingulate_client::wire::CONSENT_DETACH
        ]
    );
    assert!(planes.consent.raised("run-app").is_some());
    assert!(!planes.calls.holds_consent("run-app"));
}

#[tokio::test]
async fn program_wait_reads_live_detail_and_binding_and_restores_nested_scopes() {
    use crate::cingulate_client::desk::program;

    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    bind_head(&planes).await;
    let mut bind = run_bind(run_stamp());
    if let ModuleControlRequest::RouteBind {
        consumer_capabilities,
        ..
    } = &mut bind
    {
        consumer_capabilities
            .as_mut()
            .unwrap()
            .push(cortexkit_role_tool_provider::HELD_REPLY_V1.into());
    }
    let reply = exchange(&planes, 0, 2, serde_json::to_value(bind).unwrap()).await;
    assert_eq!(reply.header.ty, FrameType::Response);
    let facts = planes.routes.get(9, 3).unwrap();
    let origin = "https://example.test";
    let check_origin = || {
        codemode::CALL_DETAIL.with(|detail| {
            assert_eq!(detail.borrow().as_ref().unwrap()["origin"], origin);
        })
    };
    assert!(!program::active());
    with_program_detail(&planes, Some(json!({"action":"navigate"})), async {
        assert!(program::active());
        assert!(!program::accepts_held());
        assert!(program::ends_on_card());
        assert!(program::CALL_RECORDS.try_with(|_| ()).is_err());
        program::PROGRAM_WAIT.with(|adapter| {
            assert!(std::ptr::addr_eq(
                Arc::as_ptr(adapter),
                Arc::as_ptr(&planes.calls)
            ));
        });
        codemode::origin(origin);
        check_origin();
        codemode::with_card_records(Arc::clone(&planes.calls), async {
            cerebellum_core::reply_notes::RESULT_BIND
                .scope(Some(("browser_use".into(), facts)), async {
                    assert!(program::ends_on_card());
                    call_context::CALL_KEY
                        .scope("live-key".into(), async {
                            assert!(program::active());
                            assert!(program::accepts_held());
                            assert!(!program::ends_on_card());
                            let other = isolated_test_planes(&Arc::new(HealthState::new()));
                            with_program_detail(&other, None, async {
                                assert!(!program::active());
                                assert!(!program::accepts_held());
                                assert!(!program::ends_on_card());
                                program::CALL_RECORDS.with(|records| {
                                    assert!(std::ptr::addr_eq(
                                        Arc::as_ptr(records),
                                        Arc::as_ptr(&planes.calls)
                                    ));
                                });
                            })
                            .await;
                            assert!(program::accepts_held());
                            check_origin();
                        })
                        .await;
                    assert!(program::ends_on_card());
                })
                .await;
        })
        .await;
        assert!(program::CALL_RECORDS.try_with(|_| ()).is_err());
    })
    .await;
    assert!(!program::active());
    assert!(!program::ends_on_card());
    assert!(program::PROGRAM_WAIT.try_with(|_| ()).is_err());
    assert!(codemode::CALL_DETAIL.try_with(|_| ()).is_err());
    codemode::CALL_DETAIL
        .scope(std::cell::RefCell::new(Some(json!({}))), async {
            assert!(program::PROGRAM_WAIT.try_with(|_| ()).is_err());
            codemode::origin(origin);
            check_origin();
        })
        .await;
}

#[tokio::test]
async fn legacy_run_without_call_mode_keeps_no_ask_policy() {
    let consent = tests::ScriptedConsent::new();
    let planes = attach_consent(
        isolated_test_planes(&Arc::new(HealthState::new())),
        &consent,
    );
    let mut bind = run_bind(run_stamp());
    if let ModuleControlRequest::RouteBind {
        principal,
        call_mode,
        ..
    } = &mut bind
    {
        *principal = session_caller_principal_for_test();
        *call_mode = None;
    }
    assert_eq!(
        exchange(&planes, 0, 2, serde_json::to_value(bind).unwrap())
            .await
            .header
            .ty,
        FrameType::Response
    );
    let reply = exchange(
        &planes,
        9,
        3,
        json!({"name":"browser_use","arguments":{
        "action":"open_grant","origins":["https://example.com"],"hazards":[]}}),
    )
    .await;
    let reply: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply["errorCode"], "consent_unavailable", "{reply}");
    assert_eq!(reply["structuredContent"]["detail"]["reason"], "agent_run");
    assert!(consent.cards().is_empty());
}

/// A run reaches the user-browser plane (here it finds no extension), while a
/// codemode route with no admitted head still cannot: it has no head to act as.
#[tokio::test]
async fn codemode_run_reaches_the_user_browser_and_coordinate_actions_are_not_refused() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    bind_head(&planes).await;
    exchange(
        &planes,
        0,
        2,
        serde_json::to_value(run_bind(run_stamp())).unwrap(),
    )
    .await;
    let reply = exchange(
        &planes,
        9,
        3,
        json!({"name":"browser_use","arguments":{
        "browser":"user","action":"snapshot","tab":"tab-1"}}),
    )
    .await;
    let reply: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(
        reply["structuredContent"]["reason"], "not_connected",
        "{reply}"
    );
    assert_ne!(reply["code"], "call_mode_unsupported", "{reply}");
    for (tool, action) in [
        ("browser_use", "click_point"),
        ("computer_use", "press_point"),
    ] {
        let reply = exchange(
            &planes,
            9,
            4,
            json!({"name":tool,"arguments":{"action":action}}),
        )
        .await;
        let reply: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_ne!(reply["code"], "call_mode_unsupported", "{reply}");
        assert_ne!(reply["errorCode"], "call_mode_unsupported", "{reply}");
    }
    let mut headless = run_bind(run_stamp());
    if let ModuleControlRequest::RouteBind {
        route_channel,
        principal,
        ..
    } = &mut headless
    {
        *route_channel = 11;
        *principal = session_caller_principal_for_test();
    }
    exchange(&planes, 0, 5, serde_json::to_value(headless).unwrap()).await;
    assert!(planes.routes.get(11, 3).unwrap().codemode_head.is_none());
    let reply = exchange(
        &planes,
        11,
        6,
        json!({"name":"browser_use","arguments":{
        "browser":"user","action":"snapshot","tab":"tab-1"}}),
    )
    .await;
    let reply: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply["code"], "call_mode_unsupported", "{reply}");
}

#[tokio::test]
async fn codemode_app_consent_detaches_and_standing_grants_short_circuit() {
    use computer_grants::{ConsentRefusal, GrantNeed, SignedByFixtureTeam};
    let consent = tests::ScriptedConsent::new();
    detach(&consent, "run-app");
    let planes = attach_consent(
        isolated_test_planes(&Arc::new(HealthState::new())),
        &consent,
    );
    bind_head(&planes).await;
    exchange(
        &planes,
        0,
        2,
        serde_json::to_value(run_bind(run_stamp())).unwrap(),
    )
    .await;
    let facts = planes.routes.get(9, 3).unwrap();
    let (tx, mut rx) = mpsc::channel(2);
    let frame = request(
        9,
        3,
        json!({"name":"computer_use","arguments":{"action":"read_state","target":"com.example.Test"}}),
    );
    let detail = codemode::call_detail(&frame, &facts);
    let guard = Arc::new(planes.health.enter_request());
    call_context::ROUTE_GUARD
        .scope(
            guard,
            with_program_detail(&planes, detail, async {
                let context = consent_context(&planes, &facts, &tx, 9, 3);
                assert!(!context.agent_run);
                let need = GrantNeed::App {
                    bundle_identity: "com.example.Test".into(),
                    display_name: "Test".into(),
                    code: Arc::new(SignedByFixtureTeam),
                };
                let grants = planes.management.apps.computer_grants();
                let refusal = grants
                    .require(&need, &context, &CancelHandle::pending())
                    .await
                    .unwrap_err();
                assert!(matches!(refusal, ConsentRefusal::Pending { .. }));
                cerebellum_core::reply_notes::RESULT_BIND
                    .scope(
                        Some(("computer_use".into(), facts.clone())),
                        send_tool_response(
                            &tx,
                            PROTOCOL_VERSION,
                            9,
                            3,
                            3,
                            refusal.reply(Some("com.example.Test")),
                        ),
                    )
                    .await
                    .unwrap();
                let reply: Value = serde_json::from_slice(&rx.recv().await.unwrap().body).unwrap();
                assert_eq!(reply["errorCode"], "held_unsupported", "{reply}");
                assert_eq!(
                    reply["structuredContent"]["detail"]["app"],
                    "com.example.Test"
                );
                seed_app(&planes, "com.example.Test");
                assert!(grants
                    .require(&need, &context, &CancelHandle::pending())
                    .await
                    .is_ok());
            }),
        )
        .await;
    assert_eq!(consent.cards().len(), 1);
    assert!(!consent
        .methods()
        .iter()
        .any(|method| method == cingulate_client::wire::CONSENT_AWAIT));
}

pub(crate) fn seed_app(planes: &Planes, bundle: &str) {
    use agent_grants::{AgentGrant, GrantHolder, GrantSubject};
    let store = planes.management.agent_grants();
    let now = store.now_ms();
    store
        .upsert(
            AgentGrant {
                id: String::new(),
                holder: GrantHolder::Head {
                    agent_id: "test-project".into(),
                },
                subject: GrantSubject::App(bundle.into()),
                browser_target: None,
                machine_uuid: "test-machine".into(),
                granted_at_ms: now,
                expires_at_ms: None,
                card_ref: None,
                max_level: 4,
                hazards: vec![],
                team_id: Some("TESTTEAM".into()),
                designated_requirement: Some(
                    "certificate leaf[subject.OU] = \"FIXTURE001\"".into(),
                ),
            },
            now,
        )
        .unwrap();
}

pub(crate) async fn bound_run() -> Planes {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    bind_head(&planes).await;
    assert_eq!(
        exchange(
            &planes,
            0,
            2,
            serde_json::to_value(run_bind(run_stamp())).unwrap()
        )
        .await
        .header
        .ty,
        FrameType::Response
    );
    planes
}

async fn keyed_reply_fixture() -> (Planes, Frame) {
    let planes = bound_run().await;
    let first = keyed_reply(&planes, 8, 1, flat_tools::BROWSER_USE, "first caller").await;
    assert_eq!(first.header.ty, FrameType::Response);
    assert_eq!(
        serde_json::from_slice::<Value>(&first.body).unwrap()["detail"]["value"],
        "first caller"
    );
    (planes, first)
}

async fn keyed_reply(planes: &Planes, channel: u16, corr: u64, tool: &str, marker: &str) -> Frame {
    exchange(
        planes,
        channel,
        corr,
        json!({"name":tool, "call_key":"replay-key", "preset":marker, "arguments":{"action":"status"}}),
    )
    .await
}

fn assert_replay_refused(reply: Frame, code: &str) {
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply.header.ty, FrameType::Error, "{body}");
    assert_eq!(body["code"], code, "{body}");
    assert!(!String::from_utf8_lossy(&reply.body).contains("first caller"));
}

#[tokio::test]
async fn keyed_reply_is_refused_to_a_different_agent() {
    let (planes, _) = keyed_reply_fixture().await;
    let mut facts = planes.routes.get(8, 3).unwrap();
    facts.identity.agent_project_id = "other-project".into();
    facts.scope.as_mut().unwrap().attributes.agent_id = Some("other-project".into());
    planes.routes.insert(10, 3, facts);
    assert_replay_refused(
        keyed_reply(&planes, 10, 2, flat_tools::BROWSER_USE, "different agent").await,
        "call_result_not_retained",
    );
}

#[tokio::test]
async fn keyed_reply_requires_matching_agent_attestation() {
    for original_attested in [false, true] {
        let planes = bound_run().await;
        let mut original = planes.routes.get(8, 3).unwrap();
        original.agent_project_id_attested = original_attested;
        let mut retry = original.clone();
        retry.agent_project_id_attested = !original_attested;
        planes.routes.insert(8, 3, original);
        planes.routes.insert(10, 3, retry);

        let first = keyed_reply(&planes, 8, 1, flat_tools::BROWSER_USE, "first caller").await;
        assert_eq!(first.header.ty, FrameType::Response);
        assert_replay_refused(
            keyed_reply(
                &planes,
                10,
                2,
                flat_tools::BROWSER_USE,
                "changed attestation",
            )
            .await,
            "call_result_not_retained",
        );
    }
}

#[tokio::test]
async fn keyed_reply_is_refused_to_a_different_scope() {
    let (planes, _) = keyed_reply_fixture().await;
    let mut facts = planes.routes.get(8, 3).unwrap();
    facts.scope.as_mut().unwrap().scope_epoch += 1;
    planes.routes.insert(10, 3, facts);
    assert_replay_refused(
        keyed_reply(&planes, 10, 2, flat_tools::BROWSER_USE, "different scope").await,
        "call_result_not_retained",
    );
}

#[tokio::test]
async fn keyed_reply_is_refused_to_a_different_conversation() {
    let (planes, _) = keyed_reply_fixture().await;
    let mut facts = planes.routes.get(8, 3).unwrap();
    facts.identity.conversation_key = "other-conversation".into();
    planes.routes.insert(10, 3, facts);
    assert_replay_refused(
        keyed_reply(
            &planes,
            10,
            2,
            flat_tools::BROWSER_USE,
            "different conversation",
        )
        .await,
        "call_result_not_retained",
    );
}

#[tokio::test]
async fn keyed_reply_is_refused_to_a_different_tool() {
    let (planes, _) = keyed_reply_fixture().await;
    assert_replay_refused(
        keyed_reply(
            &planes,
            8,
            2,
            browser_session::BROWSER_STATUS,
            "different tool",
        )
        .await,
        "call_result_not_retained",
    );
}

#[tokio::test]
async fn keyed_reply_for_another_principal_is_a_fresh_call() {
    let (planes, first) = keyed_reply_fixture().await;
    let mut facts = planes.routes.get(8, 3).unwrap();
    facts.principal = Some(subc_protocol::Principal::Reserved {
        module_id: "broca".into(),
    });
    assert!(facts.admits_session_calls());
    planes.routes.insert(10, 3, facts);
    let second = keyed_reply(&planes, 10, 2, flat_tools::BROWSER_USE, "second caller").await;
    assert_eq!(second.header.ty, FrameType::Response);
    assert_eq!(
        serde_json::from_slice::<Value>(&second.body).unwrap()["detail"]["value"],
        "second caller"
    );
    assert_ne!(second.body, first.body);
}

#[tokio::test]
async fn keyed_reply_for_the_same_admitted_caller_replays_across_routes() {
    let (planes, first) = keyed_reply_fixture().await;
    planes
        .routes
        .insert(10, 3, planes.routes.get(8, 3).unwrap());
    let second = keyed_reply(&planes, 10, 2, flat_tools::BROWSER_USE, "must not run").await;
    assert_eq!(second.header.ty, FrameType::Response);
    assert_eq!(second.header.corr, 2);
    assert_eq!(second.body, first.body);
}

#[tokio::test]
async fn keyed_reply_rechecks_the_current_capability_scope() {
    let (planes, _) = keyed_reply_fixture().await;
    let mut facts = planes.routes.get(8, 3).unwrap();
    facts.effective_capability_scope = Some(Vec::new());
    planes.routes.insert(10, 3, facts);
    assert_replay_refused(
        keyed_reply(&planes, 10, 2, flat_tools::BROWSER_USE, "denied capability").await,
        "capability_denied",
    );
}

#[tokio::test]
async fn keyed_reply_rechecks_current_session_admission() {
    let planes = bound_run().await;
    let first = keyed_reply(&planes, 9, 1, flat_tools::BROWSER_USE, "first caller").await;
    assert_eq!(first.header.ty, FrameType::Response);
    let mut facts = planes.routes.get(9, 3).unwrap();
    facts.codemode_head = None;
    assert!(!facts.admits_session_calls());
    planes.routes.insert(10, 3, facts);
    assert_replay_refused(
        keyed_reply(&planes, 10, 2, flat_tools::BROWSER_USE, "denied session").await,
        SESSION_CALLER_NOT_ADMITTED,
    );
}

async fn cache_browser_reply_for_action(planes: &Planes, arguments: Value) {
    let reply = exchange(
        planes,
        8,
        1,
        json!({"name":"browser_use", "call_key":"replay-key", "preset":"first caller", "arguments":arguments}),
    )
    .await;
    assert_eq!(reply.header.ty, FrameType::Response);
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body).unwrap()["detail"]["value"],
        "first caller"
    );
}

#[tokio::test]
async fn keyed_reply_rechecks_the_original_user_browser_capability() {
    let planes = bound_run().await;
    cache_browser_reply_for_action(&planes, json!({"browser":"user", "action":"snapshot"})).await;
    let mut facts = planes.routes.get(8, 3).unwrap();
    facts.effective_capability_scope = Some(vec![flat_tools::BROWSER_USE.into()]);
    planes.routes.insert(10, 3, facts);
    assert_replay_refused(
        keyed_reply(&planes, 10, 2, flat_tools::BROWSER_USE, "different action").await,
        "capability_denied",
    );
}

#[tokio::test]
async fn keyed_reply_rechecks_the_original_browser_control_operation() {
    let (planes, first) = keyed_reply_fixture().await;
    let mut facts = planes.routes.get(8, 3).unwrap();
    facts.control_operations.clear();
    planes.routes.insert(10, 3, facts);
    let second = keyed_reply(&planes, 10, 2, flat_tools::BROWSER_USE, "denied control").await;
    let body: Value = serde_json::from_slice(&second.body).unwrap();
    assert_eq!(body["outcome"], "authorization_denied", "{body}");
    assert_ne!(second.body, first.body);
    assert!(!String::from_utf8_lossy(&second.body).contains("first caller"));
}

#[tokio::test]
async fn keyed_reply_rechecks_a_management_actions_run_ban() {
    let planes = bound_run().await;
    cache_browser_reply_for_action(
        &planes,
        json!({"action":"present", "origin":"https://example.com"}),
    )
    .await;
    let mut facts = planes.routes.get(8, 3).unwrap();
    facts.call_mode = CallMode::Codemode;
    planes.routes.insert(10, 3, facts);
    let reply = keyed_reply(&planes, 10, 2, flat_tools::BROWSER_USE, "different action").await;
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(body["detail"]["reason"], "agent_run", "{body}");
    assert!(!String::from_utf8_lossy(&reply.body).contains("first caller"));
}

#[tokio::test]
async fn keyed_reply_cannot_bypass_the_original_user_browser_mode_check() {
    let planes = bound_run().await;
    cache_browser_reply_for_action(&planes, json!({"browser":"user", "action":"snapshot"})).await;
    let mut facts = planes.routes.get(8, 3).unwrap();
    facts.call_mode = CallMode::Codemode;
    planes.routes.insert(10, 3, facts);
    assert_replay_refused(
        keyed_reply(&planes, 10, 2, flat_tools::BROWSER_USE, "different action").await,
        "call_mode_unsupported",
    );
}

#[tokio::test]
async fn run_resolves_head_computer_images_and_elements_not_run_bind_handles() {
    use cerebellum_computer::app_state::{
        image::ImageMapping,
        session::{ElementResolution, RegisteredImage},
        source::{RawAppState, RawElement},
    };
    let planes = bound_run().await;
    let sessions = planes.management.apps.app_state_sessions();
    let grant = cerebellum_computer::platform::ProcessGrant {
        bundle_identity: "com.example.Test".into(),
        pid: 42,
        process_generation_evidence: "generation".into(),
    };
    let image = RegisteredImage {
        bundle_identity: grant.bundle_identity.clone(),
        pid: 42,
        process_generation: grant.process_generation_evidence.clone(),
        width_px: 100,
        height_px: 100,
        mapping: ImageMapping::for_window((0.0, 0.0), (100.0, 100.0), (100, 100), (100, 100))
            .unwrap(),
    };
    let image_id = sessions.register_image("head-conversation", image.clone());
    let foreign_image = sessions.register_image("misleading-session", image.clone());
    let read = sessions.observe(
        "head-conversation",
        &grant,
        &RawAppState {
            roots: vec![RawElement::fixture(1, "AXButton").titled("Save")],
            focused: None,
            unreadable_subtrees: 0,
            limits_hit: Default::default(),
        },
    );
    let element = read.roots[0].element_id.as_ref().unwrap();
    let run = planes.routes.get(9, 3).unwrap();
    assert_eq!(
        sessions.resolve_image(&run.identity.conversation_key, &image_id),
        Some(image)
    );
    assert!(sessions
        .resolve_image(&run.identity.conversation_key, &foreign_image)
        .is_none());
    assert!(matches!(
        sessions.resolve(&run.identity.conversation_key, element),
        ElementResolution::Live { pid: 42, .. }
    ));
    assert!(matches!(
        sessions.resolve("misleading-session", element),
        ElementResolution::Stale
    ));
}

#[tokio::test]
async fn codemode_capture_consent_detaches_without_starting_a_handoff() {
    let fixture = cerebellum_browser::for_tests::capture_fixture::fixture();
    let consent = tests::ScriptedConsent::new();
    detach(&consent, "run-capture");
    let planes = attach_consent(tests::capture_planes(&fixture), &consent);
    bind_head(&planes).await;
    exchange(
        &planes,
        0,
        2,
        serde_json::to_value(run_bind(run_stamp())).unwrap(),
    )
    .await;
    let reply = exchange(
        &planes,
        9,
        3,
        json!({"name":"browser_use","call_key":"run-capture-key", "arguments":{
        "action":"capture_login","credential_domain":"ollama.com","account":"work",
        "fetch_url":"https://ollama.com/settings","login_url":"https://ollama.com/signin"}}),
    )
    .await;
    let reply: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply["errorCode"], "held_unsupported", "{reply}");
    assert_eq!(reply["structuredContent"]["detail"]["step"], "consent");
    assert_eq!(
        reply["structuredContent"]["detail"]["origin"],
        "https://ollama.com"
    );
    assert_eq!(consent.cards().len(), 1);
    assert!(!consent
        .methods()
        .iter()
        .any(|method| method == cingulate_client::wire::CONSENT_AWAIT));
}

#[tokio::test]
async fn codemode_pre_handoff_failures_are_terminal_not_held() {
    let planes = bound_run().await;
    let reply = exchange(
        &planes,
        9,
        3,
        json!({"name":"browser_use","call_key":"present-failure","arguments":{
        "action":"present","origin":"https://example.com"}}),
    )
    .await;
    let reply: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply["errorCode"], "no_session", "{reply}");
    let reply = exchange(
        &planes,
        9,
        4,
        json!({"name":"browser_use","call_key":"capture-failure","arguments":{
        "action":"capture_login","credential_domain":"example.com","account":"work",
        "fetch_url":"https://example.com/settings","login_url":"http://example.com/signin"}}),
    )
    .await;
    let reply: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply["errorCode"], "capture_url_outside_domain", "{reply}");
}

#[tokio::test]
async fn codemode_covering_site_grant_never_asks_or_holds() {
    let consent = tests::ScriptedConsent::new();
    let planes = attach_consent(
        isolated_test_planes(&Arc::new(HealthState::new())),
        &consent,
    );
    bind_head(&planes).await;
    exchange(
        &planes,
        0,
        2,
        serde_json::to_value(run_bind(run_stamp())).unwrap(),
    )
    .await;
    let store = planes.management.agent_grants();
    let now = store.now_ms();
    store
        .upsert(
            agent_grants::AgentGrant {
                id: String::new(),
                holder: agent_grants::GrantHolder::Head {
                    agent_id: "test-project".into(),
                },
                subject: agent_grants::GrantSubject::AllSites,
                browser_target: Some(agent_grants::BrowserTarget::AgentProfile),
                machine_uuid: "test-machine".into(),
                granted_at_ms: now,
                expires_at_ms: None,
                card_ref: None,
                max_level: 2,
                hazards: vec![],
                team_id: None,
                designated_requirement: None,
            },
            now,
        )
        .unwrap();
    let reply = exchange(
        &planes,
        9,
        3,
        json!({"name":"browser_use","arguments":{
        "action":"open_grant","origins":["https://example.com"],"hazards":[]}}),
    )
    .await;
    let reply: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply["structuredContent"]["outcome"], "granted", "{reply}");
    assert_ne!(reply["isError"], true);
    assert!(consent.cards().is_empty());
}

async fn start_queued_run(planes: &Planes, key: &str) -> (mpsc::Receiver<Frame>, CancelHandle) {
    let (tx, rx) = mpsc::channel(8);
    handle_frame_for_test(
        request(
            9,
            30,
            json!({"name":"browser_use","call_key":key,"arguments":{"action":"snapshot"}}),
        ),
        &tx,
        planes,
    )
    .await
    .unwrap();
    let cancel = planes.cancellations.get((9, 3, 30)).unwrap();
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            if matches!(
                planes.calls.lookup_exact("reserved:basal", key),
                journal::call_records::Lookup::Own(_)
            ) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("keyed call admitted before withdrawal");
    (rx, cancel)
}

async fn withdraw(planes: &Planes, channel: u16, key: &str, carrier: Option<&str>) -> Value {
    let mut args = json!({"call_key":key});
    if let Some(carrier) = carrier {
        args["carrier"] = json!(carrier);
    }
    let reply = exchange(
        planes,
        channel,
        40,
        json!({"name":"tool.withdraw","arguments":args}),
    )
    .await;
    serde_json::from_slice(&reply.body).unwrap()
}

#[tokio::test]
async fn withdraw_ignores_unknown_members_and_non_stop_reasons() {
    let planes = bound_run().await;
    let args = json!({"call_key":"no-such-call"});
    let ordinary = exchange(
        &planes,
        9,
        40,
        json!({"name":"tool.withdraw","arguments":args}),
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&ordinary.body).unwrap(),
        json!({"answer":"unknown_call"})
    );
    for (field, value) in [
        ("reason", json!("person_stopped")),
        ("reason", json!("some_future_reason")),
        ("reason", json!(42)),
        ("some_future_member", json!({"nested":true})),
    ] {
        let mut args = args.clone();
        args[field] = value;
        let answer = exchange(
            &planes,
            9,
            40,
            json!({"name":"tool.withdraw","arguments":args}),
        )
        .await;
        assert_eq!(answer.body, ordinary.body, "argument {field}");
    }
}

async fn bind_carrier(planes: &Planes, module: &str, scope: ScopeStamp) {
    let mut bind = run_bind(scope);
    if let ModuleControlRequest::RouteBind {
        route_channel,
        principal,
        call_mode,
        ..
    } = &mut bind
    {
        *route_channel = 10;
        *principal = Some(subc_protocol::Principal::Reserved {
            module_id: module.into(),
        });
        *call_mode = None;
    }
    assert_eq!(
        exchange(planes, 0, 4, serde_json::to_value(bind).unwrap())
            .await
            .header
            .ty,
        FrameType::Response
    );
}

#[tokio::test]
async fn withdraw_fires_run_cancellation_and_reports_started_honestly() {
    use cerebellum_desktop::for_tests::cursor::{cursor_identity, CursorFixture};

    let mut planes = bound_run().await;
    let (cursor, mut cursor_lines) = crate::computer_capability::cursor::Coordinator::channel();
    planes.cursor_for_test = Some(cursor.clone());
    planes.route_test_handler = Some(Arc::new(move || {
        let cursor = cursor.clone();
        Box::pin(async move {
            let call = TerminalArbiter::current().unwrap();
            if call.request.header.corr == 30 {
                for (agent, call) in [("withdrawn", Some(call)), ("unrelated", None)] {
                    cursor.draw_for_test(&cursor_identity(
                        agent,
                        call.map(|call| {
                            call as Arc<dyn crate::computer_capability::call::DesktopCall>
                        }),
                        None,
                    ));
                }
            }
        })
    }));
    let (lane, _) = planes
        .browser_queue
        .arrive("head-conversation".into(), None)
        .acquire()
        .await;
    let (mut replies, cancel) = start_queued_run(&planes, "cancel-run").await;
    let answer = withdraw(&planes, 9, "cancel-run", None).await;
    assert_eq!(answer["answer"], "already_started", "{answer}");
    assert!(cancel.is_cancelled());
    let line = cursor_lines.try_recv().unwrap();
    assert!(
        matches!(line, cerebellum_computer::cursor::CursorLine::Hide(hide)
        if hide.agent == "withdrawn")
    );
    assert!(cursor_lines.try_recv().is_err());
    let reply = tokio::time::timeout(HANG_GUARD, replies.recv())
        .await
        .unwrap()
        .unwrap();
    let reply: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply["code"], "cancelled", "{reply}");
    drop(lane);
}

#[tokio::test]
async fn withdraw_cannot_cancel_another_carriers_matching_key() {
    let planes = bound_run().await;
    bind_carrier(&planes, "aft", run_stamp()).await;
    let (lane, _) = planes
        .browser_queue
        .arrive("head-conversation".into(), None)
        .acquire()
        .await;
    let (_replies, cancel) = start_queued_run(&planes, "shared-key").await;
    let scope = journal::call_records::ScopeIdentity::from_stamp(&run_stamp());
    assert!(matches!(
        planes.calls.begin_attributed(
            "reserved:aft",
            "shared-key",
            "other-conversation",
            Some(scope),
            Default::default(),
            wall_clock_ms()
        ),
        journal::call_records::Begin::Execute(_)
    ));
    let answer = withdraw(&planes, 10, "shared-key", None).await;
    assert_eq!(answer["answer"], "already_started", "{answer}");
    assert!(
        !cancel.is_cancelled(),
        "another carrier's same call_key cannot cancel Basal"
    );
    let answer = withdraw(&planes, 10, "shared-key", Some("reserved:basal")).await;
    assert_eq!(answer["code"], "withdraw_carrier_mismatch", "{answer}");
    assert!(!cancel.is_cancelled());
    withdraw(&planes, 9, "shared-key", None).await;
    drop(lane);
}

#[tokio::test]
async fn person_stop_cannot_cancel_another_carriers_call() {
    let planes = bound_run().await;
    bind_carrier(&planes, "aft", run_stamp()).await;
    let (lane, _) = planes
        .browser_queue
        .arrive("head-conversation".into(), None)
        .acquire()
        .await;
    let (_replies, cancel) = start_queued_run(&planes, "not-afts-call").await;
    let reply = exchange(
        &planes,
        10,
        40,
        json!({"name":"tool.withdraw","arguments":{
            "call_key":"not-afts-call", "carrier":"reserved:basal", "reason":"person_stopped"
        }}),
    )
    .await;
    let answer: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(answer["code"], "withdraw_carrier_mismatch");
    assert!(!cancel.is_cancelled());
    withdraw(&planes, 9, "not-afts-call", None).await;
    drop(lane);
}

#[tokio::test]
async fn authorized_owner_can_withdraw_basal_but_other_scopes_cannot() {
    let planes = bound_run().await;
    let (lane, _) = planes
        .browser_queue
        .arrive("head-conversation".into(), None)
        .acquire()
        .await;
    let (_replies, cancel) = start_queued_run(&planes, "owner-key").await;
    let mut wrong = run_stamp();
    wrong.scope_ref = "different-run".into();
    bind_carrier(&planes, "prefrontal", wrong).await;
    let answer = withdraw(&planes, 10, "owner-key", Some("reserved:basal")).await;
    assert_eq!(answer["code"], "withdraw_not_permitted", "{answer}");
    assert!(!cancel.is_cancelled());
    bind_carrier(
        &planes,
        "prefrontal",
        run_stamp().with_owner_authorized(false),
    )
    .await;
    let answer = withdraw(&planes, 10, "owner-key", Some("reserved:basal")).await;
    assert_eq!(answer["code"], "withdraw_not_permitted", "{answer}");
    assert!(!cancel.is_cancelled());
    bind_carrier(&planes, "prefrontal", run_stamp()).await;
    let answer = withdraw(&planes, 10, "owner-key", Some("reserved:basal")).await;
    assert_eq!(answer["answer"], "already_started", "{answer}");
    assert!(cancel.is_cancelled());
    drop(lane);
}

#[tokio::test]
async fn rename_withdraw_preserves_raw_carrier_and_refuses_other_scope_identities() {
    {
        let before = "prefrontal-core";
        let after = "prefrontal";
        let planes = bound_run().await;
        let owner = |name: &str| subc_protocol::Principal::Reserved {
            module_id: name.into(),
        };
        let mut facts = planes.routes.get(9, 3).unwrap();
        facts.scope.as_mut().unwrap().owner = owner(before);
        planes.routes.insert(9, 3, facts);
        let (lane, _) = planes
            .browser_queue
            .arrive("head-conversation".into(), None)
            .acquire()
            .await;
        let (mut replies, cancel) = start_queued_run(&planes, "rename-withdraw").await;
        for mismatch in ["owner", "ref", "epoch", "authorization"] {
            let mut wrong = run_stamp();
            wrong.owner = owner(after);
            match mismatch {
                "owner" => wrong.owner = owner("basal"),
                "ref" => wrong.scope_ref = "different-run".into(),
                "epoch" => wrong.scope_epoch += 1,
                "authorization" => wrong.owner_authorized = false,
                _ => unreachable!(),
            }
            bind_carrier(&planes, after, wrong).await;
            let answer = withdraw(&planes, 10, "rename-withdraw", Some("reserved:basal")).await;
            let expected = if mismatch == "owner" {
                "withdraw_carrier_mismatch"
            } else {
                "withdraw_not_permitted"
            };
            assert_eq!(answer["code"], expected, "{mismatch}: {answer}");
            assert!(!cancel.is_cancelled());
        }
        let mut stamp = run_stamp();
        stamp.owner = owner(after);
        bind_carrier(&planes, after, stamp).await;
        let answer = withdraw(&planes, 10, "rename-withdraw", Some("reserved:basal")).await;
        assert_eq!(answer["answer"], "already_started", "{answer}");
        assert!(cancel.is_cancelled());
        let journal::call_records::Lookup::Own(record) =
            planes.calls.lookup("reserved:basal", "rename-withdraw")
        else {
            panic!("raw carrier lookup must survive");
        };
        assert_eq!(record.scope.unwrap().owner, format!("reserved:{before}"));
        tokio::time::timeout(HANG_GUARD, replies.recv())
            .await
            .unwrap()
            .unwrap();
        drop(lane);
    }
}

#[tokio::test]
async fn flow_and_worker_admission_stay_separate_from_run_context() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    let mut stamp = run_stamp();
    stamp.attributes.run_id = None;
    stamp.attributes.flow_id = Some("flow-test".into());
    stamp.attributes.delegates = true;
    stamp.kind = ScopeKind::Head;
    let mut bind = run_bind(stamp);
    if let ModuleControlRequest::RouteBind { call_mode, .. } = &mut bind {
        *call_mode = Some(CallMode::Flow);
    }
    assert_eq!(
        exchange(&planes, 0, 1, serde_json::to_value(bind).unwrap())
            .await
            .header
            .ty,
        FrameType::Response
    );
    let flow = planes.routes.get(9, 3).unwrap();
    assert_eq!(flow.flow_id.as_deref(), Some("flow-test"));
    assert!(flow.admits_session_calls());
    assert!(flow.codemode_head.is_none());
    assert_eq!(flow.identity.agent_project_id, "test-project");
    assert!(flow.agent_project_id_attested && flow.acts_as_agent);
    let mut stamp = run_stamp();
    stamp.kind = ScopeKind::Worker;
    stamp.attributes.run_id = None;
    stamp.attributes.agent_id = None;
    let mut bind = run_bind(stamp);
    if let ModuleControlRequest::RouteBind {
        principal,
        call_mode,
        ..
    } = &mut bind
    {
        *principal = session_caller_principal_for_test();
        *call_mode = None;
    }
    assert_eq!(
        exchange(&planes, 0, 2, serde_json::to_value(bind).unwrap())
            .await
            .header
            .ty,
        FrameType::Response
    );
    let worker = planes.routes.get(9, 3).unwrap();
    assert!(worker.admits_session_calls());
    assert!(worker.flow_id.is_none() && worker.codemode_head.is_none());
    assert_eq!(worker.identity.conversation_key, "misleading-session");
    assert_eq!(worker.scope.as_ref().unwrap().kind, ScopeKind::Worker);
}

#[tokio::test]
async fn codemode_image_results_keep_handles_and_dimensions_without_bytes() {
    let reply = json!({"outcome":"ok","image":{"image_id":"head-image","mime":"image/png","width_px":1,"height_px":1,"data_b64":"AA=="}});
    let direct: Value =
        serde_json::from_slice(&tool_result::encode(reply.clone()).unwrap()).unwrap();
    assert!(direct["content"]
        .as_array()
        .unwrap()
        .iter()
        .any(|part| part["type"] == "image"));
    codemode::CALL_DETAIL
        .scope(
            std::cell::RefCell::new(Some(json!({"action":"screenshot"}))),
            async {
                let encoded: Value =
                    serde_json::from_slice(&tool_result::encode(reply.clone()).unwrap()).unwrap();
                assert_eq!(
                    encoded["structuredContent"]["image"]["image_id"],
                    "head-image"
                );
                assert_eq!(encoded["structuredContent"]["image"]["width_px"], 1);
                assert_eq!(encoded["structuredContent"]["image"]["height_px"], 1);
                assert!(encoded["structuredContent"]["image"]
                    .get("data_b64")
                    .is_none());
                assert!(!encoded["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|part| part["type"] == "image"));
                let (tx, mut rx) = mpsc::channel(1);
                send_tool_response(&tx, PROTOCOL_VERSION, 9, 3, 1, reply)
                    .await
                    .unwrap();
                let raw: Value = serde_json::from_slice(&rx.recv().await.unwrap().body).unwrap();
                assert_eq!(raw["image"]["image_id"], "head-image");
                assert!(raw["image"].get("data_b64").is_none());
            },
        )
        .await;
}

#[tokio::test]
async fn run_rejects_superseded_head_routes_before_bind() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    bind_head(&planes).await;
    let old = planes.routes.get(8, 3).unwrap();
    let mut newer = old.scope.unwrap();
    newer.scope_epoch += 1;
    let mut bind = run_bind(newer);
    if let ModuleControlRequest::RouteBind {
        route_channel,
        principal,
        call_mode,
        ..
    } = &mut bind
    {
        *route_channel = 11;
        *principal = session_caller_principal_for_test();
        *call_mode = None;
    }
    assert_eq!(
        exchange(&planes, 0, 2, serde_json::to_value(bind).unwrap())
            .await
            .header
            .ty,
        FrameType::Response
    );
    assert!(
        planes.routes.get(8, 3).is_some(),
        "a superseded route can await its GOODBYE"
    );
    refused_run(&planes, run_bind(run_stamp()), "run_parent_unavailable").await;
}

#[tokio::test]
async fn classic_person_stop_requires_the_same_unscoped_carrier() {
    let planes = isolated_test_planes(&Arc::new(HealthState::new()));
    bind_head(&planes).await;
    let mut facts = planes.routes.get(8, 3).unwrap();
    facts.scope = None;
    let carrier = journal::call_records::principal_label(facts.principal.as_ref());
    let handle = CancelHandle::pending();
    let _call = planes
        .run_calls
        .register(&facts, "key", Some(handle.clone().into()))
        .unwrap();
    let scope = journal::call_records::ScopeIdentity::from_stamp(&run_stamp());
    assert!(planes
        .run_calls
        .cancellation(&carrier, "key", Some(&scope), true)
        .is_none());
    assert!(planes
        .run_calls
        .cancellation("wrong-carrier", "key", None, true)
        .is_none());
    assert!(planes
        .run_calls
        .cancellation(&carrier, "key", None, false)
        .is_none());
    let cancel = planes
        .run_calls
        .cancellation(&carrier, "key", None, true)
        .unwrap();
    assert!(cancel.handle.same_signal(&handle));
}

#[tokio::test]
async fn live_run_cancellation_is_bound_to_its_record_scope() {
    let planes = bound_run().await;
    let facts = planes.routes.get(9, 3).unwrap();
    let request_key = (9, 3, 30);
    let guard = planes.cancellations.register(request_key);
    let terminal = Arc::new(TerminalArbiter::new(request(9, 30, json!({}))));
    guard.bind_call(&terminal);
    terminal.note_cursor_agent("active-agent");
    let _registered = planes
        .run_calls
        .register(
            &facts,
            "scope-key",
            planes.cancellations.get_call(request_key),
        )
        .unwrap();
    let scope = journal::call_records::ScopeIdentity::from_stamp(facts.scope.as_ref().unwrap());
    let keyed = planes
        .run_calls
        .cancellation("reserved:basal", "scope-key", Some(&scope), false)
        .unwrap();
    let by_correlation = planes.cancellations.get_call(request_key).unwrap();
    assert_eq!(keyed.cursor_agent().as_deref(), Some("active-agent"));
    assert_eq!(
        by_correlation.cursor_agent().as_deref(),
        Some("active-agent")
    );
    drop(terminal);
    assert!(keyed.cursor_agent().is_none());
    assert!(by_correlation.cursor_agent().is_none());
    let mut wrong = scope;
    wrong.scope_epoch += 1;
    assert!(planes
        .run_calls
        .cancellation("reserved:basal", "scope-key", Some(&wrong), false)
        .is_none());
    assert!(planes
        .run_calls
        .cancellation("reserved:basal", "scope-key", None, false)
        .is_none());
}
