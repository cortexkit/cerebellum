use std::{future, time::Duration};

use subc_protocol::{
    call_mode::CallMode,
    peer::OperatorApp,
    scope::{ScopeKind, ScopeStamp},
    BindIdentity, Principal, RouteTarget,
};

use super::*;
use crate::terminal_arbiter::TerminalCause;
use cerebellum_core::identity::PairedDevice;

// The management harness constructs the native computer plane on macOS and
// would run startup preflights. The provider has separate pure macOS tests.
#[cfg(not(target_os = "macos"))]
pub(super) mod entry;

#[tokio::test]
async fn unnamed_permission_status_does_not_add_mail_automation_to_the_checklist() {
    let planes = crate::isolated_test_planes(&std::sync::Arc::new(crate::HealthState::new()));
    planes.routes.insert(19, 2, desktop());
    let (writer, mut outgoing) = mpsc::channel(2);
    let called = |body| Box::pin(crate::handle_route_request(request(body), &writer, &planes));
    for body in [
        br#"{"method":"permission.status","params":{}}"#.as_slice(),
        br#"{"method":"permission.status","params":{"rows":[]}}"#.as_slice(),
    ] {
        called(body).await.unwrap();
        assert_eq!(
            outgoing.try_recv().unwrap().body,
            br#"{"outcome":"invalid_request"}"#
        );
    }

    let original = include_bytes!(
        "../../../tests/vectors/permission-status-v1/desktop-all-eight-request.json"
    );
    called(original).await.unwrap();
    let response: Value = serde_json::from_slice(&outgoing.try_recv().unwrap().body).unwrap();
    let rows = response["result"]["rows"].as_array().unwrap();
    let wanted: Value = serde_json::from_slice(original).unwrap();
    assert_eq!(rows.len(), 8);
    for (row, want) in rows
        .iter()
        .zip(wanted["params"]["rows"].as_array().unwrap())
    {
        assert_eq!(row["feature"], want["feature"]);
        assert_eq!(row["permission"], want["permission"]);
    }
}
mod vectors;

const POSITIVE_REQUEST: &[u8] = br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"accessibility"}]}}"#;
const POSITIVE_RESPONSE: &[u8] = br#"{"result":{"rows":[{"feature":"computer-use","permission":"accessibility","state":"granted","relaunch_required":false}]}}"#;
pub(in crate::management_dispatch) fn desktop() -> AcceptedBindFacts {
    let mut facts = AcceptedBindFacts::from_bind(
        &BindIdentity::new("", ""),
        Some(Principal::Direct),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    );
    facts.operator_app = Some(OperatorApp::new("alfonso-desktop", 42));
    facts
}

fn unstamped() -> AcceptedBindFacts {
    AcceptedBindFacts {
        operator_app: None,
        ..desktop()
    }
}

