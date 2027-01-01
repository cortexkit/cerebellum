use crate::{
    ability_grants::invocation::commit::{CommitFacts, BLOCK_COMMIT},
    ability_runtime::INFLIGHT_GRACE,
    control_flags,
    terminal_arbiter::run_arbitrated_route,
    Frame, FrameType, TerminalArbiter,
};
use cerebellum_ability_host::CallKind;
use cerebellum_ability_service::for_tests::runtime::bridge::{
    finish_unanswered_acting_block, Invocation, ObservedBrowser, OBSERVE_JOB,
};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::{sync::mpsc, time::Instant};

mod windows_launch;

#[tokio::test]
async fn bridge_jobs_start_fresh_commit_blocks_and_only_own_browser_reenters_worker_binding() {
    use crate::permission_scope::{resolve_worker, WORKER_HOLDER};

    let key = (7, 1, 25);
    let planes = crate::tests::management_bound_planes(key.0, key.1);
    let facts = planes
        .routes
        .get(key.0, key.1)
        .unwrap()
        .with_scope(Some(crate::cingulate_client::worker_vectors::worker_stamp()));
    let resolved = resolve_worker(&facts, |_, _| async {
        Some(crate::permission_scope_dispatch::test_support::live_head())
    })
    .await
    .unwrap()
    .unwrap();
    let terminal = Arc::new(TerminalArbiter::new(
        Frame::build(
            FrameType::Request,
            control_flags(),
            key.0,
            key.1,
            key.2,
            b"{}".to_vec(),
        )
        .unwrap(),
    ));
    let invocation = Invocation {
        services: planes.ability_invocation(),
        facts: &facts,
        terminal,
        guard: cerebellum_ability_service::for_tests::runtime::guard(),
        cancel: None,
        deadline: Instant::now() + Duration::from_secs(5),
        request: key,
        acts: true,
    };
    let browser = ObservedBrowser::new(&invocation);
    let outer = Arc::new(CommitFacts::default());
    let (send, mut observations) = mpsc::unbounded_channel();
    BLOCK_COMMIT
        .scope(
            outer.clone(),
            WORKER_HOLDER.scope(
                Some(resolved),
                OBSERVE_JOB.scope(send, async {
                    let mut blocks = Vec::new();
                    for (kind, args, expects_worker) in [
                        (CallKind::Store, json!({}), false),
                        (CallKind::Computer, json!({"action":"list_apps"}), false),
                        (CallKind::Browser, json!({"action":"snapshot"}), true),
                    ] {
                        let expected_kind = std::mem::discriminant(&kind);
                        let commit = browser.run(&invocation, kind, args).await;
                        let (observed_kind, worker, block) = observations.try_recv().unwrap();
                        assert_eq!(std::mem::discriminant(&observed_kind), expected_kind);
                        assert_eq!(worker, expects_worker);
                        assert!(Arc::ptr_eq(&block, &commit));
                        assert!(!Arc::ptr_eq(&block, &outer));
                        assert!(blocks.iter().all(|earlier| !Arc::ptr_eq(&block, earlier)));
                        blocks.push(block);
                        assert!(BLOCK_COMMIT.with(|current| Arc::ptr_eq(current, &outer)));
                    }
                }),
            ),
        )
        .await;
    assert!(BLOCK_COMMIT.try_with(|_| ()).is_err());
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
                    cerebellum_permissions::ability_grants::invocation::commit::current()
                        .record_mutation_commit();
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
        let mut progress = cerebellum_ability_service::for_tests::runtime::one_pending_host_call();
        finish_unanswered_acting_block(commit, &mut progress).await;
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
