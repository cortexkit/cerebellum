use subc_protocol::{
    call_mode::CallMode,
    peer::OperatorApp,
    scope::{ScopeKind, ScopeStamp},
    BindIdentity, RouteTarget,
};

use super::*;
use cerebellum_core::identity::PairedDevice;

const REQUEST: &[u8] = br#"{"method":"macos.permission_windows","params":{}}"#;
const REFUSED: &[u8] = br#"{"outcome":"operator_authority_required"}"#;

/// A program on this computer without an app stamp, such as a script.
fn direct() -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &BindIdentity::new("", ""),
        Some(Principal::Direct),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    )
}

fn desktop() -> AcceptedBindFacts {
    AcceptedBindFacts {
        operator_app: Some(OperatorApp::new("alfonso-desktop", 42)),
        ..direct()
    }
}

fn frame(body: &[u8]) -> Frame {
    Frame::build(
        FrameType::Request,
        crate::control_flags(),
        19,
        2,
        7,
        body.to_vec(),
    )
    .unwrap()
}

async fn reply(body: &[u8], caller: &AcceptedBindFacts) -> Vec<u8> {
    let (writer, mut outgoing) = mpsc::channel(2);
    serve(&frame(body), &writer, caller, &[]).await.unwrap();
    let reply = outgoing.try_recv().expect("one answer");
    assert_eq!(reply.header.corr, 7);
    assert!(outgoing.try_recv().is_err());
    reply.body
}

async fn assert_refused(caller: AcceptedBindFacts) {
    for body in [
        REQUEST,
        br#"{"method":"macos.permission_windows","operator_app":{"app":"alfonso-desktop","pid":42},"params":{}}"#,
    ] {
        assert_eq!(reply(body, &caller).await, REFUSED);
    }
}

#[tokio::test]
async fn the_desktop_app_and_a_plain_direct_caller_get_the_list() {
    for caller in [desktop(), direct()] {
        assert_eq!(reply(REQUEST, &caller).await, br#"{"result":[]}"#);
    }
}

#[tokio::test]
async fn a_paired_device_is_refused() {
    for device in [PairedDevice::ProductionPhone, PairedDevice::App] {
        assert_refused(AcceptedBindFacts {
            principal: Some(Principal::Reserved {
                module_id: "callosum".into(),
            }),
            paired_device: Some(device),
            ..direct()
        })
        .await;
        assert_refused(AcceptedBindFacts {
            paired_device: Some(device),
            ..desktop()
        })
        .await;
    }
}

#[tokio::test]
async fn a_module_is_refused() {
    for module_id in ["prefrontal", "aft", "cingulate"] {
        let principal = Some(Principal::Reserved {
            module_id: module_id.into(),
        });
        assert_refused(AcceptedBindFacts {
            principal: principal.clone(),
            ..direct()
        })
        .await;
        assert_refused(AcceptedBindFacts {
            principal,
            ..desktop()
        })
        .await;
    }
}

#[tokio::test]
async fn a_caller_the_daemon_does_not_know_is_refused() {
    for principal in [None, Some(Principal::Unverified)] {
        assert_refused(AcceptedBindFacts {
            principal,
            ..direct()
        })
        .await;
    }
}

#[tokio::test]
async fn another_stamped_app_is_refused() {
    assert_refused(AcceptedBindFacts {
        operator_app: Some(OperatorApp::new("not-desktop", 42)),
        ..direct()
    })
    .await;
}

#[tokio::test]
async fn a_scoped_route_is_refused() {
    for caller in [direct(), desktop()] {
        assert_refused(caller.with_scope(Some(ScopeStamp::new(
            Principal::Direct,
            "fixture-scope",
            1,
            ScopeKind::Head,
        ))))
        .await;
    }
}

#[tokio::test]
async fn an_agent_is_refused() {
    assert_refused(AcceptedBindFacts {
        acts_as_agent: true,
        ..direct()
    })
    .await;
    assert_refused(AcceptedBindFacts {
        agent_project_id_attested: true,
        ..direct()
    })
    .await;
}

#[tokio::test]
async fn a_flow_is_refused() {
    assert_refused(AcceptedBindFacts {
        flow_id: Some("fixture-flow".into()),
        ..direct()
    })
    .await;
}

#[tokio::test]
async fn a_program_run_is_refused() {
    assert_refused(AcceptedBindFacts {
        call_mode: CallMode::Codemode,
        ..direct()
    })
    .await;
    assert_refused(AcceptedBindFacts {
        codemode_head: Some(Box::new(direct())),
        ..direct()
    })
    .await;
}

#[tokio::test]
async fn another_surface_is_refused() {
    assert_refused(AcceptedBindFacts {
        surface: RouteSurface::Tools,
        ..direct()
    })
    .await;
}

#[tokio::test]
async fn only_the_exact_request_is_answered() {
    for body in [
        br#"{"method":"macos.permission_windows"}"#.as_slice(),
        br#"{"method":"macos.permission_windows","params":null}"#,
        br#"{"method":"macos.permission_windows","params":[]}"#,
        br#"{"method":"macos.permission_windows","params":{"all":true}}"#,
        br#"{"method":"macos.permission_windows","params":{},"scope":null}"#,
        br#"{"method":"macos.permission_windows","params":{},"params":{}}"#,
        br#"["macos.permission_windows",{}]"#,
    ] {
        assert_eq!(
            reply(body, &direct()).await,
            br#"{"outcome":"invalid_request"}"#,
            "{}",
            String::from_utf8_lossy(body)
        );
    }
    let mut other = frame(REQUEST);
    other.header.ty = FrameType::Response;
    let mut control = frame(REQUEST);
    control.header.channel = 0;
    let (writer, mut outgoing) = mpsc::channel(1);
    for frame in [other, control] {
        serve(&frame, &writer, &direct(), &[]).await.unwrap();
        assert!(outgoing.try_recv().is_err());
    }
}

/// The whole way in from a route. Not on macOS, where the test's setup would
/// start the real desktop control.
#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn a_route_reaches_the_operation_only_in_a_reviewed_build() {
    let paired = AcceptedBindFacts {
        principal: Some(Principal::Reserved {
            module_id: "callosum".into(),
        }),
        paired_device: Some(PairedDevice::ProductionPhone),
        ..direct()
    };
    for (caller, reviewed) in [
        (direct(), br#"{"result":[]}"#.as_slice()),
        (desktop(), br#"{"result":[]}"#),
        (paired, REFUSED),
    ] {
        let planes = crate::isolated_test_planes(&std::sync::Arc::new(crate::HealthState::new()));
        planes.routes.insert(19, 2, caller);
        let (writer, mut outgoing) = mpsc::channel(2);
        Box::pin(crate::handle_route_request(
            frame(REQUEST),
            &writer,
            &planes,
        ))
        .await
        .unwrap();
        let reply = outgoing.try_recv().expect("one answer");
        if cfg!(permission_notice_reviewed) {
            assert_eq!(reply.body, reviewed);
        } else {
            assert_eq!(reply.header.ty, FrameType::Error);
            let body: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
            assert_eq!(body["code"], "unknown_method");
        }
    }
    assert_eq!(
        crate::dispatchable_management_operation(METHOD),
        cfg!(permission_notice_reviewed)
    );
}
