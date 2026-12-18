use super::*;
use crate::computer::dispatch::{
    not_fronted_reason, HardwareInputSnapshot, NotFrontedReason, RestoreStatus,
};
use crate::{handle_frame, management, PROTOCOL_VERSION};
use cerebellum_computer::fronting_clock::{advance, FakeClock};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Mutex;

const PREVIOUS: u32 = 10;
const TARGET: u32 = 20;
const THIRD: u32 = 30;

/// The screen a fake restore host sees: a clock that only moves when the
/// decision pauses, the frontmost application, and every request.
struct Screen {
    now: u64,
    frontmost: Option<u32>,
    /// Whether a front request brings its application forward.
    comes_forward: bool,
    snapshot: Option<HardwareInputSnapshot>,
    requests: Vec<u32>,
    /// When each request was made, on the same clock as the deadline.
    requested_at: Vec<std::time::Instant>,
    focus_delay: Option<Duration>,
    focus_gate: Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
    before_native_restore: Option<Box<dyn FnOnce() + Send>>,
    #[cfg(target_os = "linux")]
    x11: bool,
    /// Release and restore steps in the order they happened.
    log: Vec<&'static str>,
}

type SharedScreen = Arc<Mutex<Screen>>;

fn screen(comes_forward: bool) -> SharedScreen {
    Arc::new(Mutex::new(Screen {
        now: 0,
        frontmost: Some(TARGET),
        comes_forward,
        // Restore-race tests model continuous observation unless they
        // explicitly replace it; missing coverage now forbids restoration.
        snapshot: Some(HardwareInputSnapshot {
            coverage_start_ms: 0,
            last_input_ms: None,
        }),
        requests: Vec::new(),
        requested_at: Vec::new(),
        focus_delay: None,
        focus_gate: None,
        before_native_restore: None,
        #[cfg(target_os = "linux")]
        x11: false,
        log: Vec::new(),
    }))
}

struct FakeHost(SharedScreen);

impl RestoreHost for FakeHost {
    #[cfg(target_os = "linux")]
    fn restore_x11(
        &mut self,
        _: bool,
        permit: &mut dyn FnMut() -> bool,
    ) -> Option<cerebellum_computer::platform::linux::input::bracket::X11RestoreDecision> {
        use cerebellum_computer::platform::linux::input::bracket::X11RestoreDecision;
        let screen = self.0.lock().unwrap();
        screen.x11.then(|| {
            assert!(!permit());
            X11RestoreDecision {
                outcome: crate::computer::dispatch::RestoreOutcome {
                    restore: RestoreStatus::Failed {
                        left_in_front: Some(TARGET),
                    },
                    person_input_during_fronting: false,
                    input_coverage_unavailable: false,
                    finished_at_ms: screen.now,
                    restore_ms: None,
                },
                late: true,
                return_sent: false,
                remedy: None,
            }
        })
    }

    #[cfg(target_os = "linux")]
    fn watch_late_x11(
        &mut self,
        bound: Duration,
        stopped: &dyn Fn() -> bool,
    ) -> Option<cerebellum_computer::platform::linux::input::bracket::LateRestore> {
        use cerebellum_computer::platform::linux::input::bracket::{
            LateRestore, LateRestoreStatus,
        };
        assert!(self.0.lock().unwrap().x11);
        let status = if !stopped() && self.now_ms() < bound.as_millis() as u64 {
            self.request_front(PREVIOUS);
            LateRestoreStatus::Restored
        } else {
            LateRestoreStatus::Stale
        };
        Some(LateRestore {
            target: TARGET,
            previous: Some(PREVIOUS),
            status,
        })
    }

    fn now_ms(&mut self) -> u64 {
        self.0.lock().unwrap().now
    }
    fn pause_ms(&mut self, milliseconds: u64) {
        self.0.lock().unwrap().now += milliseconds;
        advance(Duration::from_millis(milliseconds));
    }
    fn frontmost_pid(&mut self) -> Option<u32> {
        let (delay, gate) = {
            let mut screen = self.0.lock().unwrap();
            (screen.focus_delay.take(), screen.focus_gate.take())
        };
        if let Some((ready, resume)) = gate {
            ready.send(()).unwrap();
            resume
                .recv_timeout(crate::test_support::HANG_GUARD)
                .unwrap();
        }
        if let Some(delay) = delay {
            assert!(advance(delay));
        }
        self.0.lock().unwrap().frontmost
    }
    fn request_front(&mut self, pid: u32) -> bool {
        let mut screen = self.0.lock().unwrap();
        screen.requests.push(pid);
        screen.requested_at.push(fronting_now());
        screen.log.push("restore");
        if screen.comes_forward {
            screen.frontmost = Some(pid);
        }
        true
    }
    fn request_front_while(
        &mut self,
        pid: u32,
        check: &mut dyn cerebellum_computer::platform::RestoreWriteCheck,
    ) -> bool {
        let before = self.0.lock().unwrap().before_native_restore.take();
        if let Some(before) = before {
            before();
        }
        check.permit() && self.request_front(pid)
    }
    fn hardware_input_snapshot(&mut self) -> Option<HardwareInputSnapshot> {
        self.0.lock().unwrap().snapshot
    }
}

/// Stands in for the fronting lock's guard; counts its releases.
struct CountedLock(Arc<AtomicUsize>);

impl Drop for CountedLock {
    fn drop(&mut self) {
        self.0.fetch_add(1, SeqCst);
    }
}

fn obligation(screen: &SharedScreen, releases: &Arc<AtomicUsize>) -> RestoreObligation {
    RestoreObligation {
        previous_pid: PREVIOUS,
        target_pid: TARGET,
        target_name: "Mail".into(),
        mode: FrontingMode::Background,
        purpose: FrontingPurpose::NeedsFront,
        lock: Box::new(CountedLock(Arc::clone(releases))),
        host: Box::new(FakeHost(Arc::clone(screen))),
        gate: None,
    }
}

fn request() -> Frame {
    Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        control_flags(),
        1,
        1,
        1,
        serde_json::to_vec(&json!({
            "method":management::OPEN_TARGET,"params":{"bundle_identity":"com.example.Nothing"}
        }))
        .unwrap(),
    )
    .unwrap()
}

fn cancel() -> Frame {
    Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Cancel,
        control_flags(),
        1,
        1,
        1,
        Vec::new(),
    )
    .unwrap()
}

fn body(terminal: &TerminalArbiter) -> Value {
    serde_json::from_slice(&terminal.state.lock().unwrap().chosen.as_ref().unwrap().body).unwrap()
}

