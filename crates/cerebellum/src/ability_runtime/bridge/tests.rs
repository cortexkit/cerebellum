use super::*;
use crate::{
    control_flags, terminal_arbiter::run_arbitrated_route, Frame, FrameType, TerminalArbiter,
};
use serde_json::json;

mod windows_launch;
pub(super) use windows_launch::FAKE_WINDOWS_LAUNCH;

fn sandbox(handler: Handler) -> JoinHandle<Outcome> {
    tokio::task::spawn_blocking(move || {
        Module::load(crate::ability_runtime::test_guest::STORE_GUEST)
            .unwrap()
            .invoke(
                "echo",
                b"{}",
                std::time::Instant::now() + Duration::from_secs(5),
                &Cancel::new(),
                &handler,
            )
    })
}

#[tokio::test]
async fn plane_refusals_and_route_errors_resume_the_guest() {
    use crate::ability_runtime::{tests::guard, SeamOutcome};

    for (outcome, vocabulary, code, message) in [
        (
            SeamOutcome::Reply {
                value: json!({"outcome":"not_started","remedy":"Try again after reading state."}),
                plane: None,
            },
            Vocabulary::Browser,
            "not_started",
            "Try again after reading state.",
        ),
        (
            SeamOutcome::error("tool_disabled", "The tool is not served here."),
            Vocabulary::Browser,
            "tool_disabled",
            "The tool is not served here.",
        ),
        (
            SeamOutcome::Reply {
                value: json!({"outcome":"secure_field_refused"}),
                plane: None,
            },
            Vocabulary::Computer("computer.write_text"),
            "secure_field_refused",
            "secure_field_refused",
        ),
        (
            SeamOutcome::Reply {
                value: json!({"outcome":"chord_blocked","reason":"session_ending"}),
                plane: None,
            },
            Vocabulary::Computer("computer.keys"),
            "chord_blocked",
            "session_ending",
        ),
    ] {
        let (sender, mut requests) = mpsc::unbounded_channel();
        let sandbox = sandbox(Handler(sender));
        let request = requests.recv().await.unwrap();
        assert!(complete_slot(
            &guard(),
            request.slot,
            packaged::seam(outcome, vocabulary, "app")
        )
        .is_none());
        let outcome = sandbox.await.unwrap();
        assert_eq!(outcome.host_calls, 1);
        let bytes = outcome
            .result
            .expect("the guest must resume to return the error envelope");
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"error":{"code":code,"message":message}})
        );
    }
}

#[tokio::test]
async fn a_closed_async_receiver_aborts_instead_of_dropping_the_slot() {
    let (sender, requests) = mpsc::unbounded_channel();
    drop(requests);
    let outcome = sandbox(Handler(sender)).await.unwrap();
    assert_eq!(outcome.host_calls, 1);
    assert_eq!(
        outcome.result.unwrap_err(),
        InvokeError::Aborted {
            code: "ability_suppressed".into()
        }
    );
}

#[tokio::test]
async fn app_consent_pending_counts_only_earlier_dispatched_acting_blocks() {
    use crate::ability_runtime::{test_guest::scripted, tests::guard};

    for (prior_action, expected_calls) in [(false, 1), (true, 3)] {
        let keys = json!({"action":"keys","target":"Fixture","keys":["a"]});
        let mut blocks = Vec::new();
        if prior_action {
            blocks.push((
                "computer",
                json!({"action":"read_state","target":"Fixture"}),
            ));
            blocks.push(("computer", keys.clone()));
        }
        blocks.push(("computer", keys));
        let (sender, mut requests) = mpsc::unbounded_channel();
        let sandbox = tokio::task::spawn_blocking(move || {
            Module::load(&scripted(&blocks)).unwrap().invoke(
                "echo",
                b"{}",
                std::time::Instant::now() + Duration::from_secs(5),
                &Cancel::new(),
                &Handler(sender),
            )
        });
        let guard = guard();
        let mut progress = Progress::default();
        let mut ending = None;
        for index in 1..=expected_calls {
            let request = requests.recv().await.unwrap();
            let args = serde_json::from_slice(&request.bytes).unwrap();
            assert!(matches!(request.kind, CallKind::Computer));
            let waiting_for_consent = index == expected_calls;
            let acting = request::acting(Kind::Computer, &args, true).unwrap();
            let outcome = if waiting_for_consent {
                json!({"outcome":"consent_pending","ask_id":"app-card"})
            } else {
                json!({"outcome":"completed"})
            };
            let mut job = Pending {
                slot: Some(request.slot),
                task: tokio::spawn(async move {
                    let mut reply = BlockReply::answer(packaged::seam(
                        SeamOutcome::Reply {
                            value: outcome,
                            plane: None,
                        },
                        Vocabulary::Computer(if acting {
                            "computer.keys"
                        } else {
                            "computer.read_state"
                        }),
                        "app",
                    ));
                    reply.dispatched = !waiting_for_consent;
                    reply
                }),
                acting,
                commit: Arc::default(),
            };
            let reply = (&mut job.task).await.unwrap();
            job.record_result(None, &mut progress, &reply);
            ending = complete_slot(&guard, job.slot.take().unwrap(), reply.answer);
            assert_eq!(ending.is_some(), waiting_for_consent, "{ending:?}");
        }
        let outcome = sandbox.await.unwrap();
        progress.host_calls = outcome.host_calls;
        let Failure::Reply(mut reply) =
            packaged::failed(outcome.result.unwrap_err(), ending, &guard)
        else {
            panic!("expected a terminal consent reply");
        };
        progress.annotate_failure(&mut reply);
        assert_eq!(reply["outcome"], "consent_pending");
        assert_eq!(reply["ask_id"], "app-card");
        assert_eq!(
            reply["ability_progress"],
            json!({"host_calls":expected_calls,"acted":prior_action})
        );
        assert_eq!(
            reply["remedy"].as_str(),
            prior_action
                .then_some("Earlier steps may already have run; check before calling again.")
        );
    }
}

