use super::*;
use crate::{HealthState, Planes};
use std::sync::Arc;

tokio::task_local! {
    pub(in crate::management_dispatch::permission_status) static PROBE: fn(Vec<Row>) -> Result<Vec<Reading>, ()>;
}

fn planes(caller: AcceptedBindFacts) -> Planes {
    let planes = crate::isolated_test_planes(&Arc::new(HealthState::new()));
    planes.routes.insert(19, 2, caller);
    planes
}

async fn route_call(planes: &Planes, body: &[u8]) -> Value {
    let frame = request(body);
    let (writer, mut outgoing) = mpsc::channel(2);
    Box::pin(crate::handle_route_request(frame.clone(), &writer, planes))
        .await
        .unwrap();
    let reply = outgoing
        .try_recv()
        .expect("one terminal reply on the route");
    assert_eq!(reply.header.corr, frame.header.corr);
    assert_eq!(reply.header.channel, frame.header.channel);
    assert_eq!(reply.header.epoch, frame.header.epoch);
    assert!(outgoing.try_recv().is_err());
    serde_json::from_slice(&reply.body).unwrap()
}

#[tokio::test]
async fn local_desktop_reads_permission_status_through_management() {
    let reply = PROBE
        .scope(
            |rows| {
                assert_eq!(rows, [Row::Accessibility]);
                Ok(vec![reading(
                    Row::Accessibility,
                    State::Granted,
                    Some(false),
                )])
            },
            route_call(&planes(desktop()), POSITIVE_REQUEST),
        )
        .await;
    assert_eq!(
        reply,
        serde_json::from_slice::<Value>(POSITIVE_RESPONSE).unwrap()
    );
}

fn unexpected_probe(_: Vec<Row>) -> Result<Vec<Reading>, ()> {
    panic!("the route must not reach the permission backend")
}

#[tokio::test]
async fn management_refuses_head_paired_and_flow_routes_without_a_probe() {
    let head = Principal::Reserved {
        module_id: "prefrontal".into(),
    };
    let scoped = AcceptedBindFacts {
        principal: Some(head.clone()),
        ..desktop()
    }
    .with_scope(Some(ScopeStamp::new(
        head,
        "head-scope",
        1,
        ScopeKind::Head,
    )));
    let paired = AcceptedBindFacts {
        principal: Some(Principal::Reserved {
            module_id: "callosum".into(),
        }),
        paired_device: Some(PairedDevice::ProductionPhone),
        ..unstamped()
    };
    let flow = AcceptedBindFacts {
        flow_id: Some("fixture-flow".into()),
        ..desktop()
    };
    for (name, caller) in [("head", scoped), ("paired", paired), ("flow", flow)] {
        let reply = PROBE
            .scope(
                unexpected_probe,
                route_call(&planes(caller), POSITIVE_REQUEST),
            )
            .await;
        assert_eq!(
            reply,
            json!({"outcome": "operator_authority_required"}),
            "{name}"
        );
    }
}

#[tokio::test]
async fn permission_status_refuses_a_worker_without_resolving_its_parent() {
    use crate::{
        cingulate_client::worker_vectors::worker_stamp, permission_scope_dispatch::test_support,
    };

    let stamp = worker_stamp();
    let worker = AcceptedBindFacts {
        principal: Some(stamp.owner.clone()),
        ..unstamped()
    }
    .with_scope(Some(stamp));
    let planes = planes(worker);
    let (_, requests) = test_support::describe(&planes, test_support::live_head());

    let reply = PROBE
        .scope(unexpected_probe, route_call(&planes, POSITIVE_REQUEST))
        .await;
    assert_eq!(reply, json!({"outcome": "operator_authority_required"}));
    let requests = requests.lock().unwrap();
    assert!(
        requests.is_empty(),
        "permission.status looked up the worker's parent: {requests:?}"
    );
}

