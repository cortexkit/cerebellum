use super::*;
use crate::egress::{drain_writer, ConnectionDeadlines};
use crate::{
    browser, build_error_frame, computer, handle_frame, management, route_limits, run_connection,
    write_frame, HealthConfig, ModuleConfig, EGRESS_BUFFER, HELLO_CORR, PROTOCOL_VERSION,
};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::task::{Context, Poll};
use subc_protocol::session::ModuleControlResponse;
use tokio::io::AsyncWrite;

fn frame(ty: FrameType, corr: u64, body: Vec<u8>) -> Frame {
    Frame::build_with_version(PROTOCOL_VERSION, ty, control_flags(), 1, 1, corr, body).unwrap()
}

fn hello_ack() -> Frame {
    Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::HelloAck,
        control_flags(),
        0,
        0,
        HELLO_CORR,
        serde_json::to_vec(
            &json!({"negotiated_ver":PROTOCOL_VERSION,"subc_ops":[],"subc_capabilities":[]}),
        )
        .unwrap(),
    )
    .unwrap()
}

fn request() -> Frame {
    frame(
        FrameType::Request,
        1,
        serde_json::to_vec(&json!({
            "method":management::OPEN_TARGET,"params":{"bundle_identity":"com.example.Nothing"}
        }))
        .unwrap(),
    )
}

fn body(terminal: &TerminalArbiter) -> Value {
    serde_json::from_slice(&terminal.state.lock().unwrap().chosen.as_ref().unwrap().body).unwrap()
}

#[tokio::test(start_paused = true)]
async fn windows_launch_cancel_with_stuck_cleanup_is_unknown_on_wire() {
    windows_stuck_cleanup_reply(TerminalCause::Cancelled).await;
}

#[tokio::test(start_paused = true)]
async fn windows_launch_deadline_with_stuck_cleanup_is_unknown_on_wire() {
    windows_stuck_cleanup_reply(TerminalCause::Deadline).await;
}

#[tokio::test(start_paused = true)]
async fn windows_launch_close_with_stuck_cleanup_is_unknown_on_wire() {
    windows_stuck_cleanup_reply(TerminalCause::RouteClosed).await;
}

#[tokio::test(start_paused = true)]
async fn windows_launch_drain_with_stuck_cleanup_is_unknown_on_wire() {
    windows_stuck_cleanup_reply(TerminalCause::Draining).await;
}

async fn windows_stuck_cleanup_reply(cause: TerminalCause) {
    use crate::cingulate_client::wire::Execution;

    let (body, execution) = windows_stop_reply(cause, false, false).await;
    assert_eq!(body["outcome"], "dispatch_outcome_unknown", "{body}");
    assert!(
        body["remedy"]
            .as_str()
            .unwrap()
            .contains("Call list_apps before you try again"),
        "{body}"
    );
    assert_eq!(body["detail"]["reason"], cause.name(), "{body}");
    assert_eq!(
        (&body["detail"]["dispatched"], execution),
        (&json!(false), Execution::ApprovedNotExecuted),
        "{body}"
    );
    assert!(body.get("effect_status").is_none(), "{body}");
    assert_eq!(body["detail"]["exit_confirmed"], false, "{body}");
}

#[tokio::test(start_paused = true)]
async fn windows_launch_cancel_before_creation_marks_no_dispatch_on_wire() {
    let (body, _) = windows_stop_reply(TerminalCause::Cancelled, true, false).await;
    assert_eq!(body["outcome"], "cancelled", "{body}");
    assert_eq!(body["detail"]["dispatched"], false, "{body}");
}

#[tokio::test(start_paused = true)]
async fn windows_launch_cancel_with_queued_reap_evidence_validates_on_wire() {
    let (body, _) = windows_stop_reply(TerminalCause::Cancelled, false, true).await;
    assert_eq!(body["outcome"], "cancelled", "{body}");
    assert_eq!(body["detail"]["exit_confirmed"], false, "{body}");
    computer::platform::vocabulary::validate_capability_result("computer.open_app", &body)
        .unwrap_or_else(|error| panic!("{body}: {error}"));
}

