use std::future::{ready, Ready};

use cerebellum_core::identity::PairedDevice;
use subc_protocol::{
    call_mode::CallMode,
    scope::{ScopeKind, ScopeStamp},
    FrameType, Principal,
};

use super::*;
use crate::management_dispatch::permission_status::tests::{desktop, request};

tokio::task_local! {
    pub(super) static ASK: fn(Row) -> Reading;
}

const SCREEN: &[u8] = br#"{"method":"permission.request","params":{"feature":"computer-use","permission":"screen-recording"}}"#;
const REFUSED: &[u8] = br#"{"outcome":"operator_authority_required"}"#;
const INVALID: &[u8] = br#"{"outcome":"invalid_request"}"#;

async fn exchange<F: Future<Output = Reading>>(
    caller: &AcceptedBindFacts,
    body: &[u8],
    ask: impl FnOnce(Row) -> F,
) -> Vec<u8> {
    let frame = request(body);
    let (writer, mut outgoing) = mpsc::channel(2);
    handle(&frame, &writer, caller, ask).await.unwrap();
    let response = outgoing.try_recv().expect("one terminal reply");
    assert_eq!(response.header.ty, FrameType::Response);
    assert_eq!(response.header.ver, frame.header.ver);
    assert_eq!(response.header.channel, frame.header.channel);
    assert_eq!(response.header.epoch, frame.header.epoch);
    assert_eq!(response.header.corr, frame.header.corr);
    assert!(outgoing.try_recv().is_err());
    response.body.to_vec()
}

fn unexpected_ask(_: Row) -> Ready<Reading> {
    panic!("a refused request must not reach the platform")
}

#[tokio::test]
async fn permission_request_refuses_fonsos_programs_flows_devices_and_workers() {
    let worker_stamp = crate::cingulate_client::worker_vectors::worker_stamp();
    let callers = [
        (
            "Fonso",
            desktop().with_scope(Some(ScopeStamp::new(
                Principal::Direct,
                "fixture",
                1,
                ScopeKind::Head,
            ))),
        ),
        (
            "agent acting as a Fonso",
            AcceptedBindFacts {
                acts_as_agent: true,
                ..desktop()
            },
        ),
        (
            "program",
            AcceptedBindFacts {
                call_mode: CallMode::Codemode,
                ..desktop()
            },
        ),
        (
            "flow",
            AcceptedBindFacts {
                flow_id: Some("fixture".into()),
                ..desktop()
            },
        ),
        (
            "paired phone",
            AcceptedBindFacts {
                paired_device: Some(PairedDevice::ProductionPhone),
                ..desktop()
            },
        ),
        (
            "paired computer",
            AcceptedBindFacts {
                paired_device: Some(PairedDevice::App),
                ..desktop()
            },
        ),
        (
            "worker",
            AcceptedBindFacts {
                principal: Some(worker_stamp.owner.clone()),
                ..desktop()
            }
            .with_scope(Some(worker_stamp)),
        ),
        (
            "unstamped",
            AcceptedBindFacts {
                operator_app: None,
                ..desktop()
            },
        ),
    ];
    for (name, facts) in callers {
        assert_eq!(
            exchange(&facts, SCREEN, unexpected_ask).await,
            REFUSED,
            "{name}"
        );
    }
}

#[tokio::test]
async fn permission_request_rejects_pairs_outside_the_closed_set() {
    let cases: &[&[u8]] = &[
        br#"{"method":"permission.request","params":{"feature":"computer-use","permission":"accessibility"}}"#,
        br#"{"method":"permission.request","params":{"feature":"computer-use","permission":"input-monitoring"}}"#,
        br#"{"method":"permission.request","params":{"feature":"mail","permission":"full-disk-access"}}"#,
        br#"{"method":"permission.request","params":{"feature":"messages","permission":"full-disk-access"}}"#,
        br#"{"method":"permission.request","params":{"feature":"calendar","permission":"contacts"}}"#,
        br#"{"method":"permission.request","params":{"feature":"fixture","permission":"fixture"}}"#,
        br#"{"method":"permission.request","params":{"feature":"computer-use","fea\u0074ure":"computer-use","permission":"screen-recording"}}"#,
        br#"{"method":"permission.request","params":{"feature":"calendar","permission":"calendars","permission":"calendars"}}"#,
        br#"{"method":"permission.request","params":null,"params":{"feature":"calendar","permission":"calendars"}}"#,
        br#"{"method":"permission.request","method":"permission.request","params":{"feature":"calendar","permission":"calendars"}}"#,
        br#"{"method":"permission.request","params":{"feature":"calendar","permission":"calendars","force":true}}"#,
        br#"{"method":"permission.request","params":["calendar","calendars"]}"#,
        br#"{"method":"permission.request","params":{"feature":"calendar","permission":"calendars"},"force":true}"#,
    ];
    for body in cases {
        assert_eq!(
            exchange(&desktop(), body, unexpected_ask).await,
            INVALID,
            "{}",
            String::from_utf8_lossy(body)
        );
    }
}

#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn permission_status_never_reaches_the_request_backend() {
    let planes = crate::isolated_test_planes(&std::sync::Arc::new(crate::HealthState::new()));
    planes.routes.insert(19, 2, desktop());
    let (writer, mut outgoing) = mpsc::channel(2);
    crate::handle_route_request(request(SCREEN), &writer, &planes)
        .await
        .unwrap();
    let reply = outgoing.try_recv().unwrap();
    assert_eq!(&reply.body[..], br#"{"result":{"rows":[{"feature":"computer-use","permission":"screen-recording","state":"unavailable"}]}}"#);

    let status = br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"screen-recording"}]}}"#;
    ASK.scope(|_| panic!("status reached the request backend"), async {
        crate::handle_route_request(request(status), &writer, &planes)
            .await
            .unwrap();
    })
    .await;
    let reply = outgoing.try_recv().unwrap();
    // The status backend was used, not a refusal for an invalid request shape.
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body).unwrap()["result"]["rows"][0]["permission"],
        "screen-recording"
    );
}

mod vectors;

#[cfg(not(mail_source_reviewed))]
#[tokio::test]
async fn mail_automation_is_unavailable_without_the_source_key() {
    let planes = crate::isolated_test_planes(&std::sync::Arc::new(crate::HealthState::new()));
    planes.routes.insert(19, 2, desktop());
    let (writer, mut outgoing) = mpsc::channel(2);
    for body in [
        include_bytes!("../../../tests/vectors/permission-mail-automation-v1/request.json")
            .as_slice(),
        include_bytes!("../../../tests/vectors/permission-mail-automation-v1/status-request.json")
            .as_slice(),
    ] {
        Box::pin(crate::handle_route_request(request(body), &writer, &planes))
            .await
            .unwrap();
        assert_eq!(outgoing.try_recv().unwrap().body, br#"{"result":{"rows":[{"feature":"mail","permission":"automation","state":"unavailable"}]}}"#);
    }
}