/// Plays a worker's in-flight front request returning, with the target
/// now in front, once cleanup has closed the gate to new work. The gate
/// has no deadline in these tests, so it closes only when cleanup runs.
fn return_front_after_take(cell: &RestoreCell, shared: &SharedScreen) {
    let give_up = std::time::Instant::now() + crate::test_support::HANG_GUARD;
    while !cell.cleanup_taken() {
        assert!(
            std::time::Instant::now() < give_up,
            "cleanup never took the cell"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    {
        let mut screen = shared.lock().unwrap();
        assert!(
            screen.requests.is_empty(),
            "cleanup restored under the front"
        );
        screen.log.push("front_returned");
        screen.frontmost = Some(TARGET);
    }
    cell.front_confirmed();
    cell.front_attempt_returned();
}

/// A registered cell whose bracket gate has a bound: the restore reserve
/// starts `reserve_in` from now and the deadline `deadline_in` from now.
fn bounded_cell(
    terminal: &TerminalArbiter,
    shared: &SharedScreen,
    releases: &Arc<AtomicUsize>,
    reserve_in: Duration,
    deadline_in: Duration,
) -> (
    Arc<RestoreCell>,
    Arc<crate::computer::dispatch::CutoffGate>,
    std::time::Instant,
) {
    // Fake screens have independent fronting locks. Give each its own
    // watch domain so parallel tests using TARGET don't share a watch.
    terminal
        .fronting_domain
        .store(Arc::as_ptr(shared) as usize, SeqCst);
    let gate = Arc::new(crate::computer::dispatch::CutoffGate::new());
    let mut obligation = obligation(shared, releases);
    obligation.gate = Some(Arc::clone(&gate));
    let cell = terminal.register_restore(obligation).unwrap();
    assert!(cell.begin_front_attempt(0));
    cell.front_attempt_returned();
    // Bound once the front was requested, so even a reserve already
    // started has a front to restore.
    let now = fronting_now();
    let deadline = now + deadline_in;
    gate.set_bound(now + reserve_in, deadline);
    (cell, gate, deadline)
}

struct PausedFlush {
    began: Option<tokio::sync::oneshot::Sender<()>>,
    finish: Option<tokio::sync::oneshot::Receiver<()>>,
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl tokio::io::AsyncWrite for PausedFlush {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        bytes: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        self.bytes.lock().unwrap().extend_from_slice(bytes);
        std::task::Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        if let Some(began) = self.began.take() {
            let _ = began.send(());
        }
        let Some(finish) = &mut self.finish else {
            return std::task::Poll::Ready(Ok(()));
        };
        let result = std::future::Future::poll(std::pin::Pin::new(finish), cx);
        if result.is_ready() {
            self.finish = None;
        }
        result.map_err(|error| std::io::Error::new(std::io::ErrorKind::BrokenPipe, error))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

fn late_reply_fixture(
    shared: &SharedScreen,
    recorder: &Arc<tokio::sync::Notify>,
    suppress: bool,
) -> Planes {
    late_reply_fixture_with_unwind(shared, recorder, suppress, false)
}

fn late_reply_fixture_with_unwind(
    shared: &SharedScreen,
    recorder: &Arc<tokio::sync::Notify>,
    suppress: bool,
    unwind: bool,
) -> Planes {
    let inputs = Mutex::new(Some((Arc::clone(shared), Arc::clone(recorder))));
    let mut planes = crate::tests::management_bound_planes(1, 1);
    planes.route_test_handler = Some(Arc::new(move || {
        let (shared, recorder) = inputs.lock().unwrap().take().unwrap();
        Box::pin(async move {
            let terminal = TerminalArbiter::current().unwrap();
            terminal.set_late_fronting_recorder(Arc::new(move |_| recorder.notify_one()));
            let (cell, gate, _) = bounded_cell(
                &terminal,
                &shared,
                &Arc::new(AtomicUsize::new(0)),
                Duration::ZERO,
                Duration::ZERO,
            );
            cell.front_confirmed();
            let past = std::time::Instant::now() - Duration::from_millis(1);
            gate.set_bound(past, past);
            assert!(matches!(
                cell.decide().restore,
                RestoreStatus::Failed { .. }
            ));
            assert!(shared.lock().unwrap().requests.is_empty());
            assert!(
                !unwind,
                "injected route worker unwind after its restore decision"
            );
            let (ty, body) = if suppress {
                // A route closed before dispatch owes no response.
                (FrameType::Error, br#"{"outcome":"route_closed"}"#.to_vec())
            } else {
                (FrameType::Response, br#"{"outcome":"ok"}"#.to_vec())
            };
            let reply =
                Frame::build_with_version(PROTOCOL_VERSION, ty, control_flags(), 1, 1, 1, body)
                    .unwrap();
            assert!(terminal.complete(reply));
        })
    }));
    planes
}

async fn queue_late_reply(
    planes: &Planes,
) -> (
    tokio::task::JoinHandle<Result<(), ModuleError>>,
    tokio::sync::oneshot::Sender<()>,
    Value,
) {
    let (tx, rx) = mpsc::channel(8);
    let (began, flushing) = tokio::sync::oneshot::channel();
    let (flushed, finish) = tokio::sync::oneshot::channel();
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let writer = tokio::spawn(crate::egress::drain_writer(
        PausedFlush {
            began: Some(began),
            finish: Some(finish),
            bytes: Arc::clone(&bytes),
        },
        rx,
        Arc::clone(&planes.egress_deadlines),
    ));
    handle_frame(request(), &tx, planes).await.unwrap();
    tokio::time::timeout(crate::test_support::HANG_GUARD, flushing)
        .await
        .unwrap()
        .unwrap();
    let bytes = std::mem::take(&mut *bytes.lock().unwrap());
    let reply = subc_transport::read_frame(&mut bytes.as_slice())
        .await
        .unwrap()
        .unwrap();
    (
        writer,
        flushed,
        serde_json::from_slice(&reply.body).unwrap(),
    )
}

#[tokio::test]
async fn a_queued_terminal_reply_does_not_start_the_late_restore_until_flushed() {
    assert_restore_waits_for_flush(screen(true), "The previous app wasn't confirmed back in front during the action. Browser and Computer Use may keep trying to bring it back for a few seconds while the person isn't using the computer, and may already have done so. Check which app is in front before sending more input.").await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_queued_terminal_reply_does_not_start_the_x11_watch_until_flushed() {
    let shared = screen(true);
    shared.lock().unwrap().x11 = true;
    assert_restore_waits_for_flush(
        shared,
        cerebellum_computer::platform::linux::input::bracket::HANDED_OFF_REMEDY,
    )
    .await;
}

async fn assert_restore_waits_for_flush(shared: SharedScreen, expected_remedy: &str) {
    let recorder = Arc::new(tokio::sync::Notify::new());
    let planes = late_reply_fixture(&shared, &recorder, false);
    let (writer, flushed, reply) = queue_late_reply(&planes).await;
    assert_eq!(reply["outcome"], "restore_failed");
    assert_eq!(reply["fronting"]["restore"], "failed");
    assert_eq!(reply["remedy"], expected_remedy, "{reply}");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), recorder.notified())
            .await
            .is_err(),
        "the late restore ran before the terminal reply was flushed"
    );
    flushed.send(()).unwrap();
    tokio::time::timeout(crate::test_support::HANG_GUARD, recorder.notified())
        .await
        .unwrap();
    assert_eq!(shared.lock().unwrap().requests, [PREVIOUS]);
    writer.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_failed_flush_runs_one_bounded_restore_without_starting_the_watch() {
    let shared = screen(true);
    let recorder = Arc::new(tokio::sync::Notify::new());
    let planes = late_reply_fixture(&shared, &recorder, false);
    let (writer, flushed, _) = queue_late_reply(&planes).await;
    drop(flushed);
    assert!(writer.await.unwrap().is_err());
    tokio::time::timeout(crate::test_support::HANG_GUARD, recorder.notified())
        .await
        .unwrap();
    let shared = shared.lock().unwrap();
    assert_eq!(shared.requests, [PREVIOUS]);
    assert!(
        shared.now < budgets::LATE_ACTIVATION_WATCH_MS,
        "ran the whole watch"
    );
}

#[tokio::test]
async fn a_suppressed_reply_runs_one_bounded_restore_without_starting_the_watch() {
    let shared = screen(true);
    let recorder = Arc::new(tokio::sync::Notify::new());
    let planes = late_reply_fixture(&shared, &recorder, true);
    let (tx, mut rx) = mpsc::channel(8);
    handle_frame(request(), &tx, &planes).await.unwrap();
    tokio::time::timeout(crate::test_support::HANG_GUARD, recorder.notified())
        .await
        .unwrap();
    assert!(rx.try_recv().is_err(), "the closed route sent a reply");
    let shared = shared.lock().unwrap();
    assert_eq!(shared.requests, [PREVIOUS]);
    assert!(
        shared.now < budgets::LATE_ACTIVATION_WATCH_MS,
        "ran the whole watch"
    );
}

#[tokio::test(start_paused = true)]
async fn stall_cleanup_owns_the_restore_even_if_flush_then_succeeds() {
    let shared = screen(true);
    let recorder = Arc::new(tokio::sync::Notify::new());
    let planes = late_reply_fixture(&shared, &recorder, false);
    let (writer, flushed, reply) = queue_late_reply(&planes).await;
    assert_eq!(
        reply["remedy"],
        crate::computer::dispatch::LATE_RESTORE_REMEDY
    );
    let stall = budgets::LATE_ACTIVATION_WATCH_MS - crate::computer::dispatch::RESTORE_WAIT_MS;
    shared.lock().unwrap().now = stall;
    tokio::time::advance(Duration::from_millis(stall)).await;
    let until = std::time::Instant::now() + crate::test_support::HANG_GUARD;
    let done = recorder.notified();
    tokio::pin!(done);
    loop {
        tokio::select! {
            biased;
            () = &mut done => break,
            () = tokio::task::yield_now() => assert!(std::time::Instant::now() < until),
        }
    }
    assert_eq!(shared.lock().unwrap().requests, [PREVIOUS]);
    // A second watcher would try to restore this second landing.
    shared.lock().unwrap().frontmost = Some(TARGET);
    flushed.send(()).unwrap();
    writer.await.unwrap().unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), recorder.notified())
            .await
            .is_err(),
        "flush launched a watcher after the stall cleanup had claimed the restore"
    );
    assert_eq!(shared.lock().unwrap().requests, [PREVIOUS]);
}

#[tokio::test]
async fn a_late_restore_rechecks_its_deadline_at_the_native_write() {
    assert_late_native_write_is_refused(true).await;
}

#[tokio::test]
async fn a_late_restore_rechecks_cancel_at_the_native_write() {
    assert_late_native_write_is_refused(false).await;
}

async fn assert_late_native_write_is_refused(expire: bool) {
    let shared = screen(true);
    let recorder = Arc::new(tokio::sync::Notify::new());
    let planes = late_reply_fixture(&shared, &recorder, false);
    let namespace = planes.cancellations.namespace();
    let reached = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let at_write = Arc::clone(&reached);
    {
        let mut screen = shared.lock().unwrap();
        if expire {
            screen.now = budgets::LATE_ACTIVATION_WATCH_MS - 1_000;
        }
        screen.before_native_restore = Some(Box::new(move || {
            at_write.store(true, SeqCst);
            if expire {
                // This is native preparation after the watch admitted
                // the attempt; the fake host clock does not advance here.
                std::thread::sleep(Duration::from_millis(1_050));
            } else {
                cancel_late_fronting_request(namespace, (1, 1, 1));
            }
        }));
    }
    let (tx, rx) = mpsc::channel(8);
    let writer = tokio::spawn(crate::egress::drain_writer(
        tokio::io::sink(),
        rx,
        Arc::clone(&planes.egress_deadlines),
    ));
    handle_frame(request(), &tx, &planes).await.unwrap();
    drop(tx);
    tokio::time::timeout(crate::test_support::HANG_GUARD, recorder.notified())
        .await
        .unwrap();
    assert!(
        reached.load(SeqCst),
        "the watch must reach its native permit check"
    );
    assert!(
        shared.lock().unwrap().requests.is_empty(),
        "the final check must refuse the restore write"
    );
    writer.await.unwrap().unwrap();
}

#[tokio::test]
async fn an_unwinding_route_worker_still_hands_an_expired_restore_to_the_watch() {
    let shared = screen(true);
    let recorder = Arc::new(tokio::sync::Notify::new());
    let planes = late_reply_fixture_with_unwind(&shared, &recorder, false, true);
    let (tx, mut rx) = mpsc::channel(8);
    handle_frame(request(), &tx, &planes).await.unwrap();
    tokio::time::timeout(crate::test_support::HANG_GUARD, recorder.notified())
        .await
        .unwrap();
    assert_eq!(shared.lock().unwrap().requests, [PREVIOUS]);
    assert!(
        rx.try_recv().is_err(),
        "the worker sent no terminal reply before unwinding"
    );
}

#[tokio::test]
async fn a_panicking_worker_destructor_does_not_skip_the_late_restore() {
    struct PanicOnDrop;
    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            panic!("injected panic dropping the route future after its poll unwound");
        }
    }

    let shared = screen(true);
    let recorder = Arc::new(tokio::sync::Notify::new());
    let planes = crate::tests::management_bound_planes(1, 1);
    let request = request();
    let cancellation = planes.cancellations.register(request_id(&request));
    let guard = Arc::new(planes.health.enter_request());
    let terminal = Arc::new(TerminalArbiter::new(request));
    let worker_screen = Arc::clone(&shared);
    let worker_recorder = Arc::clone(&recorder);
    let bomb = PanicOnDrop;
    // The bomb is stored in the root future, not a local dropped while its
    // poll unwinds. Only the arbiter dropping that future sets it off.
    let worker = std::future::poll_fn(move |_| {
        let _keep_alive = &bomb;
        let terminal = TerminalArbiter::current().unwrap();
        let recorded = Arc::clone(&worker_recorder);
        terminal.set_late_fronting_recorder(Arc::new(move |_| recorded.notify_one()));
        let cell = expired_cell(&terminal, &worker_screen, &Arc::new(AtomicUsize::new(0)));
        assert!(matches!(
            cell.decide().restore,
            RestoreStatus::Failed { .. }
        ));
        panic!("injected route worker unwind after its restore decision");
    });
    let (_proxy, outgoing) = mpsc::channel(8);
    let (writer, _rx) = mpsc::channel(8);
    let end = tokio::time::Instant::now() + crate::test_support::HANG_GUARD;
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
    tokio::time::timeout(crate::test_support::HANG_GUARD, recorder.notified())
        .await
        .unwrap();
    assert_eq!(shared.lock().unwrap().requests, [PREVIOUS]);
}