#[derive(Clone, Copy)]
enum End {
    DeadlineAfterCommit,
    DeadlineBeforeMutation,
    Stalled,
    CancelAfterCommit,
}

async fn arbiter(end: End) -> Value {
    let request = (7, 1, 25);
    let planes = crate::tests::management_bound_planes(request.0, request.1);
    let (writer, mut outgoing) = mpsc::channel(8);
    let (proxy, worker_rx) = mpsc::channel(8);
    let frame = Frame::build(
        FrameType::Request,
        control_flags(),
        request.0,
        request.1,
        request.2,
        serde_json::to_vec(&json!({"name":"ability_use"})).unwrap(),
    )
    .unwrap();
    let version = frame.header.ver;
    let terminal = Arc::new(TerminalArbiter::new(frame));
    let deadline = Instant::now() + Duration::from_secs(1);
    let cancellation = planes.cancellations.register(request);
    let cancel = cancellation.handle().clone();
    let task_terminal = Arc::clone(&terminal);
    let mut chosen = terminal.watch_reply();
    let worker = async move {
        task_terminal.register_packaged_invocation();
        let commit = Arc::new(CommitFacts::default());
        if matches!(
            end,
            End::DeadlineAfterCommit | End::DeadlineBeforeMutation | End::CancelAfterCommit
        ) {
            task_terminal.witness.mark_committed();
        }
        if matches!(end, End::DeadlineAfterCommit) {
            BLOCK_COMMIT
                .scope(commit.clone(), async {
                    assert!(task_terminal.gate.begin_mutation());
                    super::super::CommitRefusals::current().record_mutation_commit();
                })
                .await;
        }
        tokio::time::sleep_until(deadline).await;
        if matches!(end, End::CancelAfterCommit) {
            cancel.cancel();
            return Ok(());
        }
        if matches!(end, End::Stalled) {
            // Unblock the worker only after the arbiter made its fallback
            // decision; don't let test cleanup consume the whole suffix.
            let _ = (&mut chosen).await;
            return Ok(());
        }
        let job = Pending {
            slot: None,
            task: tokio::spawn(future::pending()),
            acting: true,
            commit,
        };
        let abort_task = job.task.abort_handle();
        let mut progress = Progress {
            host_calls: 1,
            acted: false,
        };
        job.finish(None, &mut progress).await;
        abort_task.abort();
        let mut body = json!({"outcome":"ability_deadline"});
        progress.annotate_failure(&mut body);
        crate::send_tool_response(&proxy, version, request.0, request.1, request.2, body).await
    };
    let route = tokio::spawn(run_arbitrated_route(
        worker,
        worker_rx,
        writer,
        planes.clone(),
        cancellation,
        Arc::new(planes.health.enter_request()),
        terminal,
        deadline,
        deadline + Duration::from_secs(10),
    ));
    let frame = outgoing.recv().await.unwrap();
    let elapsed = Instant::now().saturating_duration_since(deadline);
    if matches!(end, End::Stalled) {
        assert!(elapsed > INFLIGHT_GRACE && elapsed < INFLIGHT_GRACE + Duration::from_secs(1));
    }
    route.await.unwrap();
    assert!(outgoing.try_recv().is_err());
    serde_json::from_slice(&frame.body).unwrap()
}

#[tokio::test(start_paused = true)]
async fn packaged_deadline_reply_wins_after_grace_and_counts_a_committed_action() {
    assert_eq!(
        arbiter(End::DeadlineAfterCommit).await,
        json!({"outcome":"ability_deadline",
        "remedy":"Earlier steps may already have run; check before calling again.",
        "ability_progress":{"host_calls":1,"acted":true}})
    );
}

#[tokio::test(start_paused = true)]
async fn packaged_deadline_before_the_mutation_does_not_count_an_early_journal_commit() {
    assert_eq!(
        arbiter(End::DeadlineBeforeMutation).await,
        json!({"outcome":"ability_deadline","ability_progress":{"host_calls":1,"acted":false}})
    );
}

#[tokio::test(start_paused = true)]
async fn packaged_deadline_falls_back_if_the_bridge_stalls() {
    let reply = arbiter(End::Stalled).await;
    assert_eq!(reply["outcome"], "action_deadline_exceeded");
    assert!(reply.get("ability_progress").is_none());
}

#[tokio::test(start_paused = true)]
async fn cancel_at_the_admitted_deadline_keeps_only_the_arbiter_body() {
    let reply = arbiter(End::CancelAfterCommit).await;
    assert_eq!(reply["outcome"], "dispatch_outcome_unknown");
    assert_eq!(reply["detail"]["reason"], "cancelled");
    assert!(reply.get("ability_progress").is_none());
}
