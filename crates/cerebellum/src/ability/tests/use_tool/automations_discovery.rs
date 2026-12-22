use super::*;
use crate::journal::call_records::{
    Begin, CallScope, DispatchEvidence, Lookup, ReplayAction, ReplayTool, ScopeIdentity, Settlement,
};
use cortexkit_role_tool_provider::{catalog::CatalogAnswer, describe::RoleDescribe, ops, PROVIDES};
use subc_protocol::call_mode::CallMode;
use subc_protocol::session::{ModuleControlRequest, ModuleControlResponse};
use subc_protocol::{ErrorBody, Principal};

const DISCOVERY: u16 = CHANNEL + 1;
const KEY: &str = "basal-catalog-read-0-1";

fn tools() -> RouteTarget {
    RouteTarget::ToolProvider {
        module_id: "cerebellum".into(),
    }
}

fn bind_request(
    channel: u16,
    scope: Option<ScopeStamp>,
    mode: Option<CallMode>,
) -> ModuleControlRequest {
    ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode: mode,
        route_channel: channel,
        epoch: 1,
        target: tools(),
        identity: BindIdentity::new("basal", "basal:flows"),
        principal: principal("basal"),
        consumer_capabilities: None,
        admission_facts: None,
        scope,
    }
}

async fn exchange(fixture: &Fixture, channel: u16, body: &[u8]) -> Frame {
    let epoch = u32::from(channel != 0);
    let request = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        channel,
        epoch,
        19,
        body.to_vec(),
    )
    .unwrap();
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame_for_test(request, &writer, &fixture.planes)
        .await
        .unwrap();
    let reply = tokio::time::timeout(std::time::Duration::from_secs(5), outgoing.recv())
        .await
        .expect("a prompt reply")
        .expect("the writer stays open");
    assert_eq!(
        (reply.header.channel, reply.header.epoch, reply.header.corr),
        (channel, epoch, 19)
    );
    assert!(outgoing.try_recv().is_err(), "one terminal reply");
    reply
}

async fn bind(fixture: &Fixture, request: &ModuleControlRequest) -> Frame {
    exchange(fixture, 0, &serde_json::to_vec(request).unwrap()).await
}

