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
                assert_eq!(body, json!({"outcome":cause.name()}), "{case}");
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

#[tokio::test(start_paused = true)]
async fn cancelled_list_apps_answers_like_cancelled_read_state() {
    let mut replies = Vec::new();
    for (action, flat, request) in computer_requests() {
        if flat && matches!(action, "read_state" | "list_apps") {
            let reply = stop_computer_call(request, TerminalCause::Cancelled, false).await;
            assert_eq!(reply.header.ty, FrameType::Response, "{action}: {reply:?}");
            let body: Value = serde_json::from_slice(&reply.body).unwrap();
            assert_eq!(body["outcome"], "cancelled", "{action}: {body}");
            replies.push(crate::tool_result::encode(body).unwrap());
        }
    }
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0], replies[1]);
}

fn bound_planes() -> Planes {
    let planes = crate::tests::management_bound_planes(2, 1);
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
    planes
}

/// Stop the call with correlation 1 the way `cause` really arrives.
async fn stop_first_call(
    cause: TerminalCause,
    envelope_ms: u64,
    tx: &mpsc::Sender<Frame>,
    planes: &Planes,
) {
    let stop = match cause {
        TerminalCause::Cancelled => frame(FrameType::Cancel, 1, Vec::new()),
        TerminalCause::RouteClosed => frame(FrameType::Goodbye, 0, Vec::new()),
        TerminalCause::Deadline => {
            return tokio::time::advance(Duration::from_millis(envelope_ms)).await
        }
        TerminalCause::Draining => Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::Push,
            control_flags(),
            0,
            0,
            0,
            br#"{"op":"module.draining","reason":"restart","deadline_ms":123}"#.to_vec(),
        )
        .unwrap(),
    };
    handle_frame(stop, tx, planes).await.unwrap();
}