pub(in crate::management_dispatch) fn request(body: &[u8]) -> Frame {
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

async fn exchange<F>(
    frame: &Frame,
    caller: &AcceptedBindFacts,
    supported_features: &[&str],
    probe: impl FnOnce(Vec<Row>) -> F,
) -> Frame
where
    F: Future<Output = Result<Vec<Reading>, ()>>,
{
    let (writer, mut outgoing) = mpsc::channel(2);
    handle(frame, &writer, caller, supported_features, Some(probe))
        .await
        .unwrap();
    let reply = outgoing.try_recv().expect("one terminal response");
    assert_eq!(reply.header.ty, FrameType::Response);
    assert_eq!(reply.header.ver, frame.header.ver);
    assert_eq!(reply.header.channel, frame.header.channel);
    assert_eq!(reply.header.epoch, frame.header.epoch);
    assert_eq!(reply.header.corr, frame.header.corr);
    assert!(matches!(
        outgoing.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    reply
}

fn no_probe(_: Vec<Row>) -> future::Ready<Result<Vec<Reading>, ()>> {
    panic!("the request must not reach the probe")
}

fn reading(row: Row, state: State, relaunch_required: Option<bool>) -> Reading {
    Reading {
        row,
        state,
        relaunch_required,
    }
}

#[tokio::test]
async fn only_an_unscoped_direct_desktop_on_management_has_authority() {
    use Principal::Reserved;

    let scoped = desktop().with_scope(Some(ScopeStamp::new(
        Principal::Direct,
        "checklist-test-scope",
        1,
        ScopeKind::Head,
    )));
    let callers = [
        ("unstamped", unstamped()),
        (
            "other app",
            AcceptedBindFacts {
                operator_app: Some(OperatorApp::new("not-desktop", 42)),
                ..desktop()
            },
        ),
        (
            "no principal",
            AcceptedBindFacts {
                principal: None,
                ..desktop()
            },
        ),
        (
            "reserved module with a stamp",
            AcceptedBindFacts {
                principal: Some(Reserved {
                    module_id: "prefrontal".into(),
                }),
                ..desktop()
            },
        ),
        ("scoped", scoped),
        (
            "wrong surface",
            AcceptedBindFacts {
                surface: RouteSurface::Tools,
                ..desktop()
            },
        ),
        (
            "paired app even with Direct and stamp",
            AcceptedBindFacts {
                paired_device: Some(PairedDevice::App),
                ..desktop()
            },
        ),
        (
            "paired phone",
            AcceptedBindFacts {
                principal: Some(Reserved {
                    module_id: "callosum".into(),
                }),
                operator_app: None,
                paired_device: Some(PairedDevice::ProductionPhone),
                ..desktop()
            },
        ),
        (
            "flow",
            AcceptedBindFacts {
                flow_id: Some("fixture-flow".into()),
                ..desktop()
            },
        ),
        (
            "codemode head",
            AcceptedBindFacts {
                codemode_head: Some(Box::new(desktop())),
                ..desktop()
            },
        ),
        (
            "codemode",
            AcceptedBindFacts {
                call_mode: CallMode::Codemode,
                ..desktop()
            },
        ),
        (
            "acting as an agent",
            AcceptedBindFacts {
                acts_as_agent: true,
                ..desktop()
            },
        ),
        (
            "attested agent project",
            AcceptedBindFacts {
                agent_project_id_attested: true,
                ..desktop()
            },
        ),
    ];
    let forged_stamp = br#"{"method":"permission.status","operator_app":{"app":"alfonso-desktop","pid":42},"params":{"rows":[{"feature":"computer-use","permission":"accessibility"}]}}"#;
    for (name, caller) in callers {
        for body in [POSITIVE_REQUEST, forged_stamp] {
            let reply = exchange(&request(body), &caller, ALL_FEATURES, no_probe).await;
            assert_eq!(
                reply.body.as_slice(),
                br#"{"outcome":"operator_authority_required"}"#,
                "{name}"
            );
        }
    }
}

#[tokio::test]
async fn only_management_request_frames_are_processed() {
    let mut response = request(POSITIVE_REQUEST);
    response.header.ty = FrameType::Response;
    let mut control = request(POSITIVE_REQUEST);
    control.header.channel = 0;
    let (writer, mut outgoing) = mpsc::channel(1);
    for frame in [response, control] {
        handle(&frame, &writer, &desktop(), ALL_FEATURES, Some(no_probe))
            .await
            .unwrap();
        assert!(matches!(
            outgoing.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }
}

#[tokio::test]
async fn request_objects_are_closed_and_checked_before_any_probe() {
    let trusted = desktop();
    let invalid_utf8 = b"{\"method\":\"permission.status\",\"params\":{\"rows\":[{\"feature\":\"computer-use\",\"permission\":\"accessibility\xff\"}]}}";
    let trailing_document = [POSITIVE_REQUEST, b" {}"].concat();
    let cases: &[(&str, &[u8])] = &[
        ("empty body", b""),
        ("invalid UTF-8", invalid_utf8),
        ("trailing document", &trailing_document),
        ("missing method", br#"{"params":{"rows":[{"feature":"computer-use","permission":"accessibility"}]}}"#),
        ("method object", br#"{"method":{"permission.status":null},"params":{"rows":[{"feature":"computer-use","permission":"accessibility"}]}}"#),
        ("wrong method", br#"{"method":"permission.Status","params":{"rows":[{"feature":"computer-use","permission":"accessibility"}]}}"#),
        ("unknown envelope member", br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"accessibility"}]},"scope":null}"#),
        ("duplicate method", br#"{"method":"permission.status","method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"accessibility"}]}}"#),
        ("duplicate params", br#"{"method":"permission.status","params":null,"params":{"rows":[{"feature":"computer-use","permission":"accessibility"}]}}"#),
        ("positional envelope", br#"["permission.status",{"rows":[{"feature":"computer-use","permission":"accessibility"}]}]"#),
        ("missing params", br#"{"method":"permission.status"}"#),
        ("null params", br#"{"method":"permission.status","params":null}"#),
        ("unsolicited params member", br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"accessibility"}],"supported_features":["computer-use"]}}"#),
        ("duplicate rows (escaped key)", br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"accessibility"}],"ro\u0077s":[{"feature":"computer-use","permission":"accessibility"}]}}"#),
        ("positional params", br#"{"method":"permission.status","params":[[{"feature":"computer-use","permission":"accessibility"}]]}"#),
        ("missing rows", br#"{"method":"permission.status","params":{}}"#),
        ("rows object", br#"{"method":"permission.status","params":{"rows":{"feature":"computer-use","permission":"accessibility"}}}"#),
        ("empty rows", br#"{"method":"permission.status","params":{"rows":[]}}"#),
        ("positional row", br#"{"method":"permission.status","params":{"rows":[["computer-use","accessibility"]]}}"#),
        ("missing feature", br#"{"method":"permission.status","params":{"rows":[{"permission":"accessibility"}]}}"#),
        ("missing permission", br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use"}]}}"#),
        ("non-string permission", br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":false}]}}"#),
        ("unsolicited row member", br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"accessibility","relaunch_required":false}]}}"#),
        ("duplicate feature", br#"{"method":"permission.status","params":{"rows":[{"feature":"mail","feature":"computer-use","permission":"accessibility"}]}}"#),
        ("duplicate permission", br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"accessibility","permission":"accessibility"}]}}"#),
        ("duplicate pair", br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"accessibility"},{"feature":"computer-use","permission":"accessibility"}]}}"#),
        ("wrong feature for permission", br#"{"method":"permission.status","params":{"rows":[{"feature":"mail","permission":"accessibility"}]}}"#),
        ("wrong permission for feature", br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"full-disk-access"}]}}"#),
        ("permission case mismatch", br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"Accessibility"}]}}"#),
        ("unknown feature", br#"{"method":"permission.status","params":{"rows":[{"feature":"automation-mail","permission":"full-disk-access"}]}}"#),
        ("more than eight pairs", br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"accessibility"},{"feature":"computer-use","permission":"screen-recording"},{"feature":"computer-use","permission":"input-monitoring"},{"feature":"calendar","permission":"calendars"},{"feature":"reminders","permission":"reminders"},{"feature":"contacts","permission":"contacts"},{"feature":"mail","permission":"full-disk-access"},{"feature":"messages","permission":"full-disk-access"},{"feature":"computer-use","permission":"accessibility"}]}}"#),
    ];
    for (name, body) in cases {
        let reply = exchange(&request(body), &trusted, ALL_FEATURES, no_probe).await;
        assert_eq!(
            reply.body.as_slice(),
            br#"{"outcome":"invalid_request"}"#,
            "{name}"
        );
    }
}

