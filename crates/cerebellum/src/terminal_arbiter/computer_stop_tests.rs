use super::*;
use crate::{computer, handle_frame, route_limits, PROTOCOL_VERSION};

fn frame(ty: FrameType, corr: u64, body: Vec<u8>) -> Frame {
    Frame::build_with_version(PROTOCOL_VERSION, ty, control_flags(), 1, 1, corr, body).unwrap()
}

#[tokio::test(start_paused = true)]
async fn computer_stop_replies_match_their_frozen_schemas() {
    use computer::platform::vocabulary::validate_capability_result;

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
    let mut failures = Vec::new();
    for (action, arguments) in cases {
        let capability = format!("computer.{action}");
        for flat in [false, true] {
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
            for (cause, dispatched) in [
                (TerminalCause::Cancelled, false),
                (TerminalCause::Deadline, false),
                (TerminalCause::Cancelled, true),
                (TerminalCause::Deadline, true),
            ] {
                // Inventory and predicate polling don't dispatch a mutation.
                if dispatched && matches!(action, "list_apps" | "wait") {
                    continue;
                }
                let reply = stop_computer_call(request.clone(), cause, dispatched).await;
                let body: Value = serde_json::from_slice(&reply.body).unwrap();
                let case = format!(
                    "{name} ({capability}), {}, dispatched={dispatched}",
                    cause.name()
                );
                if action == "list_apps" && matches!(cause, TerminalCause::Cancelled) {
                    if reply.header.ty != FrameType::Error || body["code"] != "cancelled" {
                        failures.push(format!(
                            "{case}: expected a cancelled route error, got {body}"
                        ));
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
                } else if action == "wait" {
                    assert_eq!(body["attempts"], 0, "{case}: {body}");
                } else if matches!(action, "type" | "keys") {
                    assert_eq!(body["posts_returned"], 0, "{case}: {body}");
                    assert_eq!(body["effect_status"], "not_dispatched", "{case}: {body}");
                }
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
    for (action, expected) in [
        ("read_state", "computer_result_schema_violation"),
        ("list_apps", "cancelled"),
    ] {
        let planes = crate::tests::management_bound_planes(1, 1);
        let request = frame(
            FrameType::Request,
            1,
            serde_json::to_vec(
                &json!({"name":flat_tools::COMPUTER_USE, "arguments":{"action":action}}),
            )
            .unwrap(),
        );
        let cancellation = planes.cancellations.register(request_id(&request));
        let cancel = cancellation.handle.clone();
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
                frame(
                    FrameType::Response,
                    1,
                    br#"{"outcome":"cancelled","attempts":0}"#.to_vec(),
                ),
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
                terminal,
                end,
                end
            ),
            async {
                started.await.unwrap();
                cancel.cancel();
            },
        );
        let reply = rx.recv().await.unwrap();
        let body: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(reply.header.ty, FrameType::Error, "{action}: {body}");
        assert_eq!(body["code"], expected, "{action}: {body}");
    }
}
