use super::*;
use crate::for_tests::held_browser::{bind_head, exchange, request, run_bind, run_stamp};
use cerebellum_core::{refusal_text, reply_notes::RESULT_BIND};
use cortexkit_role_tool_provider::{result, TOOL_RESULT_V1_CAPABILITY};

#[cfg(target_os = "macos")]
const LANDED: &str = "Jumper came to the front while this action ran.";
#[cfg(target_os = "macos")]
const RETURNED: &str = "The person's app is in front again.";

#[derive(Clone, Copy)]
enum Late {
    None,
    #[cfg(target_os = "macos")]
    Background,
    Release,
    RestoreFailed,
}

async fn reply(program: bool, negotiated: bool, outcome: &str, late: Late) -> (Value, bool) {
    let planes = crate::isolated_test_planes(&Arc::new(crate::HealthState::new()));
    let frame = request(
        if program { 9 } else { 8 },
        3,
        json!({"name":"computer_use", "arguments":{"action":"keys", "keys":["Tab"]}}),
    );
    if program {
        bind_head(&planes).await;
        let bound = exchange(
            &planes,
            0,
            2,
            serde_json::to_value(run_bind(run_stamp())).unwrap(),
        )
        .await;
        assert_eq!(bound.header.ty, FrameType::Response);
    } else {
        crate::install_test_bind(&planes.routes, &frame);
    }
    let address = request_id(&frame);
    let mut facts = planes.routes.get(address.0, address.1).unwrap();
    assert_eq!(facts.codemode_head.is_some(), program);
    facts.consumer_capabilities = if negotiated {
        vec![TOOL_RESULT_V1_CAPABILITY.into()]
    } else {
        vec![]
    };
    planes.routes.insert(address.0, address.1, facts.clone());
    let terminal = Arc::new(TerminalArbiter::new(frame.clone()));
    let cancellation = planes.cancellations.register(address);
    cancellation.bind_call(&terminal);
    let guard = Arc::new(planes.health.enter_request());
    let (writer, mut replies) = mpsc::channel(8);
    let (proxy, outgoing) = mpsc::channel(8);
    let (before, encoded) = tokio::sync::oneshot::channel();
    let body = if outcome == "completed" {
        json!({"outcome":outcome, "state_text":"Original application state."})
    } else {
        json!({"outcome":outcome})
    };
    let worker = RESULT_BIND.scope(
        Some(("computer_use".into(), facts)),
        crate::codemode::CALL_DETAIL.scope(
            std::cell::RefCell::new(program.then(|| json!({"step":"dispatch"}))),
            async move {
                assert_eq!(crate::codemode::active(), program);
                let terminal = TerminalArbiter::current().unwrap();
                match late {
                    Late::None => {}
                    #[cfg(target_os = "macos")]
                    Late::Background => {
                        use crate::computer_capability::call::DesktopCall;
                        terminal.observe_background_front(Box::new(|body| {
                            let prefix = body["state_text"]
                                .as_str()
                                .map_or_else(String::new, |original| format!("{original}\n"));
                            body["state_text"] = json!(format!("{prefix}{LANDED}\n{RETURNED}\n"));
                        }));
                    }
                    Late::Release => {
                        terminal.set_release(async { HeldState::Released });
                        terminal.report_stopped_typing(2);
                    }
                    Late::RestoreFailed => {
                        let screen = screen(false);
                        let cell = terminal
                            .register_restore(obligation(&screen, &Arc::default()))
                            .unwrap();
                        assert!(cell.begin_front_attempt(0));
                        cell.front_confirmed();
                        cell.front_attempt_returned();
                        let decision = FakeClock::frozen().run(|| cell.decide());
                        assert!(matches!(decision.restore, RestoreStatus::Failed { .. }));
                    }
                }
                let frame = crate::tool_response_frame(
                    frame.header.ver,
                    address.0,
                    address.1,
                    address.2,
                    body,
                )?;
                before.send(frame.body.clone()).unwrap();
                crate::send(&proxy, frame).await
            },
        ),
    );
    let end = tokio::time::Instant::now() + crate::test_support::HANG_GUARD;
    #[cfg(target_os = "macos")]
    let answered =
        crate::computer_capability::call::DesktopCall::background_watch_answered(terminal.as_ref());
    run_arbitrated_route(
        worker,
        outgoing,
        writer,
        planes,
        cancellation,
        guard,
        terminal,
        end,
        end,
    )
    .await;
    let frame = replies.try_recv().unwrap();
    #[cfg(target_os = "macos")]
    assert!(answered.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(frame.header.ty, FrameType::Response);
    let unchanged = encoded.await.unwrap() == frame.body;
    let body = serde_json::from_slice(&frame.body).unwrap();
    if negotiated {
        let typed: result::ToolResult = serde_json::from_slice(&frame.body).unwrap();
        result::validate(&typed).unwrap();
    }
    (body, unchanged)
}

fn text(body: &Value) -> String {
    body["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn late_background_landing_reaches_success_unknown_and_refused_replies() {
    for program in [false, true] {
        for outcome in ["completed", "dispatch_outcome_unknown", "blocked_menu_item"] {
            let (body, _) = reply(program, true, outcome, Late::Background).await;
            let prefix = if outcome == "completed" {
                "Original application state.\n"
            } else {
                ""
            };
            let expected = format!("{prefix}{LANDED}\n{RETURNED}\n");
            assert_eq!(body["structuredContent"]["outcome"], outcome);
            assert_eq!(body["structuredContent"]["state_text"], expected);
            assert!(text(&body).contains(&expected));
            assert!(body.get("state_text").is_none());
            if outcome == "blocked_menu_item" {
                assert_eq!(body["errorCode"], outcome);
                assert_eq!(
                    body["refused"],
                    json!(result::RefusedReply::new(result::RefusedBy::Policy))
                );
            }
        }
    }
    let (plain, _) = reply(false, false, "completed", Late::Background).await;
    assert_eq!(
        plain["state_text"],
        format!("Original application state.\n{LANDED}\n{RETURNED}\n")
    );
    assert!(plain.get("content").is_none());
}

#[tokio::test]
async fn late_held_input_release_updates_the_worker_unknown_reply() {
    for program in [false, true] {
        let (body, _) = reply(program, true, "dispatch_outcome_unknown", Late::Release).await;
        assert_eq!(
            body["structuredContent"]["detail"]["held_state"],
            "released"
        );
        assert_eq!(body["errorCode"], "dispatch_outcome_unknown");
        assert!(text(&body).contains("Every key it was holding was released."));
    }
}

#[tokio::test]
async fn late_restore_failure_replaces_the_worker_outcome_and_error_class() {
    for program in [false, true] {
        for (outcome, said) in [
            ("completed", None),
            ("blocked_menu_item", Some("")),
            (
                "dispatch_outcome_unknown",
                Some(refusal_text::UNKNOWN_EFFECT),
            ),
        ] {
            let (body, _) = reply(program, true, outcome, Late::RestoreFailed).await;
            // What the action itself did stays readable beside the restore.
            assert_eq!(
                body["structuredContent"]["detail"]["reason"].as_str(),
                said.map(|_| outcome)
            );
            assert!(said.is_none_or(|said| text(&body).contains(said)), "{body}");
            assert_eq!(said.is_some(), outcome != "completed");
            assert_eq!(body["structuredContent"]["fronting"]["restore"], "failed");
            assert_eq!(body["structuredContent"]["outcome"], "restore_failed");
            assert_eq!(body["errorCode"], "restore_failed");
            assert_eq!(body["isError"], true);
            assert!(body.get("refused").is_none());
            let remedy = body["structuredContent"]["remedy"].as_str().unwrap();
            assert!(!remedy.is_empty());
            assert!(text(&body)
                .to_ascii_lowercase()
                .contains(&remedy.to_ascii_lowercase()));
        }
    }
}

#[tokio::test]
async fn late_reply_processing_without_a_change_preserves_wire_bytes() {
    for (program, negotiated) in [(false, false), (false, true), (true, true)] {
        let (_, unchanged) = reply(program, negotiated, "completed", Late::None).await;
        assert!(unchanged);
    }
}
