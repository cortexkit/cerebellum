use crate::test_support::{cause_samples, HANG_GUARD};
use crate::*;
use subc_protocol::{Principal, RouteTarget};

pub(crate) fn facts(principal: Principal) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("test", "session"),
        Some(principal),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    )
}
pub(crate) fn aggregator() -> AcceptedBindFacts {
    facts(Principal::Reserved {
        module_id: "cingulate".into(),
    })
}
pub(crate) async fn call(
    planes: &Planes,
    facts: AcceptedBindFacts,
    method: &str,
    params: Value,
) -> (FrameType, Value) {
    planes.routes.insert(8, 1, facts);
    let request = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        8,
        1,
        1,
        serde_json::to_vec(&json!({"method":method,"params":params})).unwrap(),
    )
    .unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    crate::handle_route_request(request, &tx, planes)
        .await
        .unwrap();
    let reply = tokio::time::timeout(HANG_GUARD, rx.recv())
        .await
        .unwrap()
        .unwrap();
    (
        reply.header.ty,
        serde_json::from_slice(&reply.body).unwrap(),
    )
}

/// The reply without its causes, which the recorded samples check.
pub async fn operator_revoke_response(planes: &Planes, id: &str) -> Value {
    let (kind, reply) = call(
        planes,
        aggregator(),
        crate::permissions::REVOKE,
        json!({"id": id}),
    )
    .await;
    assert_eq!(kind, FrameType::Response);
    cause_samples::without_causes(reply)
}
