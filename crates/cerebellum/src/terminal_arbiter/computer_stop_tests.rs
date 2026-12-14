use super::*;
use crate::{computer, handle_frame, route_limits, PROTOCOL_VERSION};

fn frame(ty: FrameType, corr: u64, body: Vec<u8>) -> Frame {
    Frame::build_with_version(PROTOCOL_VERSION, ty, control_flags(), 1, 1, corr, body).unwrap()
}

fn computer_requests() -> impl Iterator<Item = (&'static str, bool, Frame)> {
    let cases = [
        ("open_app", json!({"target":"Editor"})),
        ("read_state", json!({"target":"Editor"})),
        ("press_element", json!({"element_id":"element"})),
        ("press_point", json!({"image_id":"image", "x":1, "y":2})),
        (
            "write_text",
            json!({"element_id":"element", "text":"test", "write_mode":"replace_value"}),
        ),
        ("type", json!({"target":"Editor", "text":"test"})),
        ("keys", json!({"target":"Editor", "keys":["return"]})),
        (
            "takeover_move",
            json!({"image_id":"image", "to":{"x":1,"y":2}}),
        ),
        ("takeover_click", json!({"image_id":"image", "x":1, "y":2})),
        (
            "takeover_drag",
            json!({"image_id":"image", "from":{"x":1,"y":2}, "to":{"x":3,"y":4}}),
        ),
        (
            "takeover_scroll",
            json!({"target":"Editor", "axis":"vertical", "amount_lines":1}),
        ),
        (
            "wait",
            json!({"app":"Editor", "predicate":"element_present Identifier=save", "timeout_ms":1000}),
        ),
        ("list_apps", json!({})),
    ];
    cases.into_iter().flat_map(|(action, arguments)| {
        let capability = format!("computer.{action}");
        [false, true].map(|flat| {
            let mut arguments = arguments.clone();
            let name = if flat {
                arguments["action"] = json!(action);
                flat_tools::COMPUTER_USE
            } else {
                &capability
            };
            let request = frame(
                FrameType::Request,
                1,
                serde_json::to_vec(&json!({"name":name, "arguments":arguments})).unwrap(),
            );
            (action, flat, request)
        })
    })
}