#[tokio::test]
async fn management_rejects_malformed_permission_batches_before_a_probe() {
    let planes = planes(desktop());
    let cases: &[(&str, &[u8])] = &[
        ("duplicate pair", br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"accessibility"},{"feature":"computer-use","permission":"accessibility"}]}}"#),
        ("repeated envelope key", br#"{"method":"permission.status","params":null,"params":{"rows":[{"feature":"computer-use","permission":"accessibility"}]}}"#),
        ("unknown envelope member", br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"accessibility"}]},"scope":null}"#),
        ("unknown row member", br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"accessibility","state":"granted"}]}}"#),
        ("unknown pair", br#"{"method":"permission.status","params":{"rows":[{"feature":"mail","permission":"accessibility"}]}}"#),
        ("nine rows", br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"accessibility"},{"feature":"computer-use","permission":"screen-recording"},{"feature":"computer-use","permission":"input-monitoring"},{"feature":"calendar","permission":"calendars"},{"feature":"reminders","permission":"reminders"},{"feature":"contacts","permission":"contacts"},{"feature":"mail","permission":"full-disk-access"},{"feature":"messages","permission":"full-disk-access"},{"feature":"computer-use","permission":"accessibility"}]}}"#),
        ("empty rows", br#"{"method":"permission.status","params":{"rows":[]}}"#),
    ];
    for (name, body) in cases {
        let reply = PROBE
            .scope(unexpected_probe, route_call(&planes, body))
            .await;
        assert_eq!(reply, json!({"outcome": "invalid_request"}), "{name}");
    }
}

const FDA_ONLY: &[u8] = br#"{"method":"permission.status","params":{"rows":[{"feature":"messages","permission":"full-disk-access"},{"feature":"mail","permission":"full-disk-access"}]}}"#;

#[tokio::test]
async fn management_keeps_request_order_without_probing_full_disk_access() {
    let planes = planes(desktop());
    let mixed = br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"screen-recording"},{"feature":"mail","permission":"full-disk-access"},{"feature":"computer-use","permission":"accessibility"},{"feature":"messages","permission":"full-disk-access"}]}}"#;
    let reply = PROBE
        .scope(
            |rows| {
                assert_eq!(rows, [Row::ScreenRecording, Row::Accessibility]);
                Ok(vec![
                    reading(Row::Accessibility, State::Granted, Some(false)),
                    reading(Row::ScreenRecording, State::Unknown, None),
                ])
            },
            route_call(&planes, mixed),
        )
        .await;
    assert_eq!(
        reply,
        json!({"result":{"rows":[
            {"feature":"computer-use","permission":"screen-recording","state":"unknown"},
            {"feature":"mail","permission":"full-disk-access","state":"unknown"},
            {"feature":"computer-use","permission":"accessibility","state":"granted","relaunch_required":false},
            {"feature":"messages","permission":"full-disk-access","state":"unknown"}
        ]}})
    );

    let reply = PROBE
        .scope(unexpected_probe, route_call(&planes, FDA_ONLY))
        .await;
    assert_eq!(
        reply,
        json!({"result":{"rows":[
            {"feature":"messages","permission":"full-disk-access","state":"unknown"},
            {"feature":"mail","permission":"full-disk-access","state":"unknown"}
        ]}})
    );
}

#[tokio::test]
async fn management_status_reports_unavailable_for_every_row_off_macos() {
    let planes = planes(desktop());
    let body = br#"{"method":"permission.status","params":{"rows":[{"feature":"messages","permission":"full-disk-access"},{"feature":"computer-use","permission":"input-monitoring"},{"feature":"calendar","permission":"calendars"}]}}"#;
    let (writer, mut outgoing) = mpsc::channel(2);
    crate::handle_frame_for_test(request(body), &writer, &planes)
        .await
        .unwrap();
    let reply = tokio::time::timeout(std::time::Duration::from_secs(5), outgoing.recv())
        .await
        .expect("one terminal reply on the route")
        .unwrap();
    assert_eq!(reply.header.ty, FrameType::Response);
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body).unwrap(),
        json!({"result":{"rows":[
            {"feature":"messages","permission":"full-disk-access","state":"unavailable"},
            {"feature":"computer-use","permission":"input-monitoring","state":"unavailable"},
            {"feature":"calendar","permission":"calendars","state":"unavailable"}
        ]}})
    );
}
