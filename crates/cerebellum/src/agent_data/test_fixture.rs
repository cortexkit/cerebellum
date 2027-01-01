use crate::for_tests::browser_marks::bind_tool_scope;
use crate::permission_scope_dispatch::test_support::live_head;
use crate::{AcceptedBindFacts, Frame, Planes};
pub(super) use cerebellum_agent_data::for_tests::{params, FakeDoor};
use cortexkit_role_agent_data::Op;
use serde_json::{json, Value};
use std::sync::Arc;
use subc_protocol::{FrameType, Principal, RouteTarget};

pub(super) const AGENT: &str = "agent-x";

pub(crate) fn worker_stamp() -> subc_protocol::scope::ScopeStamp {
    use subc_protocol::scope::{ScopeKind, ScopeParent, ScopeStamp};
    let owner = Principal::Reserved {
        module_id: "prefrontal".into(),
    };
    let mut stamp = ScopeStamp::new(owner.clone(), "sc_worker", 3, ScopeKind::Worker)
        .with_owner_authorized(true);
    stamp.parent = Some(ScopeParent::new(owner, "sc_head_alf", 7));
    stamp
}

pub(super) fn facts(module: &str) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("test", "agent-data"),
        Some(Principal::Reserved {
            module_id: module.into(),
        }),
        None,
        None,
        &RouteTarget::InternalService {
            module_id: "cerebellum".into(),
            service_id: "agent-data".into(),
        },
    )
}

pub(super) async fn wire(
    planes: &Planes,
    caller: AcceptedBindFacts,
    body: Value,
) -> (FrameType, Value) {
    planes.routes.insert(10, 1, caller);
    let frame = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        10,
        1,
        1,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    crate::handle_route_request(frame, &tx, planes)
        .await
        .unwrap();
    let frame = rx.recv().await.unwrap();
    (
        frame.header.ty,
        serde_json::from_slice(&frame.body).unwrap(),
    )
}

pub(super) async fn call(planes: &Planes, method: &str, params: Value) -> Value {
    let (ty, reply) = wire(
        planes,
        facts("entorhinal"),
        json!({"method":method,"params":params}),
    )
    .await;
    assert_eq!(ty, FrameType::Response, "{method}: {reply}");
    let result = reply
        .get("result")
        .expect("success must be wrapped")
        .clone();
    use cortexkit_role_agent_data as contract;
    macro_rules! check {
        ($ty:ty) => {
            serde_json::from_value::<$ty>(result.clone()).map(|_| ())
        };
    }
    match Op::from_method(method).unwrap() {
        Op::Describe => check!(contract::describe::DescribeReply),
        Op::Busy => check!(contract::busy::BusyReply),
        Op::Status => check!(contract::status::StatusReply),
        Op::Prepare => check!(contract::prepare::PrepareReply),
        Op::Export => check!(contract::export::ExportReply),
        Op::Diverged => check!(contract::diverged::DivergedReply),
        Op::Import => check!(contract::import::ImportReply),
        Op::Activate | Op::Abort => check!(contract::EmptyReply),
        Op::Release => check!(contract::release::ReleaseReply),
    }
    .unwrap_or_else(|e| panic!("{method} violated reply contract: {e}"));
    result
}

pub(super) async fn prepare_export(planes: &Planes) {
    call(planes, "agent_data.prepare", params()).await;
    call(planes, "agent_data.export", params()).await;
}

pub(super) async fn release(planes: &Planes) {
    let mut release = params();
    release["archive"] = json!("0123456789abcdef0123456789abcdef");
    assert_eq!(
        call(planes, "agent_data.release", release).await,
        json!({"enforced":true})
    );
}

pub(crate) async fn release_fixture_agent(planes: &Planes) {
    planes.agent_data.set_door(Arc::new(FakeDoor::default()));
    prepare_export(planes).await;
    release(planes).await;
}

pub(crate) fn worker() -> AcceptedBindFacts {
    let stamp = worker_stamp();
    let facts = bind_tool_scope(&stamp);
    assert!(stamp.attributes.agent_id.is_none());
    assert!(!facts.agent_project_id_attested);
    facts
}

pub(crate) fn worker_head() -> Value {
    let mut head = live_head();
    head["scope"]["attributes"]["agent_id"] = json!(AGENT);
    head
}