#[tokio::test(start_paused = true)]
async fn computer_stop_replies_match_their_frozen_schemas() {
    use computer::platform::vocabulary::validate_capability_result;

    let mut failures = Vec::new();
    for (action, flat, request) in computer_requests() {
        let capability = format!("computer.{action}");
        for (cause, dispatched) in [
            (TerminalCause::Cancelled, false),
            (TerminalCause::Deadline, false),
            (TerminalCause::Draining, false),
            (TerminalCause::Cancelled, true),
            (TerminalCause::Deadline, true),
            (TerminalCause::Draining, true),
        ] {
            // Inventory and predicate polling don't dispatch a mutation.
            if dispatched && matches!(action, "list_apps" | "wait") {
                continue;
            }
            let reply = stop_computer_call(request.clone(), cause, dispatched).await;
            let body: Value = serde_json::from_slice(&reply.body).unwrap();
            let case = format!(
                "{capability}, flat={flat}, {}, dispatched={dispatched}",
                cause.name()
            );
            if action == "list_apps" && matches!(cause, TerminalCause::Cancelled) {
                if reply.header.ty != FrameType::Error || body["code"] != cause.name() {
                    failures.push(format!("{case}: expected a route error, got {body}"));
                }
                continue;
            }
            let outcome = if dispatched {
                "dispatch_outcome_unknown"
            } else {
                cause.name()
            };
            assert_eq!(body["outcome"], outcome, "{case}: {body}");
            assert_eq!(reply.header.ty, FrameType::Response, "{case}: {body}");
            if let Err(error) = validate_capability_result(&capability, &body) {
                failures.push(format!("{case}: {error}"));
                continue;
            }
            if dispatched {
                assert_eq!(body["detail"]["reason"], cause.name(), "{case}: {body}");
                assert_eq!(body["detail"]["dispatched"], true, "{case}: {body}");
            } else if matches!(cause, TerminalCause::Deadline) || action == "open_app" {
                assert_eq!(body["detail"]["dispatched"], false, "{case}: {body}");
            } else if action == "list_apps" {
                assert_eq!(body, json!({"outcome":"module_draining"}), "{case}");
            } else if action == "wait" {
                assert_eq!(body["attempts"], 0, "{case}: {body}");
            } else if matches!(action, "type" | "keys") {
                assert_eq!(body["posts_returned"], 0, "{case}: {body}");
                assert_eq!(body["effect_status"], "not_dispatched", "{case}: {body}");
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

async fn stop_computer_call(request: Frame, cause: TerminalCause, dispatched: bool) -> Frame {
    let mut planes = crate::tests::management_bound_planes(2, 1);
    planes.routes.insert(
        1,
        1,
        crate::AcceptedBindFacts::from_bind(
            &crate::tests::bind_identity_for_test(),
            None,
            None,
            None,
            &subc_protocol::RouteTarget::ToolProvider {
                module_id: "cerebellum".into(),
            },
        ),
    );
    let (ready, started) = tokio::sync::oneshot::channel();
    let (finish, ended) = tokio::sync::oneshot::channel();
    let input = std::sync::Mutex::new(Some((ready, ended)));
    planes.route_test_handler = Some(Arc::new(move || {
        let (ready, ended) = input.lock().unwrap().take().unwrap();
        Box::pin(async move {
            let terminal = TerminalArbiter::current().unwrap();
            terminal.set_step(if dispatched {
                CallStep::Dispatch
            } else {
                CallStep::Preflight
            });
            if dispatched {
                assert!(terminal.gate.begin_mutation());
            }
            ready.send(()).unwrap();
            ended.await.unwrap();
            assert!(!terminal.gate.begin_mutation());
        })
    }));
    let (envelope_ms, _) = route_limits(&request, &planes);
    let (tx, mut rx) = mpsc::channel(8);
    handle_frame(request, &tx, &planes).await.unwrap();
    started.await.unwrap();
    match cause {
        TerminalCause::Cancelled => {
            handle_frame(frame(FrameType::Cancel, 1, Vec::new()), &tx, &planes)
                .await
                .unwrap();
        }
        TerminalCause::Deadline => tokio::time::advance(Duration::from_millis(envelope_ms)).await,
        TerminalCause::Draining => {
            let draining = Frame::build_with_version(
                PROTOCOL_VERSION,
                FrameType::Push,
                control_flags(),
                0,
                0,
                0,
                br#"{"op":"module.draining","reason":"restart","deadline_ms":123}"#.to_vec(),
            )
            .unwrap();
            handle_frame(draining, &tx, &planes).await.unwrap();
        }
        _ => unreachable!(),
    }
    let reply = tokio::time::timeout(crate::test_support::HANG_GUARD, rx.recv())
        .await
        .expect("a stopped call must reply")
        .unwrap();
    finish.send(()).unwrap();
    while planes.health.detached_workers() != 0 {
        tokio::task::yield_now().await;
    }
    assert!(rx.try_recv().is_err(), "one terminal reply");
    reply
}

#[tokio::test(start_paused = true)]
async fn computer_stop_checks_a_cooperative_worker_reply_before_forwarding() {
    use computer::platform::vocabulary::validate_capability_result;

    let mut failures = Vec::new();
    for (action, flat, request) in computer_requests() {
        for cause in [
            TerminalCause::Cancelled,
            TerminalCause::Draining,
            TerminalCause::RouteClosed,
        ] {
            let invalid = if matches!(cause, TerminalCause::RouteClosed) {
                // This reply matches the stop without using the literal outcome that egress suppresses.
                json!({"outcome":"authorization_denied", "detail":{"decision":cause.name()}, "invalid_test_field":true})
            } else {
                json!({"outcome":cause.name(), "invalid_test_field":true})
            };
            let capability = format!("computer.{action}");
            assert!(validate_capability_result(&capability, &invalid).is_err());
            let expected = if action == "list_apps" && matches!(cause, TerminalCause::Cancelled) {
                // The arbiter keeps this route Error instead of adopting the worker response.
                cause.name()
            } else {
                "computer_result_schema_violation"
            };
            let reply = cooperative_stop_reply(request.clone(), cause, invalid)
                .await
                .expect("a cooperative refusal is forwarded");
            let body: Value = serde_json::from_slice(&reply.body).unwrap();
            if reply.header.ty != FrameType::Error || body["code"] != expected {
                failures.push(format!(
                    "{capability}, flat={flat}, {}: expected Error {expected}, got {:?} {body}",
                    cause.name(),
                    reply.header.ty
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test(start_paused = true)]
async fn computer_stop_does_not_send_literal_route_closed() {
    for (action, _, request) in computer_requests() {
        if action == "list_apps" {
            // This body would become a schema violation if checked instead of suppressed.
            let body = json!({"outcome":"route_closed", "attempts":0});
            let reply = cooperative_stop_reply(request, TerminalCause::RouteClosed, body).await;
            assert!(reply.is_none());
        }
    }
}

async fn cooperative_stop_reply(
    request: Frame,
    cause: TerminalCause,
    body: Value,
) -> Option<Frame> {
    let planes = crate::tests::management_bound_planes(1, 1);
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let planes = {
        use crate::computer_capability::{
            computer_audit, ComputerPlane, NativeComputerPlatformDriver,
        };

        let mut planes = planes;
        let audit = computer_audit(crate::JournalPersistence::Isolated).unwrap();
        // This plane ordinarily records malformed replies without withholding
        // them. The test injects a worker reply without calling the driver.
        planes.computer = Ok(Arc::new(ComputerPlane::with_synthetic_driver(
            audit,
            NativeComputerPlatformDriver::default,
        )));
        planes
    };
    let cancellation = planes.cancellations.register(request_id(&request));
    let guard = Arc::new(planes.health.enter_request());
    let terminal = Arc::new(TerminalArbiter::new(request));
    let (proxy, outgoing) = mpsc::channel(8);
    let (tx, mut rx) = mpsc::channel(8);
    let (ready, started) = tokio::sync::oneshot::channel();
    let worker = async move {
        let stop = TerminalArbiter::current().unwrap().watch_reply();
        ready.send(()).unwrap();
        assert!(stop.await.unwrap());
        send(
            &proxy,
            frame(FrameType::Response, 1, serde_json::to_vec(&body).unwrap()),
        )
        .await
    };
    let end = tokio::time::Instant::now() + crate::test_support::HANG_GUARD;
    tokio::join!(
        run_arbitrated_route(
            worker,
            outgoing,
            tx,
            planes,
            cancellation,
            guard,
            terminal.clone(),
            end,
            end
        ),
        async {
            started.await.unwrap();
            assert!(terminal.stop(cause));
        },
    );
    rx.recv().await
}
