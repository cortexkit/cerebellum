//! Permissions that count on several computers, over the module's real frames:
//! who gets a route, and what a computer answers that shares nothing.

use std::sync::Arc;

use cerebellum::{HealthState, Planes};
use serde_json::{json, Value};
use subc_protocol::session::ModuleControlRequest;
use subc_protocol::{BindIdentity, Flags, Frame, FrameType, Principal, Priority, RouteTarget};
use tokio::sync::mpsc;

use crate::support::hang_guard::HANG_GUARD;

const HARNESS: &str = "callosum-fleet";
const SESSION: &str = "callosum-fleet-guard";

async fn exchange(planes: &Planes, channel: u16, epoch: u32, body: Value) -> (FrameType, Value) {
    let frame = Frame::build(
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        channel,
        epoch,
        7,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap();
    let (writer, mut replies) = mpsc::channel(8);
    cerebellum::handle_frame_for_test(frame, &writer, planes)
        .await
        .unwrap();
    let reply = tokio::time::timeout(HANG_GUARD, replies.recv())
        .await
        .expect("a reply")
        .unwrap();
    (
        reply.header.ty,
        serde_json::from_slice(&reply.body).unwrap(),
    )
}

async fn bind(planes: &Planes, channel: u16, module: &str, identity: BindIdentity) -> FrameType {
    let target = RouteTarget::ManagementSurface {
        module_id: "cerebellum".into(),
    };
    bind_to(planes, channel, module, identity, target).await.0
}

async fn bind_to(
    planes: &Planes,
    channel: u16,
    module: &str,
    identity: BindIdentity,
    target: RouteTarget,
) -> (FrameType, Value) {
    let request = ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode: None,
        route_channel: channel,
        epoch: 1,
        target,
        identity,
        principal: Some(Principal::Reserved {
            module_id: module.into(),
        }),
        consumer_capabilities: None,
        admission_facts: None,
        scope: None,
    };
    exchange(planes, 0, 0, serde_json::to_value(request).unwrap()).await
}

fn calls() -> [Value; 3] {
    [
        json!({"method": "fleet.record_deliver", "params": {"container_b64url": "e30"}}),
        json!({"method": "fleet.records_held", "params": {}}),
        json!({"method": "fleet.records_caught_up", "params": {"through": 1, "fleet_id": "one"}}),
    ]
}

fn inventory_call() -> Value {
    json!({"method": "fleet.recovery_inventory", "params": {"hold": "hold-1", "fleet_id": "one"}})
}

#[tokio::test]
async fn connected_devices_gets_a_route_for_records_and_a_refusal_by_name() {
    let planes = Planes::new(Arc::new(HealthState::new()));
    let own = BindIdentity::new(HARNESS, SESSION);
    assert_eq!(
        bind(&planes, 21, "callosum", own).await,
        FrameType::Response
    );
    for call in calls() {
        // Nothing is known about a group here, because nobody answers.
        let (kind, reply) = exchange(&planes, 21, 1, call.clone()).await;
        assert_eq!(kind, FrameType::Error, "{call}: {reply}");
        assert_eq!(reply["code"], "connected_devices_unavailable", "{call}");
        assert!(reply["message"].as_str().unwrap().contains("Try again"));
    }
    let (kind, reply) = exchange(&planes, 21, 1, inventory_call()).await;
    assert_eq!(
        (kind, &reply["code"]),
        (FrameType::Error, &json!("hold_unknown"))
    );
    assert!(reply["message"].as_str().unwrap().contains("Try again"));
    let other = json!({"method": "permissions.list", "params": {}});
    let (kind, reply) = exchange(&planes, 21, 1, other).await;
    assert_eq!(
        (kind, &reply["code"]),
        (FrameType::Error, &json!("principal_denied"))
    );
}

#[tokio::test]
async fn nobody_else_can_deliver_a_record() {
    let planes = Planes::new(Arc::new(HealthState::new()));
    // The same principal under another name is no route for records.
    for identity in [
        BindIdentity::new(HARNESS, "settings"),
        BindIdentity::new("fed-phone:x", SESSION),
    ] {
        assert_eq!(
            bind(&planes, 22, "callosum", identity).await,
            FrameType::Error
        );
    }
    let phone = format!("fed-phone:{}", "a".repeat(32));
    for (channel, module, identity) in [
        (23, "callosum", BindIdentity::new(phone, SESSION)),
        (24, "cingulate", BindIdentity::new(HARNESS, SESSION)),
        (25, "prefrontal", BindIdentity::new(HARNESS, SESSION)),
    ] {
        assert_eq!(
            bind(&planes, channel, module, identity).await,
            FrameType::Response,
            "{module}"
        );
        for call in calls().into_iter().chain([inventory_call()]) {
            let (kind, reply) = exchange(&planes, channel, 1, call.clone()).await;
            assert_eq!(kind, FrameType::Error, "{module} {call}: {reply}");
            assert_eq!(reply["code"], "principal_denied", "{module} {call}");
        }
    }
}

/// The route for records leads to the management surface and nowhere else.
#[tokio::test]
async fn the_route_for_records_is_refused_on_every_other_surface() {
    let planes = Planes::new(Arc::new(HealthState::new()));
    let module_id = || "cerebellum".to_owned();
    let service = |service_id: &str| RouteTarget::InternalService {
        module_id: module_id(),
        service_id: service_id.into(),
    };
    for target in [
        RouteTarget::ToolProvider {
            module_id: module_id(),
        },
        service(cortexkit_role_agent_data::SERVICE_ID),
        service("something-else"),
    ] {
        let own = BindIdentity::new(HARNESS, SESSION);
        let (kind, reply) = bind_to(&planes, 26, "callosum", own, target.clone()).await;
        assert_eq!(kind, FrameType::Error, "{target:?}: {reply}");
        assert_eq!(reply["code"], "principal_denied", "{target:?}");
        let call = json!({"name": "tool.catalog", "arguments": {}});
        let (_, reply) = exchange(&planes, 26, 1, call).await;
        assert_eq!(reply["code"], "route_not_bound", "{target:?}");
    }
    let own = BindIdentity::new(HARNESS, SESSION);
    assert_eq!(
        bind(&planes, 26, "callosum", own).await,
        FrameType::Response
    );
}