#[tokio::test(start_paused = true)]
async fn windows_launch_stop_result_validation_withholds_invalid_body_on_wire() {
    let mut planes = crate::tests::management_bound_planes(1, 1);
    let (ready, started) = tokio::sync::oneshot::channel();
    let (finish, finished) = tokio::sync::oneshot::channel();
    let input = std::sync::Mutex::new(Some((ready, finished)));
    planes.route_test_handler = Some(Arc::new(move || {
        let (ready, finished) = input.lock().unwrap().take().unwrap();
        Box::pin(async move {
            let terminal = TerminalArbiter::current().unwrap();
            ready.send(()).unwrap();
            finished.await.unwrap();
            terminal.preserve_stop_refusal(frame(
                FrameType::Response,
                1,
                br#"{"outcome":"cancelled","detail":{"exit_confirmed":"not a boolean"}}"#.to_vec(),
            ));
        })
    }));
    let (tx, mut rx) = mpsc::channel(8);
    handle_frame(open_app_request(), &tx, &planes)
        .await
        .unwrap();
    started.await.unwrap();
    handle_frame(frame(FrameType::Cancel, 1, Vec::new()), &tx, &planes)
        .await
        .unwrap();
    finish.send(()).unwrap();
    let reply = rx.recv().await.unwrap();
    assert_eq!(reply.header.ty, FrameType::Error, "{:?}", reply.body);
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(body["code"], "computer_result_schema_violation", "{body}");
}

pub(super) fn open_app_request() -> Frame {
    frame(
        FrameType::Request,
        1,
        br#"{"name":"computer_use","arguments":{"action":"open_app","target":"test app"}}"#
            .to_vec(),
    )
}

async fn windows_stop_reply(
    cause: TerminalCause,
    before_create: bool,
    queued: bool,
) -> (Value, crate::cingulate_client::wire::Execution) {
    let mut planes = crate::tests::management_bound_planes(1, 1);
    let desk = super::consent_execution_tests::approved_launch_card();
    let worker_desk = Arc::clone(&desk);
    let (ready, started) = tokio::sync::oneshot::channel();
    let (finish, finished) = tokio::sync::oneshot::channel();
    let input = std::sync::Mutex::new(Some((ready, finished)));
    planes.route_test_handler = Some(Arc::new(move || {
        let (ready, finished) = input.lock().unwrap().take().unwrap();
        let desk = Arc::clone(&worker_desk);
        Box::pin(async move {
            let terminal = TerminalArbiter::current().unwrap();
            terminal.track_consent(desk, "el_launch");
            let permit = terminal.prepare_windows_launch();
            assert!(terminal.gate.begin_mutation());
            if !before_create {
                assert!(terminal.begin_windows_creation(permit));
            }
            ready.send(()).unwrap();
            let _ = finished.await;
            if before_create {
                assert!(
                    !terminal.begin_windows_creation(permit),
                    "Cancel won before native create"
                );
            } else if queued {
                terminal.note_unconfirmed_windows_exit(permit);
            } else {
                terminal.release_windows_creation(permit);
            }
        })
    }));
    let (tx, mut rx) = mpsc::channel(8);
    handle_frame(open_app_request(), &tx, &planes)
        .await
        .unwrap();
    started.await.unwrap();
    let stopped_at = match cause {
        TerminalCause::Deadline => {
            let (envelope_ms, _) = route_limits(&open_app_request(), &planes);
            tokio::time::advance(Duration::from_millis(envelope_ms)).await;
            tokio::time::Instant::now()
        }
        _ => {
            let at = tokio::time::Instant::now();
            handle_frame(stop_frame(cause), &tx, &planes).await.unwrap();
            at
        }
    };
    assert!(rx.try_recv().is_err(), "Stop bypassed route cleanup");
    let mut finish = Some(finish);
    if before_create || queued {
        finish.take().unwrap().send(()).unwrap();
    }
    let reply = rx.recv().await.unwrap();
    if let Some(finish) = finish {
        assert!(stopped_at.elapsed() >= Duration::from_millis(budgets::RELEASE_BUDGET_MS));
        finish.send(()).unwrap();
        while planes.health.detached_workers() != 0 {
            tokio::task::yield_now().await;
        }
        assert!(rx.try_recv().is_err(), "late cleanup sent another terminal");
    }
    assert_eq!(reply.header.ty, FrameType::Response);
    let execution = desk
        .raised("el_launch")
        .unwrap()
        .lifecycle
        .final_report
        .unwrap()
        .execution;
    (serde_json::from_slice(&reply.body).unwrap(), execution)
}