#[tokio::test]
async fn only_the_injected_supported_subset_can_be_requested() {
    let mixed = br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"accessibility"},{"feature":"messages","permission":"full-disk-access"}]}}"#;
    for (body, supported) in [
        (POSITIVE_REQUEST, &[][..]),
        (POSITIVE_REQUEST, &["Computer-use", "contacts"][..]),
        (mixed.as_slice(), &["computer-use", "mail"][..]),
        (mixed.as_slice(), &["messages"][..]),
        (
            br#"{"method":"permission.status","params":{"rows":[{"feature":"automation-mail","permission":"full-disk-access"}]}}"#.as_slice(),
            &["automation-mail"][..],
        ),
    ] {
        let reply = exchange(&request(body), &desktop(), supported, no_probe).await;
        assert_eq!(reply.body.as_slice(), br#"{"outcome":"invalid_request"}"#);
    }
}

#[tokio::test]
async fn full_disk_access_only_never_calls_the_backend() {
    let response = exchange(
        &request(br#"{"method":"permission.status","params":{"rows":[{"feature":"messages","permission":"full-disk-access"},{"feature":"mail","permission":"full-disk-access"}]}}"#),
        &desktop(),
        &["mail", "messages"],
        no_probe,
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&response.body).unwrap(),
        json!({"result":{"rows":[
            {"feature":"messages","permission":"full-disk-access","state":"unknown"},
            {"feature":"mail","permission":"full-disk-access","state":"unknown"}
        ]}})
    );
}