#[test]
fn an_inline_restore_unwind_settles_the_claim_without_a_join_fallback() {
    let shared = screen(true);
    let releases = Arc::new(AtomicUsize::new(0));
    let terminal = TerminalArbiter::new(request());
    let (cell, _, _) = bounded_cell(
        &terminal,
        &shared,
        &releases,
        Duration::from_secs(60),
        Duration::from_secs(120),
    );
    cell.front_confirmed();
    shared.lock().unwrap().before_native_restore = Some(Box::new(|| {
        panic!("injected panic at the native write after claiming the restore host");
    }));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let now = fronting_now();
        cell.decide_after_release(true, now, now);
    }));
    assert!(result.is_err());
    assert!(matches!(
        cell.decided().map(|decision| decision.restore),
        Some(RestoreStatus::Failed { .. })
    ));
    assert!(cell.inner().deciding.is_none());
    assert_eq!(releases.load(SeqCst), 1);
    assert!(shared.lock().unwrap().requests.is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn x11_late_replies_keep_named_remedies_for_an_unconfirmed_front_or_lost_coverage() {
    for (confirmed, unavailable) in [(false, false), (true, true)] {
        let shared = screen(true);
        let terminal = TerminalArbiter::new(request());
        let (cell, _, _) = bounded_cell(
            &terminal,
            &shared,
            &Arc::new(AtomicUsize::new(0)),
            Duration::from_secs(60),
            Duration::from_secs(120),
        );
        if confirmed {
            cell.front_confirmed();
        }
        let (_claim, _, host) = cell.take_host_to_decide().ok().unwrap();
        let remedy = if confirmed {
            "Could not confirm a return from \"Editor\" to \"Terminal\"; switch back to \"Terminal\" if needed"
        } else {
            "Watch for \"Editor\": it may come forward late; switch back to \"Terminal\" if needed"
        };
        let decided = cell.complete_x11(
            cerebellum_computer::platform::linux::input::bracket::X11RestoreDecision {
                outcome: crate::computer::dispatch::RestoreOutcome {
                    restore: cell.failed().restore,
                    input_coverage_unavailable: unavailable,
                    person_input_during_fronting: false,
                    finished_at_ms: 0,
                    restore_ms: None,
                },
                late: true,
                return_sent: confirmed,
                remedy: Some(remedy.into()),
            },
            Some(host),
        );
        let mut reply = json!({"outcome": "completed"});
        cell.disclose(&mut reply, decided);
        assert_eq!(
            reply["remedy"], remedy,
            "confirmed={confirmed}, unavailable={unavailable}"
        );
    }
}

#[test]
fn abandon_leaves_the_lock_with_an_owner_inside_the_restore_decision() {
    let shared = screen(true);
    let releases = Arc::new(AtomicUsize::new(0));
    let terminal = TerminalArbiter::new(request());
    let (cell, _, _) = bounded_cell(
        &terminal,
        &shared,
        &releases,
        Duration::from_secs(60),
        Duration::from_secs(120),
    );
    cell.front_confirmed();
    let (ready, reading) = std::sync::mpsc::channel();
    let (resume, gate) = std::sync::mpsc::channel();
    shared.lock().unwrap().focus_gate = Some((ready, gate));
    let (after_abandon, decision, owner_health) = std::thread::scope(|scope| {
        let owner = scope.spawn(|| cell.decide());
        reading
            .recv_timeout(crate::test_support::HANG_GUARD)
            .unwrap();
        assert!(cell.await_owner(std::time::Instant::now()).is_none());
        cell.abandon_undecided();
        let after_abandon = releases.load(SeqCst);
        let owner_health = crate::with_process_gauges(crate::HealthState::new().report());
        resume.send(()).unwrap();
        (after_abandon, owner.join().unwrap(), owner_health)
    });
    assert_eq!(
        after_abandon, 0,
        "abandon must not release the deciding owner's lock"
    );
    assert_eq!(decision.restore, RestoreStatus::Restored);
    assert_eq!(releases.load(SeqCst), 1);
    assert!(
        cell.inner().deciding.is_none(),
        "completion cleared the health marker"
    );
    let crate::ModuleControlResponse::HealthCheck {
        metrics: Some(metrics),
        ..
    } = owner_health
    else {
        panic!("expected a health report with metrics");
    };
    let in_progress = &metrics["frontingRestoreInProgress"];
    assert!(
        in_progress["count"]
            .as_u64()
            .is_some_and(|count| count >= 1),
        "{in_progress}"
    );
    assert!(in_progress["oldest_age_ms"].is_u64(), "{in_progress}");
}

async fn abort_before_restore_handoff(terminal: Arc<TerminalArbiter>) {
    tokio::time::pause();
    let (release_started, waiting_for_release) = tokio::sync::oneshot::channel();
    terminal.set_release(async move {
        release_started.send(()).unwrap();
        std::future::pending::<HeldState>().await
    });
    assert!(terminal.complete(
        Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::Response,
            control_flags(),
            1,
            1,
            1,
            br#"{"outcome":"ok"}"#.to_vec()
        )
        .unwrap()
    ));
    let planes = crate::tests::management_bound_planes(1, 1);
    let cancellation = planes.cancellations.register(request_id(&terminal.request));
    let guard = Arc::new(planes.health.enter_request());
    let (_proxy, outgoing) = mpsc::channel(8);
    let (writer, _rx) = mpsc::channel(8);
    let end = tokio::time::Instant::now() + crate::test_support::HANG_GUARD;
    let task = tokio::spawn(run_arbitrated_route(
        async { Ok(()) },
        outgoing,
        writer,
        planes,
        cancellation,
        guard,
        Arc::clone(&terminal),
        end,
        end,
    ));
    tokio::time::timeout(crate::test_support::HANG_GUARD, waiting_for_release)
        .await
        .unwrap()
        .unwrap();
    assert!(terminal.state.lock().unwrap().restore.is_none());
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    tokio::time::resume();
}

fn forgo_recorder(terminal: &TerminalArbiter) -> mpsc::UnboundedReceiver<Value> {
    let (sender, receiver) = mpsc::unbounded_channel();
    terminal.set_late_fronting_recorder(Arc::new(move |outcome| {
        sender.send(outcome).unwrap();
    }));
    receiver
}

