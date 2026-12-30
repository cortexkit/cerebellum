use super::*;
use crate::ability_runtime::{test_guest::scripted, tests::guard};
use crate::cingulate_client::wire::Execution;
use crate::computer_capability::app_launch::{image_refusal_reply, resume_failure_reply};
use crate::terminal_arbiter::{approved_app_cards, TerminalCause};
use crate::RouteIdentity;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

type FakeBlock = Arc<
    dyn Fn(Value, RouteIdentity) -> Pin<Box<dyn Future<Output = BlockReply> + Send>> + Send + Sync,
>;

tokio::task_local! {
    pub(in crate::ability_runtime::bridge) static FAKE_WINDOWS_LAUNCH: FakeBlock;
}

async fn run_two_blocks(first: &'static str, second: &'static str, stop_after: usize) {
    let request = (7, 1, 25);
    let planes = crate::tests::management_bound_planes(request.0, request.1);
    let (writer, mut outgoing) = mpsc::channel(8);
    let (_proxy, worker_rx) = mpsc::channel(8);
    let frame = Frame::build(
        FrameType::Request,
        control_flags(),
        request.0,
        request.1,
        request.2,
        serde_json::to_vec(&json!({"name":"ability_use"})).unwrap(),
    )
    .unwrap();
    let terminal = Arc::new(TerminalArbiter::new(frame));
    let deadline = Instant::now() + Duration::from_secs(30);
    let cancellation = planes.cancellations.register(request);
    let task_terminal = Arc::clone(&terminal);
    let cancel = cancellation.handle().clone();
    let worker_planes = planes.clone();
    let desk = approved_app_cards(&[
        ("Resume", "Resuming Editor"),
        ("Refuse", "Barred Viewer"),
        ("Stuck", "Stalled Player"),
    ]);
    let worker_desk = Arc::clone(&desk);
    let started = Arc::new(AtomicUsize::new(0));
    let worker_started = Arc::clone(&started);
    let observed = Arc::new(AtomicUsize::new(0));
    let worker_observed = Arc::clone(&observed);
    let acted = Arc::new(AtomicBool::new(false));
    let worker_acted = Arc::clone(&acted);
    let worker = async move {
        task_terminal.register_packaged_invocation();
        let mut facts = worker_planes.routes.get(request.0, request.1).unwrap();
        facts.identity.witness = task_terminal.witness.clone();
        let invocation_cancel = cancel.clone();
        let fake: FakeBlock = Arc::new(move |args, identity| {
            worker_started.fetch_add(1, Ordering::SeqCst);
            let desk = Arc::clone(&worker_desk);
            let cancel = cancel.clone();
            Box::pin(async move {
                let witness = &identity.witness;
                let terminal = TerminalArbiter::current().unwrap();
                let value = if args["action"] == "keys" {
                    assert!(terminal.gate.begin_mutation());
                    witness.mark_committed();
                    cerebellum_permissions::ability_grants::invocation::commit::current()
                        .record_mutation_commit();
                    json!({"outcome":"completed"})
                } else {
                    let app = args["target"].as_str().unwrap();
                    terminal.track_consent(desk, app);
                    let permit = terminal.prepare_windows_launch();
                    assert!(terminal.gate.begin_mutation());
                    witness.mark_committed();
                    if !terminal.begin_windows_creation(permit) {
                        resume_failure_reply()
                    } else if app == "Stuck" {
                        let nested = crate::computer_capability::call::DESKTOP_CALL
                            .try_with(Arc::clone)
                            .expect("the spawned block has its desktop call");
                        assert!(std::ptr::eq(nested.witness(), &terminal.witness));
                        assert!(terminal.stop(TerminalCause::Cancelled));
                        assert_eq!(
                            nested.begin_mutation(),
                            Err(cerebellum_core::call::MutationDenied::Stopped)
                        );
                        cancel.cancel();
                        assert_eq!(
                            terminal.resume_windows_launch(permit, || panic!("stop won")),
                            None
                        );
                        // The owner never publishes a cleanup acknowledgment.
                        future::pending::<Value>().await
                    } else if app == "Refuse" {
                        terminal.refuse_windows_launch_image(permit);
                        assert_eq!(
                            terminal.resume_windows_launch(permit, || panic!("image was refused")),
                            None
                        );
                        terminal.release_windows_creation(permit);
                        image_refusal_reply()
                    } else {
                        let result = terminal.resume_windows_launch(permit, || Ok(()));
                        terminal.release_windows_creation(permit);
                        if result == Some(Ok(())) {
                            json!({"outcome":"launched_no_window","pid":1,"has_window":false})
                        } else {
                            resume_failure_reply()
                        }
                    }
                };
                BlockReply {
                    dispatched: witness.committed(),
                    answer: packaged::seam(
                        SeamOutcome::Reply {
                            value: value.clone(),
                            plane: None,
                        },
                        Vocabulary::Computer(if args["action"] == "keys" {
                            "computer.keys"
                        } else {
                            "computer.open_app"
                        }),
                        "app",
                    ),
                    delivered: Some((
                        identity,
                        crate::private_content::ReplyPlane::DesktopApp,
                        value,
                    )),
                }
            })
        });
        let args = |app| {
            if app == "Keys" {
                json!({"action":"keys","target":"Fixture","keys":["a"]})
            } else {
                json!({"action":"open_app","target":app})
            }
        };
        let mut progress = Progress::default();
        let result = FAKE_WINDOWS_LAUNCH
            .scope(
                fake,
                AFTER_BLOCK_REPLY.scope(
                    Box::new({
                        let terminal = Arc::clone(&task_terminal);
                        move || {
                            if worker_observed.fetch_add(1, Ordering::SeqCst) + 1 == stop_after {
                                // This hook runs before the bridge can start the next block.
                                assert!(terminal.stop(TerminalCause::Cancelled));
                            }
                        }
                    }),
                    Invocation {
                        services: worker_planes.ability_invocation(),
                        facts: &facts,
                        terminal: task_terminal,
                        guard: guard(),
                        cancel: Some(invocation_cancel),
                        deadline,
                        request,
                        acts: true,
                    }
                    .run(
                        scripted(&[("computer", args(first)), ("computer", args(second))]),
                        "echo".into(),
                        json!({}),
                        &mut progress,
                    ),
                ),
            )
            .await;
        assert!(matches!(result, Err(Failure::Stopped)), "{result:?}");
        worker_acted.store(progress.acted, Ordering::SeqCst);
        Ok(())
    };
    run_arbitrated_route(
        worker,
        worker_rx,
        writer,
        planes.clone(),
        cancellation,
        Arc::new(planes.health.enter_request()),
        terminal,
        deadline,
        deadline + Duration::from_secs(10),
    )
    .await;
    let reply: Value = serde_json::from_slice(&outgoing.recv().await.unwrap().body).unwrap();
    assert_eq!(started.load(Ordering::SeqCst), stop_after);
    assert_eq!(
        observed.load(Ordering::SeqCst),
        stop_after - usize::from(stop_after == 2 && second == "Stuck")
    );
    let ran = &[first, second][..stop_after];
    for (app, execution) in [
        ("Resume", Execution::Executed),
        ("Refuse", Execution::ApprovedNotExecuted),
        ("Stuck", Execution::ApprovedNotExecuted),
    ] {
        let report = desk.raised(app).unwrap().lifecycle.final_report;
        assert_eq!(
            report.map(|report| report.execution),
            ran.contains(&app).then_some(execution),
            "consent result for {app}"
        );
    }
    let may_have_acted = ran.iter().any(|app| matches!(*app, "Resume" | "Keys"));
    if may_have_acted {
        assert_eq!(reply["outcome"], "dispatch_outcome_unknown", "{reply}");
        assert_eq!(reply["detail"]["dispatched"], true, "{reply}");
    } else {
        assert_eq!(reply, json!({"outcome":"cancelled"}));
    }
    assert_eq!(
        acted.load(Ordering::SeqCst),
        may_have_acted,
        "guest progress disagrees with which block acted"
    );
}

#[tokio::test]
async fn ability_windows_launch_resumed_then_refused_settles_separate_cards() {
    run_two_blocks("Resume", "Refuse", 2).await;
}

#[tokio::test]
async fn ability_windows_launch_refused_then_resumed_settles_separate_cards() {
    run_two_blocks("Refuse", "Resume", 2).await;
}

#[tokio::test]
async fn ability_windows_launch_stuck_cleanup_does_not_hide_an_earlier_effect() {
    run_two_blocks("Keys", "Stuck", 2).await;
}

#[tokio::test]
async fn ability_windows_launch_stop_between_blocks_only_counts_the_first() {
    run_two_blocks("Resume", "Refuse", 1).await;
    run_two_blocks("Refuse", "Resume", 1).await;
}