fn assert_bind_ack(reply: &Frame) {
    assert_eq!(
        reply.header.ty,
        FrameType::Response,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    assert!(matches!(
        serde_json::from_slice::<ModuleControlResponse>(&reply.body).unwrap(),
        ModuleControlResponse::RouteBindAck {}
    ));
}

fn assert_denied(reply: &Frame, label: &str) {
    assert_eq!(
        reply.header.ty,
        FrameType::Error,
        "{label}: {}",
        String::from_utf8_lossy(&reply.body)
    );
    let error = serde_json::from_slice::<ErrorBody>(&reply.body).unwrap();
    assert_eq!(error.code, "principal_denied", "{label}: {error:?}");
}

fn flow_stamp() -> ScopeStamp {
    ScopeStamp::new(
        principal("basal").unwrap(),
        "installed-flow",
        1,
        ScopeKind::Head,
    )
    .with_owner_authorized(true)
    .with_attributes(
        ScopeAttributes::new()
            .with_agent_id(Some(AGENT.into()))
            .with_delegates(true)
            .with_flow_id(Some("fixture-flow".into())),
    )
}

#[tokio::test]
async fn automations_classic_discovery_binds_without_session_authority() {
    for mode in [Some(CallMode::Classic), None] {
        let fixture = Fixture::new(None);
        let reply = bind(&fixture, &bind_request(DISCOVERY, None, mode)).await;
        assert_bind_ack(&reply);
        let facts = fixture.planes.routes.get(DISCOVERY, 1).unwrap();
        assert!(!facts.admits_session_calls());
        assert!(facts.scope.is_none());
        assert!(!facts.acts_as_agent);
    }
}

#[tokio::test]
async fn automations_classic_discovery_serves_role_and_ability_catalog() {
    let fixture = Fixture::new(None);
    let stamp = flow_stamp();
    assert_bind_ack(
        &bind(
            &fixture,
            &bind_request(CHANNEL, Some(stamp.clone()), Some(CallMode::Flow)),
        )
        .await,
    );
    seed_retained_browser_reply(&fixture, &stamp);
    assert_bind_ack(
        &bind(
            &fixture,
            &bind_request(DISCOVERY, None, Some(CallMode::Classic)),
        )
        .await,
    );
    let describe = exchange(
        &fixture,
        DISCOVERY,
        br#"{"arguments":{},"call_key":"basal-catalog-read-0-0","name":"role.describe"}"#,
    )
    .await;
    assert_eq!(
        describe.header.ty,
        FrameType::Response,
        "{}",
        String::from_utf8_lossy(&describe.body)
    );
    let description: RoleDescribe = serde_json::from_slice(&describe.body).unwrap();
    let major = description.major(PROVIDES).expect("tool-provider major");
    assert!(major.serves(ops::ROLE_DESCRIBE));
    assert!(major.serves(ops::TOOL_CATALOG));

    // Both reads use a key that already belongs to a private stamped-flow reply.
    for request in [
        br#"{"arguments":{"params":{}},"call_key":"basal-catalog-read-0-1","name":"tool.catalog"}"#
            .as_slice(),
        br#"{"name":"tool.catalog","call_key":"basal-catalog-read-0-1","arguments":{"params":{}}}"#,
    ] {
        let catalog = exchange(&fixture, DISCOVERY, request).await;
        assert_eq!(
            catalog.header.ty,
            FrameType::Response,
            "{}",
            String::from_utf8_lossy(&catalog.body)
        );
        let catalog: CatalogAnswer = serde_json::from_slice(&catalog.body).unwrap();
        let ability = catalog
            .tools
            .iter()
            .find(|tool| tool.name == ABILITY_USE)
            .unwrap();
        assert!(ability.modes.as_ref().unwrap().contains(&CallMode::Flow));
    }
    assert!(matches!(
        fixture
            .planes
            .calls
            .lookup_exact("reserved:basal", "basal-catalog-read-0-0"),
        Lookup::Unknown
    ));
    let preset = exchange(&fixture, DISCOVERY, br#"{"arguments":{"params":{},"preset":"flow"},"call_key":"basal-catalog-read-0-2","name":"tool.catalog"}"#).await;
    assert_eq!(preset.header.ty, FrameType::Error);
    let error = serde_json::from_slice::<ErrorBody>(&preset.body).unwrap();
    let ordinary_refusal = crate::tool_provider::no_catalog_variants("preset");
    assert_eq!(error.code, ordinary_refusal.code);
    assert_eq!(error.message, ordinary_refusal.message);
}

#[tokio::test]
async fn automations_discovery_does_not_admit_other_binds() {
    let fixture = Fixture::new(None);
    let base = bind_request(DISCOVERY, None, Some(CallMode::Classic));
    let with = |edit: &dyn Fn(&mut Value)| {
        let mut bind = serde_json::to_value(&base).unwrap();
        edit(&mut bind);
        bind
    };
    for (label, request) in [
        (
            "unverified",
            with(&|bind| bind["principal"] = json!(Principal::Unverified)),
        ),
        (
            "absent",
            with(&|bind| {
                bind.as_object_mut().unwrap().remove("principal");
            }),
        ),
        (
            "another module",
            with(&|bind| bind["principal"] = json!(principal("basal-shadow"))),
        ),
        (
            "management",
            with(&|bind| {
                bind["target"] = json!(RouteTarget::ManagementSurface {
                    module_id: "cerebellum".into()
                })
            }),
        ),
        (
            "unsupported surface",
            with(&|bind| {
                bind["target"] = json!(RouteTarget::InternalService {
                    module_id: "cerebellum".into(),
                    service_id: "basal-discovery".into()
                })
            }),
        ),
        (
            "other provider",
            with(&|bind| {
                bind["target"] = json!(RouteTarget::ToolProvider {
                    module_id: "another-provider".into()
                })
            }),
        ),
        (
            "agent authority",
            with(&|bind| {
                bind["admission_facts"] = json!({"agentProjectId": AGENT,"sessionKind":"primary"})
            }),
        ),
        (
            "capability scope",
            with(&|bind| bind["admission_facts"] = json!({"effectiveCapabilityScope":["*"]})),
        ),
        (
            "unstamped flow mode",
            serde_json::to_value(bind_request(DISCOVERY, None, Some(CallMode::Flow))).unwrap(),
        ),
        (
            "unstamped code mode",
            serde_json::to_value(bind_request(DISCOVERY, None, Some(CallMode::Codemode))).unwrap(),
        ),
        (
            "unauthorized flow",
            serde_json::to_value(bind_request(
                DISCOVERY,
                Some(flow_stamp().with_owner_authorized(false)),
                Some(CallMode::Classic),
            ))
            .unwrap(),
        ),
        (
            "a scope without a flow or run",
            serde_json::to_value(bind_request(
                DISCOVERY,
                Some(
                    ScopeStamp::new(
                        principal("basal").unwrap(),
                        "unsupported",
                        1,
                        ScopeKind::Head,
                    )
                    .with_owner_authorized(true),
                ),
                Some(CallMode::Classic),
            ))
            .unwrap(),
        ),
    ] {
        let reply = exchange(&fixture, 0, &serde_json::to_vec(&request).unwrap()).await;
        assert_denied(&reply, label);
        assert!(fixture.planes.routes.get(DISCOVERY, 1).is_none(), "{label}");
    }
}

#[tokio::test]
async fn stamped_automations_flow_still_executes_its_granted_ability() {
    let fixture = Fixture::new(None);
    fixture.seed(AGENT);
    assert_bind_ack(
        &bind(
            &fixture,
            &bind_request(CHANNEL, Some(flow_stamp()), Some(CallMode::Flow)),
        )
        .await,
    );
    let (kind, body) = fixture
        .call(
            CHANNEL,
            CALENDAR,
            "calendars.list",
            json!({}),
            Some("flow-calendar-read"),
        )
        .await;
    assert_eq!(kind, FrameType::Response, "{body}");
    assert_eq!(
        body,
        json!({"ability": CALENDAR, "version": "1.0.0", "action": "calendars.list", "result": {"items": []}})
    );
    let seen = fixture.source.scopes.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0.as_json(), json!({"calendar":["second"]}));
}

fn seed_retained_browser_reply(fixture: &Fixture, stamp: &ScopeStamp) {
    let now = crate::wall_clock_ms();
    let flow = fixture.planes.routes.get(CHANNEL, 1).unwrap();
    let Begin::Execute(ticket) = fixture.planes.calls.begin_tool(
        "reserved:basal",
        KEY,
        &flow.identity.conversation_key,
        CallScope::Recorded(Some(ScopeIdentity::from_stamp(stamp))),
        Default::default(),
        now,
        Some(ReplayTool {
            name: Some("browser_use".into()),
            agent: Some(AGENT.into()),
            action: ReplayAction::UserBrowser {
                action: "snapshot".into(),
                capability: Some(crate::browser::SNAPSHOT.into()),
            },
        }),
    ) else {
        panic!("the stamped flow has a new call key");
    };
    // A replay of this retained person-browser reply would carry a privacy mark.
    let stored = Frame::build(
        FrameType::Response,
        crate::control_flags(),
        CHANNEL,
        1,
        1,
        br#"{"outcome":"ok","browser":"user","state_text":"private fixture text"}"#.to_vec(),
    )
    .unwrap();
    fixture.planes.calls.settle(
        ticket,
        Settlement::from_reply(
            &stored,
            DispatchEvidence {
                committed: true,
                ..Default::default()
            },
        ),
        now,
    );
    assert!(
        matches!(fixture.planes.calls.lookup_exact("reserved:basal", KEY), Lookup::Own(snapshot) if snapshot.reply.is_some())
    );
}

#[tokio::test]
async fn automations_discovery_refuses_non_discovery_before_calls_or_replay() {
    let mut fixture = Fixture::new(None);
    fixture.seed(AGENT);
    let stamp = flow_stamp();
    assert_bind_ack(
        &bind(
            &fixture,
            &bind_request(CHANNEL, Some(stamp.clone()), Some(CallMode::Flow)),
        )
        .await,
    );
    seed_retained_browser_reply(&fixture, &stamp);
    assert_bind_ack(
        &bind(
            &fixture,
            &bind_request(DISCOVERY, None, Some(CallMode::Classic)),
        )
        .await,
    );
    let routed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    fixture.planes.route_test_handler = Some(Arc::new({
        let routed = Arc::clone(&routed);
        move || {
            routed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Box::pin(async {})
        }
    }));
    let marks = fixture.planes.private_content.state_for_test();
    for (label, body) in [
        (
            "late pull",
            r#"{"name":"late_results","arguments":{"since":null}}"#,
        ),
        (
            "late ack",
            r#"{"name":"late_results.ack","arguments":{"through":"fixture-cursor"}}"#,
        ),
        (
            "withdraw",
            r#"{"name":"tool.withdraw","arguments":{"call_key":"basal-catalog-read-0-1"}}"#,
        ),
        ("views", r#"{"name":"tool.views","arguments":{}}"#),
        ("management", r#"{"method":"browser.status","params":{}}"#),
        (
            "browser call",
            r#"{"name":"browser_use","arguments":{"action":"launch"}}"#,
        ),
        (
            "computer call",
            r#"{"name":"computer_use","arguments":{"action":"status"}}"#,
        ),
        (
            "ability call",
            r#"{"name":"ability_use","call_key":"new-ability-key","arguments":{"ability":"@cortexkit/ability-calendar","action":"calendars.list","input":{}}}"#,
        ),
        (
            "setup",
            r#"{"method":"ability_access.grant","params":{"ability":"@cortexkit/ability-calendar"}}"#,
        ),
        (
            "marked replay",
            r#"{"name":"browser_use","call_key":"basal-catalog-read-0-1","arguments":{"browser":"user","action":"snapshot"}}"#,
        ),
        (
            "arbitrary key",
            r#"{"name":"tool.catalog","arguments":{"params":{}},"call_key":"unrelated"}"#,
        ),
        (
            "nondecimal sequence",
            r#"{"name":"role.describe","arguments":{},"call_key":"basal-catalog-read-0-+1"}"#,
        ),
        ("missing key", r#"{"name":"role.describe","arguments":{}}"#),
        (
            "progress_token",
            r#"{"name":"role.describe","arguments":{},"call_key":"basal-catalog-read-0-1","progress_token":"token"}"#,
        ),
        (
            "tool_call_id",
            r#"{"name":"tool.catalog","arguments":{"params":{}},"call_key":"basal-catalog-read-0-1","tool_call_id":null}"#,
        ),
        (
            "mixed envelope",
            r#"{"name":"tool.catalog","arguments":{"params":{}},"call_key":"basal-catalog-read-0-1","method":"browser.launch"}"#,
        ),
        (
            "duplicate name",
            r#"{"name":"tool.withdraw","name":"tool.catalog","arguments":{"params":{}},"call_key":"basal-catalog-read-0-1"}"#,
        ),
        (
            "duplicate arguments",
            r#"{"name":"role.describe","arguments":{"bad":true},"arguments":{},"call_key":"basal-catalog-read-0-1"}"#,
        ),
        (
            "duplicate params",
            r#"{"name":"tool.catalog","arguments":{"params":{},"params":{}},"call_key":"basal-catalog-read-0-1"}"#,
        ),
        (
            "bad role arguments",
            r#"{"name":"role.describe","arguments":{"name":"tool.catalog"},"call_key":"basal-catalog-read-0-1"}"#,
        ),
        (
            "positional role arguments",
            r#"{"name":"role.describe","arguments":[],"call_key":"basal-catalog-read-0-1"}"#,
        ),
        (
            "positional catalog arguments",
            r#"{"name":"tool.catalog","arguments":[{}],"call_key":"basal-catalog-read-0-1"}"#,
        ),
        (
            "missing catalog params",
            r#"{"name":"tool.catalog","arguments":{},"call_key":"basal-catalog-read-0-1"}"#,
        ),
        (
            "catalog selection",
            r#"{"name":"tool.catalog","arguments":{"params":{"tools":["ability_use"]}},"call_key":"basal-catalog-read-0-1"}"#,
        ),
    ] {
        let reply = exchange(&fixture, DISCOVERY, body.as_bytes()).await;
        assert_denied(&reply, label);
        assert!(
            !String::from_utf8_lossy(&reply.body).contains("private fixture text"),
            "{label}"
        );
    }
    let oversized = json!({"name":"role.describe", "arguments":{}, "call_key":format!("basal-catalog-read-{}-0", "9".repeat(256))});
    assert_denied(
        &exchange(
            &fixture,
            DISCOVERY,
            &serde_json::to_vec(&oversized).unwrap(),
        )
        .await,
        "oversized key",
    );
    assert_eq!(routed.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert!(fixture.source.steps.lock().unwrap().is_empty());
    assert!(matches!(
        fixture
            .planes
            .calls
            .lookup_exact("reserved:basal", "new-ability-key"),
        Lookup::Unknown
    ));
    assert_eq!(fixture.planes.private_content.state_for_test(), marks);
}