async fn assert_forgone_without_writing(
    cell: &RestoreCell,
    shared: &SharedScreen,
    releases: &AtomicUsize,
    mut outcomes: mpsc::UnboundedReceiver<Value>,
) {
    assert_eq!(
        releases.load(SeqCst),
        1,
        "the abandoned watch kept the fronting lock"
    );
    assert!(!cell.late_watch_pending());
    let outcome = tokio::time::timeout(crate::test_support::HANG_GUARD, outcomes.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(outcome["restore"], "failed");
    assert_eq!(outcome["target_pid"], TARGET);
    assert!(shared.lock().unwrap().requests.is_empty());
}

fn expired_cell(
    terminal: &TerminalArbiter,
    shared: &SharedScreen,
    releases: &Arc<AtomicUsize>,
) -> Arc<RestoreCell> {
    let (cell, gate, _) = bounded_cell(terminal, shared, releases, Duration::ZERO, Duration::ZERO);
    cell.front_confirmed();
    let past = std::time::Instant::now() - Duration::from_millis(1);
    gate.set_bound(past, past);
    cell
}

#[tokio::test]
async fn arbiter_abort_forgoes_a_pending_restore_without_waiting_for_the_last_cell_reference() {
    let shared = screen(true);
    let releases = Arc::new(AtomicUsize::new(0));
    let terminal = Arc::new(TerminalArbiter::new(request()));
    let cell = expired_cell(&terminal, &shared, &releases);
    assert!(matches!(
        cell.decide().restore,
        RestoreStatus::Failed { .. }
    ));
    assert!(cell.late_watch_pending());
    let outcomes = forgo_recorder(&terminal);
    abort_before_restore_handoff(terminal).await;
    assert_forgone_without_writing(&cell, &shared, &releases, outcomes).await;
}

#[tokio::test]
async fn arbiter_abort_keeps_the_deciding_owners_lock_then_forgoes_its_late_restore() {
    let shared = screen(true);
    let releases = Arc::new(AtomicUsize::new(0));
    let terminal = Arc::new(TerminalArbiter::new(request()));
    let cell = expired_cell(&terminal, &shared, &releases);
    let (_claim, confirmed, host) = cell.take_host_to_decide().ok().unwrap();
    let mut outcomes = forgo_recorder(&terminal);
    abort_before_restore_handoff(terminal).await;
    assert_eq!(releases.load(SeqCst), 0);
    assert!(cell.decided().is_none());
    assert!(outcomes.try_recv().is_err());

    cell.finish_decision(
        crate::computer::dispatch::RestoreOutcome {
            restore: cell.failed().restore,
            input_coverage_unavailable: false,
            person_input_during_fronting: false,
            finished_at_ms: 0,
            restore_ms: None,
        },
        true,
        confirmed,
        0,
        host,
    );
    assert_forgone_without_writing(&cell, &shared, &releases, outcomes).await;
}

#[tokio::test]
async fn binding_the_previous_app_stops_a_watch_holding_the_lease_or_about_to_write() {
    for at_write in [false, true] {
        let shared = screen(true);
        let releases = Arc::new(AtomicUsize::new(0));
        let terminal = TerminalArbiter::new(request());
        let cell = expired_cell(&terminal, &shared, &releases);
        assert!(matches!(
            cell.decide().restore,
            RestoreStatus::Failed { .. }
        ));
        let mut outcomes = forgo_recorder(&terminal);
        let (entered, watching) = tokio::sync::oneshot::channel();
        let (resume, permit_check) = std::sync::mpsc::channel();
        if at_write {
            shared.lock().unwrap().before_native_restore = Some(Box::new(move || {
                entered.send(()).unwrap();
                permit_check
                    .recv_timeout(crate::test_support::HANG_GUARD)
                    .unwrap();
            }));
        } else {
            let (ready, wait) = std::sync::mpsc::channel();
            shared.lock().unwrap().focus_gate = Some((ready, permit_check));
            tokio::task::spawn_blocking(move || {
                wait.recv_timeout(crate::test_support::HANG_GUARD).unwrap();
                entered.send(()).unwrap();
            });
        }
        terminal.start_late_fronting(Some(&cell));
        tokio::time::timeout(crate::test_support::HANG_GUARD, watching)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(releases.load(SeqCst), 0);
        let domain = Arc::as_ptr(&shared) as usize;
        let binding =
            tokio::task::spawn_blocking(move || cancel_late_fronting_target(domain, PREVIOUS));
        let marked = tokio::time::timeout(Duration::from_secs(1), async {
            while !cell.pending_watch.stopped() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        let still_waiting = !binding.is_finished();
        resume.send(()).unwrap();
        assert!(binding.await.unwrap());
        marked.expect("binding the previous app did not mark the watch");
        assert!(
            still_waiting,
            "binding finished before the watch released its lease"
        );
        assert_eq!(releases.load(SeqCst), 1);
        tokio::time::timeout(crate::test_support::HANG_GUARD, outcomes.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            shared.lock().unwrap().requests.is_empty(),
            "the stopped watch wrote a return"
        );
    }
}

#[tokio::test]
async fn a_duplicate_late_watch_registration_forgoes_the_new_restore() {
    let shared = screen(true);
    let releases = Arc::new(AtomicUsize::new(0));
    let terminal = TerminalArbiter::new(request());
    let held = late_fronting::hold_watch_for_test(Arc::as_ptr(&shared) as usize, TARGET);
    let cell = expired_cell(&terminal, &shared, &releases);
    assert!(matches!(
        cell.decide().restore,
        RestoreStatus::Failed { .. }
    ));
    let outcomes = forgo_recorder(&terminal);
    terminal.start_late_fronting(Some(&cell));
    assert_forgone_without_writing(&cell, &shared, &releases, outcomes).await;
    assert!(!held.stopped());
}

#[tokio::test]
async fn a_worker_that_sends_no_reply_still_hands_an_expired_restore_to_the_watch() {
    let shared = screen(true);
    let releases = Arc::new(AtomicUsize::new(0));
    let recorder_called = Arc::new(tokio::sync::Notify::new());
    let planes = crate::tests::management_bound_planes(1, 1);
    let request = request();
    let cancellation = planes.cancellations.register(request_id(&request));
    let guard = Arc::new(planes.health.enter_request());
    let terminal = Arc::new(TerminalArbiter::new(request));
    let worker_screen = Arc::clone(&shared);
    let recorder = Arc::clone(&recorder_called);
    let worker = async move {
        let terminal = TerminalArbiter::current().unwrap();
        terminal.set_late_fronting_recorder(Arc::new(move |_| recorder.notify_one()));
        let (cell, gate, _) = bounded_cell(
            &terminal,
            &worker_screen,
            &releases,
            Duration::ZERO,
            Duration::ZERO,
        );
        cell.front_confirmed();
        let past = std::time::Instant::now() - Duration::from_millis(1);
        gate.set_bound(past, past);
        assert!(matches!(
            cell.decide().restore,
            RestoreStatus::Failed { .. }
        ));
        assert!(worker_screen.lock().unwrap().requests.is_empty());
        Ok(())
    };
    let (_proxy, outgoing) = mpsc::channel(8);
    let (writer, mut rx) = mpsc::channel(8);
    let end = tokio::time::Instant::now() + crate::test_support::HANG_GUARD;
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
    tokio::time::timeout(crate::test_support::HANG_GUARD, recorder_called.notified())
        .await
        .expect("the terminal's no-reply path never started the watch");
    assert!(rx.try_recv().is_err(), "the worker sent a reply");
    assert_eq!(shared.lock().unwrap().requests, [PREVIOUS]);
}

#[test]
fn a_slow_restore_focus_read_refuses_the_primary_write_and_hands_off_after_terminal() {
    let shared = screen(true);
    let releases = Arc::new(AtomicUsize::new(0));
    let terminal = TerminalArbiter::new(request());
    let expired = restore_preparation::expired_writes();
    let os_delay = restore_preparation::expired_os_delay();
    let (cell, decided) = FakeClock::frozen().run(|| {
        let (cell, _gate, _) = bounded_cell(
            &terminal,
            &shared,
            &releases,
            Duration::ZERO,
            Duration::from_millis(10),
        );
        cell.front_confirmed();
        // The owner's native focus read stalls past the deadline. The
        // terminal has already stopped waiting for the owner to return.
        shared.lock().unwrap().focus_delay = Some(Duration::from_millis(30));
        terminal.start_late_fronting(Some(&cell));
        let decided = cell.decide();
        (cell, decided)
    });
    assert_eq!(
        decided.restore,
        RestoreStatus::Failed {
            left_in_front: Some(TARGET)
        }
    );
    assert!(decided.restore_ms.is_none());
    assert!(restore_preparation::expired_writes() > expired);
    assert!(
        restore_preparation::expired_os_delay() > os_delay,
        "the stalled read is counted as a native stall, not our own overrun"
    );
    let mut reply = json!({"outcome": "completed", "effect_status": "effect_indeterminate"});
    cell.disclose(&mut reply, decided);
    assert_eq!(reply["outcome"], "restore_failed");
    assert_eq!(reply["fronting"]["restore"], "failed");
    assert_eq!(reply["effect_status"], "effect_indeterminate");
    assert_eq!(
        reply["remedy"],
        crate::computer::dispatch::LATE_RESTORE_REMEDY
    );
    let end = std::time::Instant::now() + crate::test_support::HANG_GUARD;
    while releases.load(SeqCst) == 0 && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(releases.load(SeqCst), 1, "late watch took the obligation");
    assert_eq!(
        shared.lock().unwrap().requests,
        [PREVIOUS],
        "only the watch wrote"
    );
}

#[test]
fn a_missed_deadline_uses_historical_wording_before_and_after_the_watch_takes_it() {
    let shared = screen(true);
    let releases = Arc::new(AtomicUsize::new(0));
    let terminal = TerminalArbiter::new(request());
    let (cell, gate, _) = bounded_cell(
        &terminal,
        &shared,
        &releases,
        Duration::from_secs(60),
        Duration::from_secs(120),
    );
    cell.front_confirmed();
    // A picture read still holds the fronting lock, so the late watch
    // cannot take the obligation yet.
    let hold = cell
        .hold_read_with_watchdog(Duration::from_secs(60), |_| true)
        .expect("a bounded hold");
    gate.set_bound(
        std::time::Instant::now() - Duration::from_millis(1),
        std::time::Instant::now() - Duration::from_millis(1),
    );
    let decided = cell.decide();
    assert!(matches!(decided.restore, RestoreStatus::Failed { .. }));
    terminal.start_late_fronting(Some(&cell));
    let remedy = |cell: &RestoreCell| {
        let mut reply = json!({"outcome": "completed"});
        cell.disclose(&mut reply, decided);
        reply["remedy"].as_str().unwrap().to_owned()
    };
    assert!(!cell.inner().watch_holds);
    assert_eq!(
        remedy(&cell),
        crate::computer::dispatch::LATE_RESTORE_REMEDY
    );
    drop(hold);
    assert!(cell.inner().watch_holds);
    assert_eq!(
        remedy(&cell),
        crate::computer::dispatch::LATE_RESTORE_REMEDY
    );
}

#[test]
fn untimed_restores_after_held_release_count_with_and_without_a_native_overrun() {
    for native_overrun in [false, true] {
        let shared = screen(true);
        let releases = Arc::new(AtomicUsize::new(0));
        let terminal = TerminalArbiter::new(request());
        let (cell, gate, _) = bounded_cell(
            &terminal,
            &shared,
            &releases,
            Duration::from_secs(60),
            Duration::from_secs(120),
        );
        cell.front_confirmed();
        assert!(gate.begin_post(true));
        let released = std::time::Instant::now();
        let deadline = released - Duration::from_millis(10);
        gate.set_bound(deadline - Duration::from_millis(50), deadline);
        if native_overrun {
            gate.native_call(deadline - Duration::from_millis(1), released);
        }

        let count = || {
            let (native, no_native) = restore_preparation::held_release_counts();
            if native_overrun {
                native
            } else {
                no_native
            }
        };
        let before = count();
        let decided = cell.decide_after_release(true, released, released);
        assert_eq!(decided.restore, RestoreStatus::Restored);
        assert!(
            count() > before,
            "missing count for native overrun = {native_overrun}"
        );
        assert_eq!(shared.lock().unwrap().requests, [PREVIOUS]);
        assert_eq!(releases.load(SeqCst), 1);
    }
}

#[test]
fn a_release_settling_at_150_of_200_ms_is_restored_by_the_owner_inside_the_deadline() {
    let shared = screen(true);
    let releases = Arc::new(AtomicUsize::new(0));
    let terminal = TerminalArbiter::new(request());
    FakeClock::frozen().run(|| {
        let (cell, gate, deadline) = bounded_cell(
            &terminal,
            &shared,
            &releases,
            Duration::from_millis(150),
            Duration::from_millis(200),
        );
        cell.front_confirmed();
        assert!(
            gate.begin_post(true),
            "a press whose release has not settled"
        );
        // Settle exactly at the reserve start, with 50 ms left to restore.
        assert!(advance(Duration::from_millis(150)));
        let released = fronting_now();
        let samples = restore_preparation::samples_recorded_on_this_thread();
        let decided = cell.decide_after_release(true, released, released);
        let screen = shared.lock().unwrap();
        assert_eq!(screen.requests, [PREVIOUS], "the owner restored at once");
        assert!(screen.requested_at[0] >= released, "never under the hold");
        assert!(
            screen.requested_at[0] <= deadline,
            "the release settled in time, so the restore is still bound by the deadline"
        );
        assert_eq!(decided.restore, RestoreStatus::Restored);
        assert!(
            restore_preparation::samples_recorded_on_this_thread() > samples,
            "the write ran under the original write deadline and trained the reserve"
        );
        assert!(!gate.input_held());
        assert_eq!(releases.load(SeqCst), 1);
    });
}

#[test]
fn an_owner_watching_an_unconfirmed_activation_requests_the_restore_at_the_reserve_by_the_deadline()
{
    let shared = screen(true);
    // The target has not yet become frontmost, so the owner's polls
    // advance the clock to the start of the reserve.
    shared.lock().unwrap().frontmost = Some(PREVIOUS);
    let releases = Arc::new(AtomicUsize::new(0));
    let terminal = TerminalArbiter::new(request());
    let (cell, decided, reserve_start, deadline) = FakeClock::frozen().run(|| {
        let (cell, gate, deadline) = bounded_cell(
            &terminal,
            &shared,
            &releases,
            Duration::from_millis(40),
            Duration::from_millis(140),
        );
        let reserve_start = gate.reserve_start().unwrap();
        let decided = cell.decide();
        (cell, decided, reserve_start, deadline)
    });
    let screen = shared.lock().unwrap();
    assert_eq!(screen.requests, [PREVIOUS], "one write, the owner's own");
    assert!(
        screen.requested_at[0] + Duration::from_millis(1) >= reserve_start,
        "it watched until the reserve started, sleeping no part of it"
    );
    assert!(
        screen.requested_at[0] <= deadline,
        "and wrote by the deadline"
    );
    assert!(
        matches!(decided.restore, RestoreStatus::Failed { .. }),
        "a landing never seen is not reported restored"
    );
    assert!(cell.late_watch_pending(), "the late watch is owed it");
}

#[test]
fn a_picture_read_without_a_watchdog_is_not_admitted() {
    let releases = Arc::new(AtomicUsize::new(0));
    let terminal = TerminalArbiter::new(request());
    let cell = terminal
        .register_restore(obligation(&screen(true), &releases))
        .unwrap();
    assert!(cell
        .hold_read_with_watchdog(Duration::from_secs(10), |_| false)
        .is_none());
    cell.decide();
    assert_eq!(releases.load(SeqCst), 1, "a refused read keeps no hold");
}

#[test]
fn a_picture_read_that_never_returns_releases_the_lock_at_its_lifetime() {
    let releases = Arc::new(AtomicUsize::new(0));
    let terminal = TerminalArbiter::new(request());
    let cell = terminal
        .register_restore(obligation(&screen(true), &releases))
        .unwrap();
    let (_, total_before) = stalled_picture_reads();
    // The read's synchronous step never returns: its hold is never
    // dropped during the test's wait.
    let (hold, expire) = cell.hold_read_with_manual_watchdog().unwrap();
    cell.decide();
    assert_eq!(releases.load(SeqCst), 0, "kept while the read runs");
    expire();
    assert_eq!(releases.load(SeqCst), 1, "released at the read's lifetime");
    let (still_running, total) = stalled_picture_reads();
    assert!(still_running >= 1, "health shows the read still running");
    assert!(total > total_before, "health counts the stalled read");
    // The read returns at last: nothing is released twice.
    drop(hold);
    assert_eq!(releases.load(SeqCst), 1);
}

#[test]
fn the_real_picture_watchdog_releases_a_stalled_read() {
    let releases = Arc::new(AtomicUsize::new(0));
    let terminal = TerminalArbiter::new(request());
    let cell = terminal
        .register_restore(obligation(&screen(true), &releases))
        .unwrap();
    // Exercise the actual timer and its thread rather than the manual
    // watchdog. Only assert after expiry so descheduling cannot make an
    // assertion about a still-live read fail.
    let _hold = cell.hold_lock_for_read(Duration::from_secs(1)).unwrap();
    cell.decide();
    let give_up = std::time::Instant::now() + crate::test_support::HANG_GUARD;
    while releases.load(SeqCst) == 0 && std::time::Instant::now() < give_up {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(releases.load(SeqCst), 1, "released at the read's lifetime");
}

#[test]
fn restore_slot_is_separate_from_release_and_held_state_follows_release_only() {
    let releases = Arc::new(AtomicUsize::new(0));
    let restore_only = TerminalArbiter::new(request());
    assert!(restore_only.gate.begin_mutation());
    restore_only
        .register_restore(obligation(&screen(true), &releases))
        .unwrap();
    restore_only.stop(TerminalCause::Cancelled);
    assert_eq!(body(&restore_only)["outcome"], "dispatch_outcome_unknown");
    assert_eq!(
        body(&restore_only)["detail"]["held_state"],
        "none_held",
        "a restore obligation alone holds no input"
    );

    let both = TerminalArbiter::new(request());
    assert!(both.gate.begin_mutation());
    both.set_release(async { HeldState::Released });
    both.register_restore(obligation(&screen(true), &releases))
        .unwrap();
    {
        let state = both.state.lock().unwrap();
        assert!(state.release.is_some() && state.restore.is_some());
    }
    both.stop(TerminalCause::Cancelled);
    assert_eq!(body(&both)["detail"]["held_state"], "unknown");
    let state = both.state.lock().unwrap();
    assert!(
        state.release.is_some() && state.restore.is_some(),
        "a chord holding Command keeps both obligations"
    );
}

#[cfg(windows)]
#[test]
fn windows_piece_rearm_replaces_only_a_confirmed_restore_while_terminal_is_open() {
    let releases = Arc::new(AtomicUsize::new(0));
    let shared = screen(true);
    let terminal = TerminalArbiter::new(request());
    let first = terminal
        .register_restore(obligation(&shared, &releases))
        .unwrap();
    assert!(terminal
        .replace_windows_restore(&first, obligation(&shared, &releases))
        .is_err());
    first.begin_front_attempt(0);
    first.front_attempt_returned();
    first.front_confirmed();
    assert_eq!(first.decide().restore, RestoreStatus::Restored);
    let next = terminal
        .replace_windows_restore(&first, obligation(&shared, &releases))
        .unwrap();
    assert!(!Arc::ptr_eq(&first, &next));
    assert!(terminal
        .replace_windows_restore(&first, obligation(&shared, &releases))
        .is_err());
    assert!(terminal
        .replace_windows_restore(&next, obligation(&shared, &releases))
        .is_err());
    terminal.stop(TerminalCause::Cancelled);
    assert!(terminal
        .replace_windows_restore(&next, obligation(&shared, &releases))
        .is_err());
}

#[test]
fn registration_after_a_chosen_terminal_is_refused_as_cancelled_and_frees_the_lock() {
    let releases = Arc::new(AtomicUsize::new(0));
    let shared = screen(true);
    let terminal = TerminalArbiter::new(request());
    assert!(terminal.stop(TerminalCause::Cancelled));
    let refused = terminal
        .register_restore(obligation(&shared, &releases))
        .err()
        .expect("a chosen terminal refuses the obligation");
    assert_eq!(
        not_fronted_reason(refused.stop()),
        NotFrontedReason::Cancelled
    );
    assert_eq!(releases.load(SeqCst), 1, "the refused lock was released");
    assert!(terminal.state.lock().unwrap().restore.is_none());
    assert!(shared.lock().unwrap().requests.is_empty());
}

#[test]
fn a_second_registration_waits_for_the_first_decision() {
    let releases = Arc::new(AtomicUsize::new(0));
    let shared = screen(true);
    let terminal = TerminalArbiter::new(request());
    let first = terminal
        .register_restore(obligation(&shared, &releases))
        .unwrap();
    assert!(terminal
        .register_restore(obligation(&shared, &releases))
        .is_err());
    first.decide();
    assert!(terminal
        .register_restore(obligation(&shared, &releases))
        .is_ok());
}

#[test]
fn the_cell_runs_the_restore_decision_exactly_once() {
    let releases = Arc::new(AtomicUsize::new(0));
    let shared = screen(true);
    let terminal = TerminalArbiter::new(request());
    let cell = terminal
        .register_restore(obligation(&shared, &releases))
        .unwrap();
    assert!(cell.begin_front_attempt(0));
    // The target is in front when the attempt returns, as the worker saw.
    cell.front_confirmed();
    cell.front_attempt_returned();
    let give_up = std::time::Instant::now() + crate::test_support::HANG_GUARD;
    let (worker, cleanup) = std::thread::scope(|scope| {
        let worker = scope.spawn(|| cell.decide());
        let cleanup = scope.spawn(|| cell.await_owner(give_up));
        (worker.join().unwrap(), cleanup.join().unwrap())
    });
    assert_eq!(Some(worker), cleanup, "both sides see the one decision");
    assert_eq!(worker.restore, RestoreStatus::Restored);
    assert_eq!(shared.lock().unwrap().requests, [PREVIOUS]);
    assert_eq!(releases.load(SeqCst), 1, "the lock was released once");
    assert_eq!(cell.decide(), worker);
    assert_eq!(shared.lock().unwrap().requests, [PREVIOUS]);
}

#[test]
fn cleanup_before_the_front_prevents_it_and_reports_not_needed() {
    let releases = Arc::new(AtomicUsize::new(0));
    let shared = screen(true);
    let terminal = TerminalArbiter::new(request());
    let cell = terminal
        .register_restore(obligation(&shared, &releases))
        .unwrap();
    let decided = cell
        .await_owner(std::time::Instant::now())
        .expect("nothing was fronted, so cleanup decides at once");
    assert_eq!(decided.restore, RestoreStatus::NotNeeded);
    assert!(!decided.front_requested);
    assert_eq!(releases.load(SeqCst), 1);
    assert!(
        !cell.begin_front_attempt(5),
        "a worker resuming after cleanup does not front"
    );
    assert_eq!(cell.decide(), decided);
    assert!(shared.lock().unwrap().requests.is_empty());
    assert_eq!(releases.load(SeqCst), 1);
}

#[test]
fn cleanup_during_a_front_request_waits_for_the_owner_which_decides_once() {
    let releases = Arc::new(AtomicUsize::new(0));
    let shared = screen(true);
    shared.lock().unwrap().frontmost = Some(PREVIOUS);
    let terminal = TerminalArbiter::new(request());
    let cell = terminal
        .register_restore(obligation(&shared, &releases))
        .unwrap();
    assert!(cell.begin_front_attempt(0));
    let give_up = std::time::Instant::now() + crate::test_support::HANG_GUARD;
    let decided = std::thread::scope(|scope| {
        let cleanup = scope.spawn(|| cell.await_owner(give_up));
        // The worker's front request returns, then its owner decides.
        return_front_after_take(&cell, &shared);
        let owner = cell.decide();
        assert_eq!(cleanup.join().unwrap(), Some(owner));
        owner
    });
    assert_eq!(decided.restore, RestoreStatus::Restored);
    let screen = shared.lock().unwrap();
    assert_eq!(screen.log, ["front_returned", "restore"]);
    assert_eq!(screen.requests, [PREVIOUS]);
    assert_eq!(releases.load(SeqCst), 1);
}

#[test]
fn a_person_switch_with_input_skips_the_restore() {
    let releases = Arc::new(AtomicUsize::new(0));
    let shared = screen(true);
    {
        let mut screen = shared.lock().unwrap();
        screen.frontmost = Some(THIRD);
        screen.snapshot = Some(HardwareInputSnapshot {
            coverage_start_ms: 0,
            last_input_ms: Some(5),
        });
    }
    let terminal = TerminalArbiter::new(request());
    let cell = terminal
        .register_restore(obligation(&shared, &releases))
        .unwrap();
    assert!(cell.begin_front_attempt(1));
    cell.front_attempt_returned();
    let decided = cell.decide();
    assert_eq!(
        decided.restore,
        RestoreStatus::SkippedPerson {
            now_front: Some(THIRD)
        }
    );
    assert!(decided.person_input_during_fronting);
    assert!(shared.lock().unwrap().requests.is_empty());
    let mut body = json!({"outcome":"completed"});
    cell.disclose(&mut body, decided);
    assert_eq!(body["outcome"], "completed", "skipped_person is no failure");
    assert_eq!(body["fronting"]["restore"], "skipped_person");
    assert_eq!(body["fronting"]["person_input_during_fronting"], true);
    let remedy = body["remedy"].as_str().unwrap();
    assert!(
        remedy.contains("Don't bring apps forward again"),
        "{remedy}"
    );
    // The input and the switch are observed; who made them is not.
    assert!(
        remedy.starts_with(
            "Mouse or keyboard input arrived during fronting, so focus was left alone."
        ),
        "{remedy}"
    );
    assert!(!remedy.contains("person used"), "{remedy}");
}

#[test]
fn a_restore_with_no_hardware_coverage_explains_why_it_left_focus_alone() {
    let releases = Arc::new(AtomicUsize::new(0));
    let shared = screen(true);
    shared.lock().unwrap().snapshot = None;
    let terminal = TerminalArbiter::new(request());
    let cell = terminal
        .register_restore(obligation(&shared, &releases))
        .unwrap();
    assert!(cell.begin_front_attempt(1));
    cell.front_confirmed();
    cell.front_attempt_returned();
    let decided = cell.decide();
    assert!(!decided.person_input_during_fronting);
    assert!(shared.lock().unwrap().requests.is_empty());
    let mut body = json!({"outcome":"completed"});
    cell.disclose(&mut body, decided);
    assert!(body["fronting"]
        .get("person_input_during_fronting")
        .is_none());
    assert!(
        body["remedy"]
            .as_str()
            .is_some_and(|remedy| remedy.contains("couldn't watch for person input")
                && remedy.contains("left focus alone")),
        "{body}"
    );
}

#[test]
fn a_failed_restore_becomes_restore_failed_keeping_detail_and_effect_status() {
    let releases = Arc::new(AtomicUsize::new(0));
    let terminal = TerminalArbiter::new(request());
    let cell = terminal
        .register_restore(obligation(&screen(false), &releases))
        .unwrap();
    assert!(cell.begin_front_attempt(0));
    cell.front_confirmed();
    cell.front_attempt_returned();
    let failed = RestoreDecided {
        restore: RestoreStatus::Failed {
            left_in_front: Some(TARGET),
        },
        person_input_during_fronting: false,
        input_coverage_unavailable: false,
        restore_ms: None,
        front_requested: true,
    };
    for outcome in [
        "completed",
        "dispatch_outcome_unknown",
        "action_deadline_exceeded",
    ] {
        let mut body = json!({"outcome":outcome, "effect_status":"effect_indeterminate",
            "detail":{"reason":"cancelled","dispatched":true,"step":"dispatch",
                "held_state":"none_held"},
            "remedy":"read the state before retrying"});
        cell.disclose(&mut body, failed);
        assert_eq!(body["outcome"], "restore_failed", "outranks {outcome}");
        assert_eq!(body["effect_status"], "effect_indeterminate");
        assert_eq!(body["detail"]["reason"], "cancelled");
        assert_eq!(body["fronting"]["restore"], "failed");
        assert_eq!(body["fronting"]["fronted"], true);
        assert!(body["remedy"]
            .as_str()
            .unwrap()
            .starts_with("Mail was left"));
        crate::computer::platform::vocabulary::validate_capability_result(
            "computer.press_element",
            &body,
        )
        .unwrap();
    }
}

/// Run one route whose worker is `worker`, then cancel it once the worker
/// signals, and return the wire reply's body. On the paused clock, the
/// reply comes within the one RELEASE_BUDGET_MS that release and restore
/// share.
async fn cancelled_route<F>(
    worker: impl FnOnce(Arc<TerminalArbiter>) -> F + Send + 'static,
) -> Value
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let mut planes = crate::tests::management_bound_planes(1, 1);
    let (ready, started) = tokio::sync::oneshot::channel::<()>();
    let input = Mutex::new(Some((worker, ready)));
    planes.route_test_handler = Some(Arc::new(move || {
        let (worker, ready) = input.lock().unwrap().take().unwrap();
        Box::pin(async move {
            let terminal = TerminalArbiter::current().unwrap();
            terminal.set_step(CallStep::Dispatch);
            assert!(terminal.gate.begin_mutation());
            let work = worker(terminal);
            let _ = ready.send(());
            work.await;
        })
    }));
    let (tx, mut rx) = mpsc::channel(8);
    handle_frame(request(), &tx, &planes).await.unwrap();
    started.await.unwrap();
    let cancelled_at = tokio::time::Instant::now();
    handle_frame(cancel(), &tx, &planes).await.unwrap();
    let reply = rx.recv().await.unwrap();
    assert!(
        cancelled_at.elapsed() <= Duration::from_millis(budgets::RELEASE_BUDGET_MS),
        "release and restore share one RELEASE_BUDGET_MS"
    );
    serde_json::from_slice(&reply.body).unwrap()
}

/// How a test's worker, the obligation's one owner, ends its front once
/// terminal cleanup has stopped it.
#[derive(Clone, Copy)]
enum Owner {
    /// It sees the stop and restores.
    Restores,
    /// Its own release of a held key settled unconfirmed: it restores
    /// nothing.
    ReleaseUnconfirmed,
    /// It never returns from settling a held key's release.
    StuckInRelease,
}

/// Play the owner's side on its own thread, as a bracket that notices
/// the stop at its next check.
fn own_until_stopped(cell: Arc<RestoreCell>, owner: Owner) {
    if let Owner::StuckInRelease = owner {
        // A worker stuck settling its release still holds its
        // obligation, as the real worker's hooks do.
        std::mem::forget(cell);
        return;
    }
    std::thread::spawn(move || {
        let give_up = std::time::Instant::now() + crate::test_support::HANG_GUARD;
        while !cell.cleanup_taken() && std::time::Instant::now() < give_up {
            std::thread::sleep(Duration::from_millis(1));
        }
        match owner {
            Owner::Restores => {
                cell.decide();
            }
            Owner::ReleaseUnconfirmed => {
                let now = std::time::Instant::now();
                cell.decide_after_release(false, now, now);
            }
            Owner::StuckInRelease => {}
        }
    });
}

/// A worker that registers the obligation, fronts the target, and then
/// stays blocked until the route is cancelled; its bracket, the
/// obligation's owner, then ends the front as `owner` says.
fn fronted_worker(
    shared: SharedScreen,
    releases: Arc<AtomicUsize>,
    release: Option<ReleaseJob>,
    owner: Owner,
) -> impl FnOnce(
    Arc<TerminalArbiter>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
       + Send
       + 'static {
    move |terminal| {
        if let Some(release) = release {
            terminal.set_release(release);
        }
        let cell = terminal
            .register_restore(obligation(&shared, &releases))
            .unwrap();
        assert!(cell.begin_front_attempt(0));
        cell.front_confirmed();
        cell.front_attempt_returned();
        own_until_stopped(cell, owner);
        Box::pin(std::future::pending())
    }
}

#[tokio::test(start_paused = true)]
async fn cancel_after_a_front_restores_and_reports_it_in_the_terminal_body() {
    let shared = screen(true);
    let releases = Arc::new(AtomicUsize::new(0));
    let reply = cancelled_route(fronted_worker(
        Arc::clone(&shared),
        Arc::clone(&releases),
        None,
        Owner::Restores,
    ))
    .await;
    assert_eq!(reply["outcome"], "dispatch_outcome_unknown");
    assert_eq!(reply["detail"]["held_state"], "none_held");
    assert_eq!(reply["fronting"]["restore"], "restored");
    assert_eq!(shared.lock().unwrap().requests, [PREVIOUS]);
    assert_eq!(releases.load(SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn cancel_after_a_front_with_the_restore_failing_replies_restore_failed() {
    let shared = screen(false);
    let releases = Arc::new(AtomicUsize::new(0));
    let reply = cancelled_route(fronted_worker(
        Arc::clone(&shared),
        Arc::clone(&releases),
        None,
        Owner::Restores,
    ))
    .await;
    assert_eq!(reply["outcome"], "restore_failed");
    assert_eq!(reply["effect_status"], "effect_indeterminate");
    assert_eq!(reply["detail"]["reason"], "cancelled");
    assert_eq!(reply["fronting"]["restore"], "failed");
    assert_eq!(shared.lock().unwrap().requests, [PREVIOUS]);
    assert_eq!(releases.load(SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn held_input_is_released_before_the_restore_and_both_are_reported() {
    let shared = screen(true);
    let releases = Arc::new(AtomicUsize::new(0));
    let log = Arc::clone(&shared);
    let release: ReleaseJob = Box::pin(async move {
        log.lock().unwrap().log.push("release");
        HeldState::Released
    });
    let reply = cancelled_route(fronted_worker(
        Arc::clone(&shared),
        Arc::clone(&releases),
        Some(release),
        Owner::Restores,
    ))
    .await;
    assert_eq!(shared.lock().unwrap().log, ["release", "restore"]);
    assert_eq!(reply["detail"]["held_state"], "released");
    assert_eq!(reply["fronting"]["restore"], "restored");
    assert_eq!(reply["outcome"], "dispatch_outcome_unknown");
}

#[tokio::test(start_paused = true)]
async fn an_unconfirmed_release_requests_no_restore_and_replies_restore_failed() {
    let unknown: fn(SharedScreen) -> ReleaseJob = |_| Box::pin(async { HeldState::Unknown });
    let stalled: fn(SharedScreen) -> ReleaseJob = |_| Box::pin(std::future::pending());
    // A release that settles unconfirmed gives up the restore and the
    // lock. One that never settles keeps the lock: the owner, still
    // settling it, restores only if the release is ever confirmed.
    for (release, owner, lock_releases) in [
        (unknown, Owner::ReleaseUnconfirmed, 1),
        (stalled, Owner::StuckInRelease, 0),
    ] {
        let shared = screen(true);
        let releases = Arc::new(AtomicUsize::new(0));
        let reply = cancelled_route(fronted_worker(
            Arc::clone(&shared),
            Arc::clone(&releases),
            Some(release(Arc::clone(&shared))),
            owner,
        ))
        .await;
        let give_up = std::time::Instant::now() + crate::test_support::HANG_GUARD;
        while releases.load(SeqCst) < lock_releases && std::time::Instant::now() < give_up {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            shared.lock().unwrap().requests.is_empty(),
            "no restore is requested while a key may be held"
        );
        assert_eq!(reply["outcome"], "restore_failed");
        assert_eq!(reply["detail"]["held_state"], "unknown");
        assert_eq!(reply["fronting"]["restore"], "failed");
        assert!(reply["remedy"]
            .as_str()
            .unwrap()
            .starts_with("Mail was left"));
        assert_eq!(releases.load(SeqCst), lock_releases);
    }
}

#[tokio::test(start_paused = true)]
async fn cleanup_before_the_front_leaves_a_resumed_worker_unfronted() {
    let shared = screen(true);
    let releases = Arc::new(AtomicUsize::new(0));
    let (resume, resumed) = tokio::sync::oneshot::channel::<()>();
    let (fronted, front_answer) = tokio::sync::oneshot::channel::<bool>();
    let host_screen = Arc::clone(&shared);
    let lock_releases = Arc::clone(&releases);
    let reply = cancelled_route(move |terminal: Arc<TerminalArbiter>| {
        let cell = terminal
            .register_restore(obligation(&host_screen, &lock_releases))
            .unwrap();
        async move {
            let _ = resumed.await;
            let _ = fronted.send(cell.begin_front_attempt(0));
        }
    })
    .await;
    assert_eq!(reply["fronting"]["restore"], "not_needed");
    assert_eq!(reply["fronting"]["fronted"], false);
    assert_eq!(reply["fronting"]["not_fronted_reason"], "cancelled");
    resume.send(()).unwrap();
    assert!(
        !front_answer.await.unwrap(),
        "the resumed worker never fronts"
    );
    assert!(shared.lock().unwrap().requests.is_empty());
    assert_eq!(releases.load(SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn cancel_during_a_front_request_waits_for_it_then_decides_once() {
    let shared = screen(true);
    shared.lock().unwrap().frontmost = Some(PREVIOUS);
    let releases = Arc::new(AtomicUsize::new(0));
    let hop_screen = Arc::clone(&shared);
    let lock_releases = Arc::clone(&releases);
    let reply = cancelled_route(move |terminal: Arc<TerminalArbiter>| {
        let cell = terminal
            .register_restore(obligation(&hop_screen, &lock_releases))
            .unwrap();
        assert!(cell.begin_front_attempt(0));
        // The worker's front request runs in its own blocking hop, and
        // its owner decides once it returned.
        std::thread::spawn(move || {
            return_front_after_take(&cell, &hop_screen);
            cell.decide();
        });
        std::future::pending::<()>()
    })
    .await;
    assert_eq!(reply["fronting"]["restore"], "restored");
    assert_eq!(reply["fronting"]["fronted"], true);
    let screen = shared.lock().unwrap();
    assert_eq!(screen.log, ["front_returned", "restore"]);
    assert_eq!(screen.requests, [PREVIOUS]);
    assert_eq!(releases.load(SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_restore_unfinished_at_the_budget_is_reported_failed_and_its_owner_finishes_it() {
    /// A host whose restore request blocks its thread until the test lets
    /// it go, or for a few real seconds at most.
    struct StuckHost {
        inner: FakeHost,
        started: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    }
    impl RestoreHost for StuckHost {
        fn now_ms(&mut self) -> u64 {
            self.inner.now_ms()
        }
        fn pause_ms(&mut self, milliseconds: u64) {
            self.inner.pause_ms(milliseconds);
        }
        fn frontmost_pid(&mut self) -> Option<u32> {
            self.inner.frontmost_pid()
        }
        fn request_front(&mut self, pid: u32) -> bool {
            let _ = self.started.send(());
            let _ = self.release.recv_timeout(Duration::from_secs(5));
            self.inner.request_front(pid)
        }
        fn hardware_input_snapshot(&mut self) -> Option<HardwareInputSnapshot> {
            self.inner.hardware_input_snapshot()
        }
    }

    let shared = screen(true);
    let releases = Arc::new(AtomicUsize::new(0));
    let (started, decision_started) = std::sync::mpsc::channel();
    let (let_go, release) = std::sync::mpsc::channel();
    let mut planes = crate::tests::management_bound_planes(1, 1);
    let input = Mutex::new(Some((
        Arc::clone(&shared),
        Arc::clone(&releases),
        started,
        release,
    )));
    let (ready, worker_started) = tokio::sync::oneshot::channel::<()>();
    let ready = Mutex::new(Some(ready));
    planes.route_test_handler = Some(Arc::new(move || {
        let (shared, releases, started, release) = input.lock().unwrap().take().unwrap();
        let ready = ready.lock().unwrap().take().unwrap();
        Box::pin(async move {
            let terminal = TerminalArbiter::current().unwrap();
            terminal.set_step(CallStep::Dispatch);
            assert!(terminal.gate.begin_mutation());
            let mut obligation = obligation(&shared, &releases);
            obligation.host = Box::new(StuckHost {
                inner: FakeHost(shared),
                started,
                release,
            });
            let cell = terminal.register_restore(obligation).unwrap();
            assert!(cell.begin_front_attempt(0));
            cell.front_confirmed();
            cell.front_attempt_returned();
            own_until_stopped(Arc::clone(&cell), Owner::Restores);
            let _ = ready.send(());
            std::future::pending::<()>().await;
        })
    }));
    let (tx, mut rx) = mpsc::channel(8);
    handle_frame(request(), &tx, &planes).await.unwrap();
    worker_started.await.unwrap();
    handle_frame(cancel(), &tx, &planes).await.unwrap();
    let give_up = std::time::Instant::now() + crate::test_support::HANG_GUARD;
    while decision_started.try_recv().is_err() {
        assert!(
            std::time::Instant::now() < give_up,
            "the decision never started"
        );
        tokio::task::yield_now().await;
    }
    // The decision is blocked in its restore request; let the shared
    // budget run out under it.
    tokio::time::advance(Duration::from_millis(budgets::RELEASE_BUDGET_MS)).await;
    let reply = rx.recv().await.unwrap();
    let reply: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply["outcome"], "restore_failed");
    assert_eq!(reply["fronting"]["restore"], "failed");
    // The owner keeps deciding after the reply: once let go, it completes
    // its restore request and releases the fronting lock.
    let_go.send(()).unwrap();
    while releases.load(SeqCst) == 0 {
        assert!(
            std::time::Instant::now() < give_up,
            "the detached decision never ended"
        );
        tokio::task::yield_now().await;
    }
    assert_eq!(shared.lock().unwrap().requests, [PREVIOUS]);
}

#[tokio::test(start_paused = true)]
async fn a_write_refused_at_its_deadline_keeps_historical_wording_after_cancel() {
    let shared = screen(true);
    let releases = Arc::new(AtomicUsize::new(0));
    let mut planes = crate::tests::management_bound_planes(1, 1);
    let (let_owner_decide, owner_can_decide) = std::sync::mpsc::channel();
    let input = Mutex::new(Some((
        Arc::clone(&shared),
        Arc::clone(&releases),
        owner_can_decide,
    )));
    let (ready, worker_started) = tokio::sync::oneshot::channel();
    let ready = Mutex::new(Some(ready));
    planes.route_test_handler = Some(Arc::new(move || {
        let (shared, releases, owner_can_decide) = input.lock().unwrap().take().unwrap();
        let ready = ready.lock().unwrap().take().unwrap();
        Box::pin(async move {
            let terminal = TerminalArbiter::current().unwrap();
            terminal.set_step(CallStep::Dispatch);
            assert!(terminal.gate.begin_mutation());
            let (cell, gate, _) = bounded_cell(
                &terminal,
                &shared,
                &releases,
                Duration::ZERO,
                Duration::ZERO,
            );
            cell.front_confirmed();
            // The bound is already in the past, so the first restore
            // write is refused.
            let past = std::time::Instant::now() - Duration::from_millis(1);
            gate.set_bound(past, past);
            // Terminal cleanup normally starts the watch. Arm it here so
            // cancellation can test a handoff that has already happened.
            terminal.start_late_fronting(Some(&cell));
            let owner_cell = Arc::clone(&cell);
            std::thread::spawn(move || {
                owner_can_decide
                    .recv_timeout(crate::test_support::HANG_GUARD)
                    .unwrap();
                owner_cell.decide();
            });
            let _ = ready.send(cell);
            std::future::pending::<()>().await;
        })
    }));
    let (tx, mut rx) = mpsc::channel(8);
    handle_frame(request(), &tx, &planes).await.unwrap();
    let cell = worker_started.await.unwrap();
    let_owner_decide.send(()).unwrap();
    let give_up = std::time::Instant::now() + crate::test_support::HANG_GUARD;
    while !cell.inner().watch_holds {
        assert!(
            std::time::Instant::now() < give_up,
            "the late watch never took the restore obligation"
        );
        tokio::task::yield_now().await;
    }
    handle_frame(cancel(), &tx, &planes).await.unwrap();
    let reply = rx.recv().await.unwrap();
    let reply: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply["outcome"], "restore_failed");
    let remedy = reply["remedy"].as_str().unwrap();
    assert_eq!(remedy, crate::computer::dispatch::LATE_RESTORE_REMEDY);
    let give_up = std::time::Instant::now() + crate::test_support::HANG_GUARD;
    while releases.load(SeqCst) == 0 {
        assert!(
            std::time::Instant::now() < give_up,
            "the handed-off restore never ended"
        );
        tokio::task::yield_now().await;
    }
}
#[tokio::test(start_paused = true)]
async fn a_worker_decision_reaches_its_own_reply_with_one_restore_request() {
    let mut planes = crate::tests::management_bound_planes(1, 1);
    let shared = screen(true);
    let releases = Arc::new(AtomicUsize::new(0));
    let input = Mutex::new(Some((Arc::clone(&shared), Arc::clone(&releases))));
    planes.route_test_handler = Some(Arc::new(move || {
        let (shared, releases) = input.lock().unwrap().take().unwrap();
        Box::pin(async move {
            let terminal = TerminalArbiter::current().unwrap();
            terminal.set_step(CallStep::Dispatch);
            assert!(terminal.gate.begin_mutation());
            let cell = terminal
                .register_restore(obligation(&shared, &releases))
                .unwrap();
            assert!(cell.begin_front_attempt(0));
            cell.front_confirmed();
            cell.front_attempt_returned();
            assert_eq!(cell.decide().restore, RestoreStatus::Restored);
            let ok = Frame::build_with_version(
                PROTOCOL_VERSION,
                FrameType::Response,
                control_flags(),
                1,
                1,
                1,
                br#"{"outcome":"ok"}"#.to_vec(),
            )
            .unwrap();
            assert!(terminal.complete(ok));
            std::future::pending::<()>().await;
        })
    }));
    let (tx, mut rx) = mpsc::channel(8);
    handle_frame(request(), &tx, &planes).await.unwrap();
    let reply = rx.recv().await.unwrap();
    let reply: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply["outcome"], "ok");
    assert_eq!(
        reply["fronting"],
        json!({"mode":"background","fronted":true,"purpose":"needs_front",
            "restore":"restored"})
    );
    assert_eq!(shared.lock().unwrap().requests, [PREVIOUS]);
    assert_eq!(releases.load(SeqCst), 1);
}
