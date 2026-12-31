use super::*;
use crate::{management, manifest};
use serde_json::{json, Value};
use subc_protocol::{
    peer::OperatorApp,
    scope::{ScopeKind, ScopeStamp},
    BindIdentity, Principal, RouteTarget,
};

fn direct(conversation: &str) -> AcceptedBindFacts {
    bound(&BindIdentity::new("", conversation))
}

/// `ck restore` as it binds in subc-core (`restore/host.rs`).
fn ck_restore() -> AcceptedBindFacts {
    bound(&BindIdentity::new("ck", "restore"))
}

fn bound(identity: &BindIdentity) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        identity,
        Some(Principal::Direct),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    )
}

async fn request(caller: AcceptedBindFacts, bytes: &[u8], available: bool) -> Value {
    let mut planes = crate::Planes::new(std::sync::Arc::new(crate::HealthState::new()));
    if !available {
        planes.calls = std::sync::Arc::new(CallRecords::without_startup_location());
    }
    planes.routes.insert(19, 2, caller);
    let (writer, mut outgoing) = mpsc::channel(2);
    let frame = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        19,
        2,
        7,
        bytes.to_vec(),
    )
    .unwrap();
    Box::pin(crate::handle_route_request(frame, &writer, &planes))
        .await
        .unwrap();
    let reply = outgoing.try_recv().expect("restore.here replied");
    assert_eq!(reply.header.corr, 7);
    assert_eq!(reply.header.ty, FrameType::Response);
    serde_json::from_slice(&reply.body).unwrap()
}

const HERE: &[u8] = br#"{"method":"restore.here","params":{}}"#;

#[tokio::test]
async fn restore_here_answers_only_local_operators_with_the_closed_request() {
    let desktop = AcceptedBindFacts {
        operator_app: Some(OperatorApp::new("alfonso-desktop", 42)),
        ..direct("")
    };
    for caller in [ck_restore(), direct("")] {
        assert_eq!(request(caller, HERE, true).await, json!({"here_now": []}));
    }
    assert_eq!(
        request(desktop, HERE, false).await,
        json!({"here_now": [], "refused": {"code": "records_not_moved"}})
    );

    let fonso = AcceptedBindFacts {
        principal: Some(Principal::Reserved {
            module_id: "prefrontal".into(),
        }),
        ..direct("chat")
    };
    let flow = AcceptedBindFacts {
        flow_id: Some("fixture-flow".into()),
        ..ck_restore()
    };
    let phone = AcceptedBindFacts {
        principal: Some(Principal::Reserved {
            module_id: "callosum".into(),
        }),
        paired_device: Some(cerebellum_core::identity::PairedDevice::ProductionPhone),
        ..direct("")
    };
    let worker = ck_restore().with_scope(Some(ScopeStamp::new(
        Principal::Direct,
        "worker",
        1,
        ScopeKind::Worker,
    )));
    for caller in [fonso, flow, phone, worker] {
        assert_eq!(
            request(caller, HERE, true).await,
            json!({"outcome":"operator_authority_required"})
        );
    }
    for malformed in [
        br#"{"method":"restore.here"}"#.as_slice(),
        br#"{"method":"restore.here","params":[]}"#,
        br#"{"method":"restore.here","params":{"where":"here"}}"#,
        br#"{"method":"restore.here","params":{},"scope":null}"#,
        br#"{"method":"restore.here","params":{},"params":{}}"#,
    ] {
        let reply = request(direct(""), malformed, true).await;
        assert_eq!(reply["outcome"], "invalid_request", "{reply}");
    }
}

#[test]
fn hello_manifest_always_declares_restore_here_as_a_management_query() {
    for browser in [false, true] {
        let hello = manifest::build_with_browser_config("cerebellum", browser);
        let operation = hello
            .provides
            .iter()
            .find_map(|role| {
                let subc_protocol::manifest::ProviderRole::ManagementSurface { operations, .. } =
                    role
                else {
                    return None;
                };
                operations
                    .iter()
                    .find(|operation| operation.name == management::RESTORE_HERE)
            })
            .expect("restore.here management operation");
        assert_eq!(
            operation.kind,
            subc_protocol::manifest::ManagementOperationKind::Query
        );
    }
}