#[tokio::test]
async fn malformed_probe_coverage_fails_the_whole_batch() {
    use Row::{Accessibility, MailFullDiskAccess, MessagesFullDiskAccess, ScreenRecording};

    let frame = request(br#"{"method":"permission.status","params":{"rows":[{"feature":"computer-use","permission":"accessibility"},{"feature":"computer-use","permission":"screen-recording"},{"feature":"mail","permission":"full-disk-access"},{"feature":"messages","permission":"full-disk-access"}]}}"#);
    for batch in [
        Err(()),
        Ok(vec![Accessibility]),
        Ok(vec![Accessibility, Accessibility]),
        Ok(vec![Accessibility, Row::Contacts]),
        Ok(vec![Accessibility, MailFullDiskAccess]),
        Ok(vec![Accessibility, MessagesFullDiskAccess]),
        Ok(vec![Accessibility, ScreenRecording, Row::Contacts]),
    ] {
        let response = exchange(&frame, &desktop(), ALL_FEATURES, move |rows| async move {
            assert_eq!(rows, [Accessibility, ScreenRecording]);
            batch.map(|rows| {
                rows.into_iter()
                    .map(|row| reading(row, State::Granted, Some(false)))
                    .collect()
            })
        })
        .await;
        assert_eq!(
            response.body.as_slice(),
            br#"{"outcome":"backend_unavailable"}"#
        );
    }
}

#[tokio::test]
async fn cancelled_requests_do_not_probe_or_emit_a_second_reply() {
    let frame = request(POSITIVE_REQUEST);
    let (writer, mut outgoing) = mpsc::channel(1);
    let caller = desktop();
    TerminalArbiter::scope_for_test(frame.clone(), async {
        assert!(TerminalArbiter::current()
            .unwrap()
            .stop(TerminalCause::Cancelled));
        handle(&frame, &writer, &caller, ALL_FEATURES, Some(no_probe))
            .await
            .unwrap();
    })
    .await;
    assert!(outgoing.try_recv().is_err());

    TerminalArbiter::scope_for_test(frame.clone(), async {
        let terminal = TerminalArbiter::current().unwrap();
        let (entered, pending) = tokio::sync::oneshot::channel();
        let call = handle(
            &frame,
            &writer,
            &caller,
            ALL_FEATURES,
            Some(move |rows| async move {
                assert_eq!(rows, [Row::Accessibility]);
                entered.send(()).unwrap();
                future::pending::<Result<Vec<Reading>, ()>>().await
            }),
        );
        let cancel = async {
            pending.await.unwrap();
            assert!(terminal.stop(TerminalCause::Cancelled));
        };
        let (response, ()) =
            tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(call, cancel) })
                .await
                .expect("a cancelled probe must not block the handler");
        response.unwrap();
    })
    .await;
    assert!(outgoing.try_recv().is_err());

    TerminalArbiter::scope_for_test(frame.clone(), async {
        handle(
            &frame,
            &writer,
            &caller,
            ALL_FEATURES,
            Some(|rows| async move {
                assert_eq!(rows, [Row::Accessibility]);
                assert!(TerminalArbiter::current()
                    .unwrap()
                    .stop(TerminalCause::Cancelled));
                Ok(vec![reading(
                    Row::Accessibility,
                    State::Granted,
                    Some(false),
                )])
            }),
        )
        .await
        .unwrap();
    })
    .await;
    assert!(outgoing.try_recv().is_err());
}