#[test]
fn terminal_hooks_run_once_per_terminal_and_never_after_it() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let causes: [Option<TerminalCause>; 5] = [
        None,
        Some(TerminalCause::Deadline),
        Some(TerminalCause::Cancelled),
        Some(TerminalCause::RouteClosed),
        Some(TerminalCause::Draining),
    ];
    for cause in causes {
        let terminal = TerminalArbiter::new(request());
        let runs = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&runs);
        assert!(terminal.publish_or_close(Box::new(move || {
            counted.fetch_add(1, SeqCst);
        })));
        assert_eq!(runs.load(SeqCst), 0, "a hook runs only at the terminal");
        match cause {
            Some(cause) => assert!(terminal.stop(cause)),
            None => assert!(terminal.complete(frame(
                FrameType::Response,
                1,
                br#"{"outcome":"ok"}"#.to_vec()
            ))),
        }
        assert_eq!(runs.load(SeqCst), 1, "the hook ran once at the terminal");
        assert!(!terminal.stop(TerminalCause::Cancelled));
        assert_eq!(runs.load(SeqCst), 1, "a second choice runs nothing");
        let late = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&late);
        assert!(
            !terminal.publish_or_close(Box::new(move || {
                counted.fetch_add(1, SeqCst);
            })),
            "registration after the terminal is reported to the caller"
        );
        assert_eq!(late.load(SeqCst), 0, "and its hook is never run");
    }
}

