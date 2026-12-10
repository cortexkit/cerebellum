use super::*;
use crate::{control_flags, terminal_arbiter::run_arbitrated_route, Frame, FrameType};
use serde_json::json;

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
async fn not_started_and_route_errors_resume_the_guest() {
    use crate::ability_runtime::{tests::guard, SeamOutcome};

    for (outcome, code, message) in [
        (
            SeamOutcome::Reply {
                value: json!({"outcome":"not_started","remedy":"Try again after reading state."}),
                plane: None,
            },
            "not_started",
            "Try again after reading state.",
        ),
        (
            SeamOutcome::error("tool_disabled", "The tool is not served here."),
            "tool_disabled",
            "The tool is not served here.",
        ),
    ] {
        let (sender, mut requests) = mpsc::unbounded_channel();
        let sandbox = sandbox(Handler(sender));
        let request = requests.recv().await.unwrap();
        assert!(complete_slot(
            &guard(),
            request.slot,
            packaged::seam(outcome, Vocabulary::Browser, "site")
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

#[derive(Clone, Copy)]
enum End {
    DeadlineAfterCommit,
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
    let cancel = cancellation.handle.clone();
    let task_terminal = Arc::clone(&terminal);
    let mut chosen = terminal.watch_reply();
    let worker = async move {
        task_terminal.register_packaged_invocation();
        let witness = task_terminal.witness.linked();
        if matches!(end, End::DeadlineAfterCommit | End::CancelAfterCommit) {
            witness.mark_committed();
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
            witness,
        };
        let abort_task = job.task.abort_handle();
        let mut progress = Progress {
            host_calls: 1,
            acted: false,
        };
        job.finish(&mut progress).await;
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