async fn stop_computer_call(request: Frame, cause: TerminalCause, dispatched: bool) -> Frame {
    let mut planes = bound_planes();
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
    stop_first_call(cause, envelope_ms, &tx, &planes).await;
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
            let expected = "computer_result_schema_violation";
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
        use crate::computer_capability::{ComputerPlane, NativeComputerPlatformDriver};

        let mut planes = planes;
        // This plane ordinarily records malformed replies without withholding
        // them. The test injects a worker reply without calling the driver.
        planes.computer = Ok(Arc::new(ComputerPlane::with_synthetic_driver(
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

/// How a worker that has sent key events behaves once its call is stopped.
#[derive(Clone, Copy)]
enum StoppedWorker {
    /// Reports how many posts returned, then settles its held-input release.
    Reports(u64, HeldState),
    /// Settles its held-input release without a report.
    Silent(HeldState),
    /// Reports only after the release window of its call has ended.
    Late(u64),
    /// Never comes back while the call is being answered.
    Blocked,
}

/// Two calls run at once on one route; the first is stopped, and its reply is
/// returned with the time from the stop to the reply. The second worker has
/// already reported 99 posts to its own call by then.
async fn stopped_input_reply(
    action: &'static str,
    cause: TerminalCause,
    worker: StoppedWorker,
) -> (Value, Duration) {
    let request = |corr| {
        let arguments = match action {
            "type" => json!({"target":"Editor", "text":"test"}),
            "keys" => json!({"target":"Editor", "keys":["return"]}),
            _ => json!({"image_id":"image", "x":1, "y":2}),
        };
        let name = format!("computer.{action}");
        frame(
            FrameType::Request,
            corr,
            serde_json::to_vec(&json!({"name":name, "arguments":arguments})).unwrap(),
        )
    };
    let mut planes = bound_planes();
    let (ready, mut started) = mpsc::channel(2);
    let end = Arc::new(tokio::sync::Semaphore::new(0));
    let ended = end.clone();
    planes.route_test_handler = Some(Arc::new(move || {
        let ready = ready.clone();
        let ended = ended.clone();
        Box::pin(async move {
            let terminal = TerminalArbiter::current().unwrap();
            let first = request_id(&terminal.request).2 == 1;
            terminal.set_step(CallStep::Dispatch);
            let (settle, settled) = tokio::sync::oneshot::channel();
            terminal.set_release(async move { settled.await.unwrap_or(HeldState::Unknown) });
            assert!(terminal.gate.begin_mutation());
            let stopped = terminal.watch_reply();
            if !first {
                terminal.report_stopped_typing(99);
                ready.send(()).await.unwrap();
                let _ended = ended.acquire().await.unwrap();
                return;
            }
            ready.send(()).await.unwrap();
            // The real worker posts, reports and settles on a thread of its
            // own. Do the same here: once a stop has chosen the reply, the
            // arbiter waits for the release without running the call's task.
            let settling = tokio::spawn(async move {
                assert!(stopped.await.unwrap(), "a stop chose the reply");
                assert!(terminal.gate.stopped());
                let held = match worker {
                    StoppedWorker::Reports(posts, held) => {
                        terminal.report_stopped_typing(posts);
                        held
                    }
                    StoppedWorker::Silent(held) => held,
                    StoppedWorker::Late(posts) => {
                        tokio::time::sleep(Duration::from_millis(budgets::RELEASE_BUDGET_MS + 1))
                            .await;
                        terminal.report_stopped_typing(posts);
                        HeldState::NoneHeld
                    }
                    StoppedWorker::Blocked => {
                        let _ended = ended.acquire().await.unwrap();
                        HeldState::NoneHeld
                    }
                };
                let _ = settle.send(held);
                assert!(!terminal.gate.begin_mutation(), "the gate stays closed");
            });
            settling.await.unwrap();
        })
    }));
    let (envelope_ms, _) = route_limits(&request(1), &planes);
    let (tx, mut rx) = mpsc::channel(8);
    handle_frame(request(2), &tx, &planes).await.unwrap();
    handle_frame(request(1), &tx, &planes).await.unwrap();
    for _ in 0..2 {
        started.recv().await.unwrap();
    }
    stop_first_call(cause, envelope_ms, &tx, &planes).await;
    let stopped_at = tokio::time::Instant::now();
    // Every cause but a Cancel also stops the second call, whose worker never
    // settles, so the first call's reply is picked out by its correlation.
    let reply = loop {
        let reply = tokio::time::timeout(crate::test_support::HANG_GUARD, rx.recv())
            .await
            .expect("a stopped call must reply")
            .unwrap();
        if reply.header.corr == 1 {
            break reply;
        }
    };
    let waited = stopped_at.elapsed();
    end.add_permits(2);
    assert_eq!(reply.header.ty, FrameType::Response);
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    computer::platform::vocabulary::validate_capability_result(
        &format!("computer.{action}"),
        &body,
    )
    .unwrap_or_else(|error| panic!("{body}: {error}"));
    assert_eq!(body["outcome"], "dispatch_outcome_unknown", "{body}");
    assert_eq!(body["effect_status"], "effect_indeterminate", "{body}");
    assert_eq!(body["detail"]["reason"], cause.name(), "{body}");
    assert_eq!(body["detail"]["dispatched"], true, "{body}");
    (body, waited)
}

const ORDINARY_REMEDY: &str = "read the state before retrying";

#[tokio::test(start_paused = true)]
async fn a_typing_worker_that_settles_says_how_many_events_it_sent_for_every_stop() {
    for cause in [
        TerminalCause::Cancelled,
        TerminalCause::RouteClosed,
        TerminalCause::Draining,
        TerminalCause::Deadline,
    ] {
        let (body, waited) = stopped_input_reply(
            "type",
            cause,
            StoppedWorker::Reports(14, HeldState::NoneHeld),
        )
        .await;
        assert_eq!(
            body["remedy"],
            "The typing was stopped after 14 key events were sent, counting presses and \
             releases, not characters. No key is still held. The app may have received some of \
             them. Read the app before you type again.",
            "{}",
            cause.name()
        );
        assert_eq!(body["detail"]["held_state"], "none_held", "{body}");
        assert_eq!(waited, Duration::ZERO, "{}", cause.name());
    }
}

#[tokio::test(start_paused = true)]
async fn a_stopped_key_call_reports_released_and_possibly_held_keys() {
    let released = StoppedWorker::Reports(1, HeldState::Released);
    let (body, _) = stopped_input_reply("keys", TerminalCause::Cancelled, released).await;
    assert_eq!(
        body["remedy"],
        "The key input was stopped after 1 key event was sent, counting presses and releases, \
         not characters. Every key it was holding was released. The app may have received it. \
         Read the app before you send keys again."
    );
    assert_eq!(body["detail"]["held_state"], "released", "{body}");

    let held = StoppedWorker::Reports(3, HeldState::Unknown);
    let (body, _) = stopped_input_reply("keys", TerminalCause::Cancelled, held).await;
    let remedy = body["remedy"].as_str().unwrap();
    assert!(remedy.contains("after 3 key events were sent"), "{remedy}");
    assert!(
        remedy
            .contains("A key may still be held down, because its release could not be confirmed."),
        "{remedy}"
    );
    assert!(!remedy.contains("No key is still held"), "{remedy}");
    assert_eq!(body["detail"]["held_state"], "unknown", "{body}");

    let unsent = StoppedWorker::Reports(0, HeldState::NoneHeld);
    let (body, _) = stopped_input_reply("keys", TerminalCause::Cancelled, unsent).await;
    assert_eq!(
        body["remedy"],
        "The key input was stopped before any key event was sent. No key is still held. Read \
         the app before you send keys again."
    );
}

#[tokio::test(start_paused = true)]
async fn a_stopped_call_without_a_timely_report_keeps_its_reply_and_its_time() {
    let window = Duration::from_millis(budgets::RELEASE_BUDGET_MS);
    for (action, worker, held, expected_wait) in [
        ("type", StoppedWorker::Blocked, "unknown", window),
        ("type", StoppedWorker::Late(14), "unknown", window),
        // The second call's worker reported 99 posts; they are not this call's.
        (
            "type",
            StoppedWorker::Silent(HeldState::Released),
            "released",
            Duration::ZERO,
        ),
        // Takeover input is reported as before, whatever its worker says.
        (
            "takeover_click",
            StoppedWorker::Reports(14, HeldState::Released),
            "released",
            Duration::ZERO,
        ),
    ] {
        let (body, waited) = stopped_input_reply(action, TerminalCause::Cancelled, worker).await;
        assert_eq!(body["remedy"], ORDINARY_REMEDY, "{action}: {body}");
        assert_eq!(body["detail"]["held_state"], held, "{action}: {body}");
        assert_eq!(waited, expected_wait, "{action}: {body}");
    }
}