#[test]
fn second_terminal_cannot_replace_success_or_unknown_and_seals_dispatch() {
    let success = TerminalArbiter::new(request());
    assert!(success.gate.begin_mutation());
    assert!(success.complete(frame(
        FrameType::Response,
        1,
        br#"{"outcome":"ok"}"#.to_vec()
    )));
    assert!(!success.stop(TerminalCause::Deadline));
    assert_eq!(body(&success)["outcome"], "ok");
    assert!(!success.gate.begin_mutation());

    let expired = TerminalArbiter::new(request());
    assert!(expired.gate.begin_mutation());
    expired.set_step(CallStep::Dispatch);
    assert!(expired.stop(TerminalCause::Deadline));
    assert!(!expired.complete(frame(
        FrameType::Response,
        1,
        br#"{"outcome":"ok"}"#.to_vec()
    )));
    assert!(!expired.stop(TerminalCause::Cancelled));
    assert_eq!(body(&expired)["outcome"], "dispatch_outcome_unknown");
    assert_eq!(
        body(&expired)["detail"]["reason"],
        "action_deadline_exceeded"
    );
    assert!(!expired.gate.begin_mutation());
    assert!(expired
        .gate_dispatched
        .load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn cooperative_stop_keeps_legacy_refusal_but_not_success_or_late_reply() {
    let terminal = TerminalArbiter::new(request());
    terminal.stop(TerminalCause::Cancelled);
    let refusal =
        build_error_frame(PROTOCOL_VERSION, 1, 1, 1, "cancelled", "cancelled in queue").unwrap();
    terminal.preserve_stop_refusal(refusal.clone());
    assert_eq!(
        terminal.state.lock().unwrap().chosen.as_ref(),
        Some(&refusal)
    );
    terminal.preserve_stop_refusal(frame(
        FrameType::Response,
        1,
        br#"{"outcome":"ok","detail":{"decision":"cancelled"}}"#.to_vec(),
    ));
    assert_eq!(
        terminal.state.lock().unwrap().chosen.as_ref(),
        Some(&refusal)
    );
    terminal.state.lock().unwrap().reply_finalized = true;
    terminal.preserve_stop_refusal(
        build_error_frame(PROTOCOL_VERSION, 1, 1, 1, "cancelled", "late replacement").unwrap(),
    );
    assert_eq!(
        terminal.state.lock().unwrap().chosen.as_ref(),
        Some(&refusal)
    );

    let unknown = TerminalArbiter::new(request());
    assert!(unknown.gate.begin_mutation());
    unknown.stop(TerminalCause::Cancelled);
    unknown.preserve_stop_refusal(refusal);
    assert_eq!(body(&unknown)["outcome"], "dispatch_outcome_unknown");
}

#[test]
fn terminal_shapes_pass_frozen_schemas_in_every_named_phase() {
    for step in [
        CallStep::Admission,
        CallStep::Queue,
        CallStep::Consent,
        CallStep::Preflight,
        CallStep::Dispatch,
        CallStep::Release,
    ] {
        let deadline = TerminalArbiter::new(request());
        deadline.set_step(step);
        deadline.stop(TerminalCause::Deadline);
        browser::validate_browser_result("browser.navigate", &body(&deadline)).unwrap();
        computer::platform::vocabulary::validate_capability_result(
            "computer.read_state",
            &body(&deadline),
        )
        .unwrap();
        fronting_terminal_bodies_pass(&body(&deadline));
        for cause in [
            TerminalCause::Deadline,
            TerminalCause::Cancelled,
            TerminalCause::RouteClosed,
            TerminalCause::Draining,
        ] {
            let unknown = TerminalArbiter::new(request());
            unknown.set_step(step);
            unknown.witness.mark_committed();
            unknown.stop(cause);
            let reply = body(&unknown);
            assert_eq!(
                reply["detail"]["step"],
                if matches!(step, CallStep::Release) {
                    "release"
                } else {
                    "dispatch"
                }
            );
            browser::validate_browser_result("browser.navigate", &reply).unwrap();
            browser::validate_browser_result(management::CAPTURE_LOGIN, &reply).unwrap();
            computer::platform::vocabulary::validate_capability_result(
                "computer.read_state",
                &reply,
            )
            .unwrap();
            fronting_terminal_bodies_pass(&reply);
        }
    }
}

/// Every terminal body is checked against each fronting row's result
/// schema, as it is and as it reads after a front: carrying `fronting`,
/// and with a failed restore turning the outcome into `restore_failed`
/// while the body's `detail` and `effect_status` are kept. Each reply must
/// satisfy the whole result schema, including the keystroke rows.
fn fronting_terminal_bodies_pass(terminal: &Value) {
    use computer::platform::vocabulary::validate_capability_result;
    let mut fronted = terminal.clone();
    fronted["fronting"] = json!({"mode":"background", "fronted":true,
        "purpose":"needs_front", "restore":"restored"});
    let mut restore_failed = fronted.clone();
    restore_failed["fronting"]["restore"] = json!("failed");
    restore_failed["outcome"] = json!("restore_failed");
    restore_failed["remedy"] =
        json!("Mail was left in front; switch back to the application you were using");
    for capability in [
        "computer.read_state",
        "computer.press_element",
        "computer.press_point",
        "computer.write_text",
        "computer.type",
        "computer.keys",
        "computer.open_app",
    ] {
        for reply in [terminal, &fronted, &restore_failed] {
            validate_capability_result(capability, reply)
                .unwrap_or_else(|error| panic!("{capability}: {reply}: {error}"));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn management_envelope_replies_and_counts_worker_until_it_really_ends() {
    let mut planes = crate::tests::management_bound_planes(1, 1);
    let (ready, started) = tokio::sync::oneshot::channel();
    let (finish, ended) = tokio::sync::oneshot::channel();
    let inputs = std::sync::Mutex::new(Some((ready, ended)));
    planes.route_test_handler = Some(Arc::new(move || {
        let (ready, ended) = inputs.lock().unwrap().take().unwrap();
        Box::pin(async move {
            let terminal = TerminalArbiter::current().unwrap();
            terminal.set_step(CallStep::Dispatch);
            assert!(terminal.gate.begin_mutation());
            ready.send(()).unwrap();
            ended.await.unwrap();
            assert!(!terminal.gate.begin_mutation());
        })
    }));
    let (tx, mut rx) = mpsc::channel(8);
    let arrival = tokio::time::Instant::now();
    let (envelope_ms, reply_ms) = route_limits(&request(), &planes);
    handle_frame(request(), &tx, &planes).await.unwrap();
    started.await.unwrap();
    tokio::time::advance(Duration::from_millis(envelope_ms)).await;
    let reply = rx.recv().await.unwrap();
    let reply: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply["outcome"], "dispatch_outcome_unknown");
    assert_eq!(reply["detail"]["step"], "dispatch");
    assert!(arrival.elapsed() <= Duration::from_millis(reply_ms));
    let ModuleControlResponse::HealthCheck {
        status,
        metrics: Some(metrics),
        ..
    } = planes.health.report()
    else {
        panic!("health report")
    };
    assert_eq!(status, subc_protocol::session::HealthStatus::Degraded);
    assert_eq!(metrics["detachedWorkers"], 1);
    assert_eq!(metrics["inFlightActions"], 0);
    finish.send(()).unwrap();
    while planes.health.detached_workers() != 0 {
        tokio::task::yield_now().await;
    }
    assert!(
        rx.try_recv().is_err(),
        "late completion sent a second terminal"
    );
}

#[tokio::test(start_paused = true)]
async fn envelope_expiry_names_each_phase_through_production_route() {
    for step in [
        CallStep::Admission,
        CallStep::Queue,
        CallStep::Consent,
        CallStep::Preflight,
        CallStep::Dispatch,
    ] {
        let mut planes = crate::tests::management_bound_planes(1, 1);
        let (ready, started) = tokio::sync::oneshot::channel();
        let (finish, finished) = tokio::sync::oneshot::channel();
        let input = std::sync::Mutex::new(Some((ready, finished)));
        planes.route_test_handler = Some(Arc::new(move || {
            let (ready, finished) = input.lock().unwrap().take().unwrap();
            Box::pin(async move {
                let terminal = TerminalArbiter::current().unwrap();
                terminal.set_step(step);
                ready.send(()).unwrap();
                let _ = finished.await;
                assert!(!terminal.gate.begin_mutation());
            })
        }));
        let (envelope_ms, reply_ms) = route_limits(&request(), &planes);
        let arrival = tokio::time::Instant::now();
        let (tx, mut rx) = mpsc::channel(8);
        handle_frame(request(), &tx, &planes).await.unwrap();
        started.await.unwrap();
        tokio::time::advance(Duration::from_millis(envelope_ms)).await;
        let reply = rx.recv().await.unwrap();
        let body: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(body["outcome"], "action_deadline_exceeded");
        assert_eq!(body["detail"]["step"], step.name());
        assert_eq!(body["detail"]["dispatched"], false);
        browser::validate_browser_result(management::CAPTURE_LOGIN, &body).unwrap();
        assert!(arrival.elapsed() <= Duration::from_millis(reply_ms));
        finish.send(()).unwrap();
        while planes.health.detached_workers() != 0 {
            tokio::task::yield_now().await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn cancel_close_and_drain_after_dispatch_keep_one_unknown_terminal() {
    for cause in [
        TerminalCause::Cancelled,
        TerminalCause::RouteClosed,
        TerminalCause::Draining,
    ] {
        let mut planes = crate::tests::management_bound_planes(1, 1);
        let (ready, started) = tokio::sync::oneshot::channel();
        let (finish, finished) = tokio::sync::oneshot::channel();
        let input = std::sync::Mutex::new(Some((ready, finished)));
        planes.route_test_handler = Some(Arc::new(move || {
            let (ready, finished) = input.lock().unwrap().take().unwrap();
            Box::pin(async move {
                let terminal = TerminalArbiter::current().unwrap();
                terminal.set_step(CallStep::Dispatch);
                assert!(terminal.gate.begin_mutation());
                ready.send(()).unwrap();
                let _ = finished.await;
                assert!(!terminal.gate.begin_mutation());
            })
        }));
        let (tx, mut rx) = mpsc::channel(8);
        handle_frame(request(), &tx, &planes).await.unwrap();
        started.await.unwrap();
        handle_frame(stop_frame(cause), &tx, &planes).await.unwrap();
        let reply = rx.recv().await.unwrap();
        let body: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(body["outcome"], "dispatch_outcome_unknown");
        assert_eq!(body["detail"]["reason"], cause.name());
        assert_eq!(planes.health.detached_workers(), 1);
        finish.send(()).unwrap();
        while planes.health.detached_workers() != 0 {
            tokio::task::yield_now().await;
        }
        assert!(rx.try_recv().is_err());
    }
}

fn stop_frame(cause: TerminalCause) -> Frame {
    match cause {
        TerminalCause::Cancelled => frame(FrameType::Cancel, 1, Vec::new()),
        TerminalCause::RouteClosed => frame(FrameType::Goodbye, 0, Vec::new()),
        TerminalCause::Draining => Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::Push,
            control_flags(),
            0,
            0,
            0,
            serde_json::to_vec(
                &json!({"op":"module.draining","reason":"restart","deadline_ms":123}),
            )
            .unwrap(),
        )
        .unwrap(),
        TerminalCause::Deadline => unreachable!(),
    }
}

struct NeverWriter;
impl AsyncWrite for NeverWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Poll::Pending
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Pending
    }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Pending
    }
}

#[tokio::test(start_paused = true)]
async fn successful_enqueue_is_not_delivery_and_never_writer_fails_connection() {
    let planes = crate::tests::management_bound_planes(1, 1);
    let deadlines = Arc::clone(&planes.egress_deadlines);
    let (mut peer, mut reader) = tokio::io::duplex(64 * 1024);
    write_frame(&mut peer, &hello_ack()).await.unwrap();
    write_frame(&mut peer, &request()).await.unwrap();
    let config = ModuleConfig {
        connection_file_path: PathBuf::new(),
        module_id: "egress-test".into(),
        health: HealthConfig::DEFAULT,
        agent_cursor: false,
        browser: crate::browser_choice::BrowserSettings::default(),
    };
    let arrival = tokio::time::Instant::now();
    let (_, reply_ms) = route_limits(&request(), &planes);
    let result = run_connection(&mut reader, NeverWriter, &config, planes).await;
    assert!(
        matches!(result, Err(ModuleError::Message(message)) if message.contains("terminal delivery deadline"))
    );
    assert_eq!(arrival.elapsed(), Duration::from_millis(reply_ms));
    assert_eq!(deadlines.pending.lock().unwrap().len(), 1);
}

struct MeteredWriter {
    rate: u64,
    waiting: Option<Pin<Box<tokio::time::Sleep>>>,
    bytes: Arc<std::sync::atomic::AtomicU64>,
    flushed: Arc<std::sync::atomic::AtomicU64>,
    flushes: Arc<std::sync::atomic::AtomicUsize>,
    start: tokio::time::Instant,
    flush_time: Duration,
}
impl MeteredWriter {
    fn new(rate: u64) -> Self {
        Self {
            rate,
            waiting: None,
            bytes: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            flushed: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            flushes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            start: tokio::time::Instant::now(),
            flush_time: Duration::ZERO,
        }
    }
    fn wait_until(&mut self, cx: &mut Context<'_>, end: tokio::time::Instant) -> Poll<()> {
        let sleep = self
            .waiting
            .get_or_insert_with(|| Box::pin(tokio::time::sleep_until(end)));
        if sleep.as_mut().poll(cx).is_pending() {
            return Poll::Pending;
        }
        self.waiting = None;
        Poll::Ready(())
    }
}
impl AsyncWrite for MeteredWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let bytes = self.bytes.load(std::sync::atomic::Ordering::SeqCst) + buf.len() as u64;
        let end = self.start
            + self.flush_time
            + Duration::from_nanos((bytes * 1_000_000_000).div_ceil(self.rate));
        if self.wait_until(cx, end).is_pending() {
            return Poll::Pending;
        }
        self.bytes
            .fetch_add(buf.len() as u64, std::sync::atomic::Ordering::SeqCst);
        Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let bytes = self.bytes.load(std::sync::atomic::Ordering::SeqCst);
        let flush_time = self.flush_time + Duration::from_millis(budgets::EGRESS_FLUSH_MS);
        let end = self.start
            + flush_time
            + Duration::from_nanos((bytes * 1_000_000_000).div_ceil(self.rate));
        if self.wait_until(cx, end).is_pending() {
            return Poll::Pending;
        }
        self.flush_time = flush_time;
        self.flushed.store(
            self.bytes.load(std::sync::atomic::Ordering::SeqCst),
            std::sync::atomic::Ordering::SeqCst,
        );
        self.flushes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[tokio::test(start_paused = true)]
async fn continuous_producers_cannot_defer_flush_past_one_buffer() {
    let deadlines = Arc::new(ConnectionDeadlines::default());
    let (tx, rx) = mpsc::channel(EGRESS_BUFFER);
    let writer = MeteredWriter::new(budgets::EGRESS_MIN_BYTES_PER_S);
    let bytes = Arc::clone(&writer.bytes);
    let flushed = Arc::clone(&writer.flushed);
    let flushes = Arc::clone(&writer.flushes);
    let message = frame(FrameType::Push, 2, vec![0; 8192]);
    let frame_bytes = subc_protocol::HEADER_LEN as u64 + message.body.len() as u64;
    for _ in 0..EGRESS_BUFFER {
        tx.send(message.clone()).await.unwrap();
    }
    let producer = tokio::spawn(async move {
        loop {
            if tx.send(message.clone()).await.is_err() {
                break;
            }
        }
    });
    let job = tokio::spawn(drain_writer(writer, rx, deadlines));
    while flushes.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        tokio::time::advance(Duration::from_millis(1)).await;
        if flushes.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            assert!(
                bytes.load(std::sync::atomic::Ordering::SeqCst)
                    <= EGRESS_BUFFER as u64 * frame_bytes,
                "writer passed a full batch without flushing"
            );
        }
    }
    assert_eq!(
        flushed.load(std::sync::atomic::Ordering::SeqCst),
        EGRESS_BUFFER as u64 * frame_bytes
    );
    job.abort();
    producer.abort();
    let _ = job.await;
    let _ = producer.await;
}

#[tokio::test(start_paused = true)]
async fn maximum_frames_at_throughput_floor_deliver_within_egress_budget() {
    let deadlines = Arc::new(ConnectionDeadlines::default());
    let (tx, rx) = mpsc::channel(EGRESS_BUFFER);
    let arrival = tokio::time::Instant::now();
    let writer = MeteredWriter::new(budgets::EGRESS_MIN_BYTES_PER_S);
    let flushed = Arc::clone(&writer.flushed);
    let job = tokio::spawn(drain_writer(writer, rx, Arc::clone(&deadlines)));
    // Use real maximum-size frame bodies; the writer charges actual bytes,
    // including transport framing, rather than a scaled timing surrogate.
    for _ in 0..2 * EGRESS_BUFFER - 1 {
        tx.send(frame(
            FrameType::Push,
            2,
            vec![0; subc_protocol::MAX_FRAME_BODY_LEN as usize],
        ))
        .await
        .unwrap();
    }
    let end = arrival + Duration::from_millis(budgets::EGRESS_SEND_MS);
    let delivery = deadlines.arm((1, 1, 1), end);
    deadlines
        .send_terminal(
            &tx,
            frame(
                FrameType::Response,
                1,
                vec![0; subc_protocol::MAX_FRAME_BODY_LEN as usize],
            ),
            Some(delivery),
            None,
        )
        .await
        .unwrap();
    let delivered = async {
        loop {
            let changed = deadlines.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if deadlines.pending.lock().unwrap().is_empty() {
                break;
            }
            changed.await;
        }
    };
    tokio::select! {
        biased;
        _ = delivered => {},
        _ = deadlines.expired() => panic!("floor-rate peer lost its delivery deadline at {:?}; flushed {}", arrival.elapsed(), flushed.load(std::sync::atomic::Ordering::SeqCst)),
    }
    assert!(arrival.elapsed() <= Duration::from_millis(budgets::EGRESS_SEND_MS));
    assert_eq!(
        flushed.load(std::sync::atomic::Ordering::SeqCst),
        2 * EGRESS_BUFFER as u64
            * (subc_protocol::HEADER_LEN as u64 + subc_protocol::MAX_FRAME_BODY_LEN as u64)
    );
    job.abort();
    let _ = job.await;
}

#[tokio::test(start_paused = true)]
async fn below_floor_and_waiting_producers_fail_connection_by_deadline() {
    let planes = crate::tests::management_bound_planes(1, 1);
    let deadlines = Arc::clone(&planes.egress_deadlines);
    let (mut peer, mut reader) = tokio::io::duplex(64 * 1024);
    write_frame(&mut peer, &hello_ack()).await.unwrap();
    let (_, reply_ms) = route_limits(&request(), &planes);
    for corr in 1..=3 * EGRESS_BUFFER as u64 {
        let mut request = request();
        request.header.corr = corr;
        write_frame(&mut peer, &request).await.unwrap();
    }
    let config = ModuleConfig {
        connection_file_path: PathBuf::new(),
        module_id: "egress-test".into(),
        health: HealthConfig::DEFAULT,
        agent_cursor: false,
        browser: crate::browser_choice::BrowserSettings::default(),
    };
    let arrival = tokio::time::Instant::now();
    // One byte per second is below the declared floor and leaves more than
    // two channel buffers' worth of independent route senders suspended.
    let writer = MeteredWriter::new(1);
    let flushed = Arc::clone(&writer.flushed);
    let result = run_connection(&mut reader, writer, &config, planes).await;
    assert!(
        matches!(result, Err(ModuleError::Message(message)) if message.contains("terminal delivery deadline"))
    );
    assert_eq!(arrival.elapsed(), Duration::from_millis(reply_ms));
    assert!(deadlines.pending.lock().unwrap().len() > 2 * EGRESS_BUFFER);
    assert_eq!(flushed.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[derive(Clone, Copy)]
enum NegotiatedTerminal {
    Cause(TerminalCause),
    WorkerUnwind,
    NoReply,
}

impl NegotiatedTerminal {
    fn label(self) -> String {
        match self {
            Self::Cause(cause) => cause.name().to_string(),
            Self::WorkerUnwind => "worker_unwind".into(),
            Self::NoReply => "no_reply".into(),
        }
    }
}

fn negotiated_tool_request(tool: &str) -> Frame {
    let arguments = match tool {
        flat_tools::BROWSER_USE => json!({"action":"status"}),
        flat_tools::COMPUTER_USE => json!({"action":"read_state"}),
        flat_tools::ABILITY_USE => json!({"ability":"fixture"}),
        _ => unreachable!(),
    };
    frame(
        FrameType::Request,
        1,
        serde_json::to_vec(&json!({"name":tool,"arguments":arguments})).unwrap(),
    )
}

fn negotiated_tool_planes(request: &Frame) -> Planes {
    let planes =
        crate::isolated_test_planes(&Arc::new(cerebellum_core::health::HealthState::new()));
    crate::install_test_bind(&planes.routes, request);
    let mut facts = planes.routes.get(1, 1).unwrap();
    facts.consumer_capabilities =
        vec![cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.to_string()];
    planes.routes.insert(1, 1, facts);
    planes
}

async fn negotiated_terminal_reply(tool: &str, ending: NegotiatedTerminal) -> Option<Frame> {
    let request = negotiated_tool_request(tool);
    let planes = negotiated_tool_planes(&request);
    let terminal = Arc::new(TerminalArbiter::new(request));
    let cancellation = planes.cancellations.register((1, 1, 1));
    let guard = Arc::new(planes.health.enter_request());
    let (writer, mut replies) = mpsc::channel(8);
    let (proxy, outgoing) = mpsc::channel(8);
    let (ready, started) = tokio::sync::oneshot::channel();
    let (finish, finished) = tokio::sync::oneshot::channel();
    let worker_terminal = Arc::clone(&terminal);
    let worker = async move {
        match ending {
            NegotiatedTerminal::Cause(_) => {
                worker_terminal.set_step(CallStep::Dispatch);
                assert!(worker_terminal.gate.begin_mutation());
                let _ = ready.send(());
                let _ = finished.await;
            }
            NegotiatedTerminal::WorkerUnwind => {
                send(
                    &proxy,
                    frame(
                        FrameType::Response,
                        1,
                        br#"{"outcome":"outcome_unknown"}"#.to_vec(),
                    ),
                )
                .await?;
                panic!("terminal test worker unwind");
            }
            NegotiatedTerminal::NoReply => {}
        }
        drop(proxy);
        Ok(())
    };
    let now = tokio::time::Instant::now();
    let running = tokio::spawn(run_arbitrated_route(
        worker,
        outgoing,
        writer,
        planes.clone(),
        cancellation,
        guard,
        Arc::clone(&terminal),
        now + Duration::from_secs(30),
        now + Duration::from_secs(30),
    ));
    if matches!(ending, NegotiatedTerminal::NoReply) {
        tokio::time::timeout(Duration::from_secs(5), running)
            .await
            .expect("no-reply route ends")
            .unwrap();
        assert!(replies.try_recv().is_err());
        return None;
    }
    if let NegotiatedTerminal::Cause(cause) = ending {
        started.await.unwrap();
        assert!(terminal.stop(cause));
        finish.send(()).unwrap();
    }
    let reply = tokio::time::timeout(Duration::from_secs(5), replies.recv())
        .await
        .unwrap_or_else(|_| panic!("{} {tool} produced no reply", ending.label()))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), running)
        .await
        .expect("terminal route ends")
        .unwrap();
    Some(reply)
}

#[tokio::test]
async fn every_negotiated_flat_tool_terminal_reply_decodes_and_validates() {
    for tool in [
        flat_tools::BROWSER_USE,
        flat_tools::COMPUTER_USE,
        flat_tools::ABILITY_USE,
    ] {
        for ending in [
            NegotiatedTerminal::Cause(TerminalCause::Deadline),
            NegotiatedTerminal::Cause(TerminalCause::Cancelled),
            NegotiatedTerminal::Cause(TerminalCause::Draining),
            NegotiatedTerminal::Cause(TerminalCause::RouteClosed),
            NegotiatedTerminal::WorkerUnwind,
            NegotiatedTerminal::NoReply,
        ] {
            let label = format!("{tool} {}", ending.label());
            let reply = negotiated_terminal_reply(tool, ending).await;
            if matches!(ending, NegotiatedTerminal::NoReply) {
                assert!(reply.is_none(), "{label} unexpectedly replied");
                continue;
            }
            let reply = reply.unwrap_or_else(|| panic!("{label} lost its sendable reply"));
            assert_eq!(reply.header.ty, FrameType::Response, "{label}");
            let result: cortexkit_role_tool_provider::result::ToolResult =
                serde_json::from_slice(&reply.body).unwrap_or_else(|error| {
                    panic!(
                        "{label}: not tool-result/v1: {error}: {}",
                        String::from_utf8_lossy(&reply.body)
                    )
                });
            cortexkit_role_tool_provider::result::validate(&result)
                .unwrap_or_else(|error| panic!("{label}: invalid tool-result/v1: {error}"));
        }
    }
}
