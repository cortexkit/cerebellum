//! Requests sent through the real catalog consumer and management handlers.

use crate::{AcceptedBindFacts, Planes};
use serde_json::{json, Value};
use std::time::Duration;
use subc_protocol::{
    peer::OperatorApp,
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    BindIdentity, Frame, FrameType, Principal, RouteTarget,
};
use tokio::{sync::mpsc, time::Instant};

fn principal(module: &str) -> Principal {
    Principal::Reserved {
        module_id: module.into(),
    }
}

pub(in crate::ability_tests::catalog) fn tool_facts(flow: bool) -> AcceptedBindFacts {
    tool_facts_for("agent", flow)
}

pub(in crate::ability_tests::catalog) fn tool_facts_for(
    agent: &str,
    flow: bool,
) -> AcceptedBindFacts {
    let stamp = ScopeStamp::new(principal("prefrontal"), "catalog-test", 1, ScopeKind::Head)
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some(agent.into()))
                .with_flow_id(flow.then(|| "test-flow".into())),
        )
        .with_owner_authorized(true);
    let mut facts = AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "catalog"),
        Some(principal(if flow { "basal" } else { "prefrontal" })),
        Some(&json!({"agentProjectId":agent, "sessionKind":"primary"})),
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(Some(stamp));
    facts.identity.agent_project_id = agent.into();
    facts.agent_project_id_attested = true;
    if flow {
        facts.flow_id = Some("test-flow".into());
        facts.acts_as_agent = true;
    }
    assert_eq!(crate::ability_use::agent(&facts), Some(agent));
    facts
}

pub(in crate::ability_tests::catalog) async fn invoke(
    planes: &Planes,
    name: &str,
    flow: bool,
) -> Frame {
    // This would fail input validation without the commit or withdrawn check.
    invoke_with_args(planes, name, "sample.read", false.into(), flow).await
}

pub(in crate::ability_tests::catalog) async fn invoke_with_args(
    planes: &Planes,
    name: &str,
    action: &str,
    input: Value,
    flow: bool,
) -> Frame {
    let facts = tool_facts(flow);
    planes.routes.insert(20, 1, facts.clone());
    let frame = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        20,
        1,
        7,
        b"{}".to_vec(),
    )
    .unwrap();
    let (writer, mut outgoing) = mpsc::channel(8);
    let args = json!({"ability":name,"action":action,"input":input});
    crate::call_context::CALL_DEADLINE
        .scope(
            Instant::now() + Duration::from_secs(10),
            crate::tool_dispatch::ability_calls::handle(
                &frame,
                &writer,
                &facts,
                planes,
                Some(&args),
                Default::default(),
            ),
        )
        .await
        .unwrap();
    outgoing.try_recv().unwrap()
}

pub(in crate::ability_tests::catalog) async fn settings(
    planes: &Planes,
    method: &str,
    params: Value,
) -> Frame {
    let mut facts = AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "catalog"),
        Some(Principal::Direct),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    );
    facts.operator_app = Some(OperatorApp::new("alfonso-desktop", 42));
    planes.routes.insert(19, 1, facts);
    let body = serde_json::to_vec(&json!({"method":method,"params":params})).unwrap();
    let frame = Frame::build(FrameType::Request, crate::control_flags(), 19, 1, 7, body).unwrap();
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame_for_test(frame, &writer, planes)
        .await
        .unwrap();
    // A hang guard only: a cold Windows runner can take over 2 s to answer.
    tokio::time::timeout(Duration::from_secs(30), outgoing.recv())
        .await
        .unwrap()
        .unwrap()
}

pub(in crate::ability_tests::catalog) fn reply(frame: &Frame) -> Value {
    serde_json::from_slice(&frame.body).unwrap()
}
