use super::*;
use crate::{egress, terminal_arbiter::TerminalArbiter, test_support::HANG_GUARD};
use cerebellum_agent_data::for_tests::checkpoint_faults::{self as faults, Point};
use std::{fs, io, sync::mpsc as blocking};
use tokio::{
    io::DuplexStream,
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::Instant,
};

mod recovery;

const CHANNEL: u16 = 10;
const EPOCH: u32 = 1;

// Install the driver's reserved principal on an accepted agent-data route.
// The frame dispatcher, arbiter and connection writer are the production ones.
struct Route {
    planes: Planes,
    writer: mpsc::Sender<Frame>,
    peer: DuplexStream,
    close: oneshot::Sender<()>,
    serving: JoinHandle<Result<(), ModuleError>>,
}

struct Running {
    terminal: Arc<TerminalArbiter>,
    deadline: Instant,
    connection_end: Instant,
}

impl Route {
    async fn new(planes: Planes) -> Self {
        planes.routes.insert(CHANNEL, EPOCH, facts("entorhinal"));
        let (peer, socket) = tokio::io::duplex(16 * 1024);
        let (publish_writer, writer) = oneshot::channel();
        let (close, closed) = oneshot::channel();
        let serving = tokio::spawn(egress::drive_connection(
            socket,
            Arc::clone(&planes.egress_deadlines),
            |writer| async move {
                publish_writer.send(writer).unwrap();
                let _ = closed.await;
                Ok(())
            },
        ));
        Self {
            planes,
            writer: writer.await.unwrap(),
            peer,
            close,
            serving,
        }
    }

    async fn send(&self, frame: Frame) {
        assert!(crate::handle_frame(frame, &self.writer, &self.planes)
            .await
            .unwrap());
    }

    async fn start(&self, corr: u64, op: Op, params: Value) -> Running {
        let frame = frame(
            FrameType::Request,
            CHANNEL,
            EPOCH,
            corr,
            json!({
                "method": op.method(), "params": params,
            }),
        );
        let (envelope_ms, reply_ms) = crate::route_limits(&frame, &self.planes);
        let arrived = Instant::now();
        self.send(frame).await;
        // The current-thread clock cannot advance inside authenticated
        // agent-data preflight. The worker has been spawned but not polled.
        assert_eq!(Instant::now(), arrived);
        let terminal = self
            .planes
            .cancellations
            .get_call((CHANNEL, EPOCH, corr))
            .unwrap()
            .terminal_for_test()
            .unwrap();
        Running {
            terminal,
            deadline: arrived + Duration::from_millis(envelope_ms),
            connection_end: arrived + Duration::from_millis(reply_ms),
        }
    }

    async fn receive(&mut self, corr: u64, ty: FrameType) -> Frame {
        let reply = tokio::time::timeout(HANG_GUARD, subc_transport::read_frame(&mut self.peer))
            .await
            .expect("route did not reply")
            .unwrap()
            .expect("connection closed");
        assert_eq!(reply.header.corr, corr);
        assert_eq!(reply.header.ty, ty);
        reply
    }

    async fn body(&mut self, corr: u64, ty: FrameType) -> Value {
        serde_json::from_slice(&self.receive(corr, ty).await.body).unwrap()
    }

    async fn status(&mut self, corr: u64, step: &str) {
        self.start(corr, Op::Status, params()).await;
        assert_eq!(
            self.body(corr, FrameType::Response).await,
            json!({"result":{"step":step}})
        );
    }

    async fn ping(&mut self, corr: u64) {
        self.send(frame(FrameType::Ping, 0, 0, corr, Value::Null))
            .await;
        self.receive(corr, FrameType::Pong).await;
    }

    async fn finish(self) {
        self.close.send(()).unwrap();
        tokio::time::timeout(HANG_GUARD, self.serving)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

fn frame(ty: FrameType, channel: u16, epoch: u32, corr: u64, body: Value) -> Frame {
    Frame::build(
        ty,
        crate::control_flags(),
        channel,
        epoch,
        corr,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

#[derive(Clone, Copy, Debug)]
enum Stop {
    Deadline,
    Cancel,
    Drain,
    RouteClose,
}

const STOPS: [Stop; 3] = [Stop::Deadline, Stop::Cancel, Stop::Drain];

impl Stop {
    async fn trigger(self, route: &Route, running: &Running, corr: u64) {
        match self {
            Self::Deadline => tokio::time::advance(running.deadline - Instant::now()).await,
            Self::Cancel => {
                route
                    .send(frame(FrameType::Cancel, CHANNEL, EPOCH, corr, Value::Null))
                    .await
            }
            Self::Drain => {
                route.planes.drain_signal.send_replace(true);
            }
            Self::RouteClose => {
                route
                    .send(frame(FrameType::Goodbye, CHANNEL, EPOCH, 0, Value::Null))
                    .await
            }
        }
    }

    fn reply(self) -> Value {
        match self {
            Self::Deadline => json!({
                "outcome":"action_deadline_exceeded",
                "detail":{"dispatched":false,"step":"admission"},
            }),
            Self::Cancel => json!({"outcome":"cancelled"}),
            Self::Drain => json!({"outcome":"module_draining"}),
            Self::RouteClose => unreachable!("only a still-open route receives a stop reply"),
        }
    }
}

struct Pause {
    entered: oneshot::Receiver<()>,
    release: blocking::Sender<()>,
}

impl Pause {
    async fn wait(&mut self) {
        tokio::time::timeout(HANG_GUARD, &mut self.entered)
            .await
            .unwrap()
            .unwrap();
    }

    fn resume(self) {
        self.release.send(()).unwrap();
    }
}

fn pause() -> (Pause, impl FnOnce() + Send) {
    let (arrive, entered) = oneshot::channel();
    let (release, held) = blocking::channel();
    (Pause { entered, release }, move || {
        arrive.send(()).unwrap();
        // Dropping the sender also releases a worker if the test fails.
        let _ = held.recv_timeout(HANG_GUARD);
    })
}

fn at_point(
    path: &Path,
    point: Point,
    nth: usize,
) -> (Pause, faults::Installed, Arc<Mutex<Vec<Point>>>) {
    let (paused, hold) = pause();
    let points = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&points);
    let hold = Mutex::new(Some(hold));
    let installed = faults::install(path, move |arrived| {
        let mut points = seen.lock().unwrap();
        points.push(arrived);
        let should_hold = arrived == point && points.iter().filter(|&&p| p == point).count() == nth;
        drop(points);
        if should_hold {
            hold.lock().unwrap().take().unwrap()();
        }
        Ok(())
    });
    (paused, installed, points)
}

async fn wait_for_delivery_retirement(route: &Route, running: &Running) {
    let delivery = running.terminal.delivery().unwrap();
    // Await retirement, not just selection. The writer has a live expiry
    // check, so leaving this delivery armed would close the same connection.
    let deadlines = &route.planes.egress_deadlines;
    tokio::time::timeout_at(running.connection_end, async {
        loop {
            let changed = deadlines.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if !deadlines.pending.lock().unwrap().contains_key(&delivery) {
                break;
            }
            changed.await;
        }
    })
    .await
    .expect("the silent delivery was left armed");
}

async fn assert_silent(route: &Route, running: &Running) {
    wait_for_delivery_retirement(route, running).await;
    assert_eq!(
        running.terminal.watch_reply().try_recv(),
        Err(oneshot::error::TryRecvError::Closed)
    );
    assert!(!running.terminal.stop(crate::TerminalCause::Cancelled));
}

fn path(route: &Route) -> PathBuf {
    route
        .planes
        .agent_data
        .checkpoint_path_for_test()
        .clone()
        .unwrap()
}

fn image(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[tokio::test(start_paused = true)]
async fn registered_cancel_stops_the_same_terminal_before_the_worker_polls() {
    let home = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let mut route = Route::new(durable_planes(&home, &door)).await;
    let running = route.start(1, Op::Abort, params()).await;
    let handle = route.planes.cancellations.get((CHANNEL, EPOCH, 1)).unwrap();
    assert!(!running.terminal.gate.stopped());
    handle.cancel();
    // The worker hasn't had a chance to see the cancellation flag. The handle
    // itself must have stopped the same terminal that Route::start found.
    assert!(running.terminal.gate.stopped());
    assert_eq!(
        route.body(1, FrameType::Response).await,
        Stop::Cancel.reply()
    );
    assert!(!path(&route).exists());
    route.finish().await;
}

#[tokio::test(start_paused = true)]
async fn stops_that_win_before_the_final_authorization_never_replace_the_checkpoint() {
    for stop in STOPS {
        let home = Scratch::new();
        let door = Arc::new(FakeDoor::default());
        let mut route = Route::new(durable_planes(&home, &door)).await;
        let path = path(&route);
        let (mut paused, _hook, points) = at_point(&path, Point::BeforeFinalAuthorization, 1);
        let running = route.start(1, Op::Abort, params()).await;
        paused.wait().await;
        stop.trigger(&route, &running, 1).await;
        assert_eq!(running.terminal.watch_reply().await, Ok(true), "{stop:?}");
        paused.resume();
        assert_eq!(route.body(1, FrameType::Response).await, stop.reply());
        route.planes.drain_signal.send_replace(false);
        route.status(2, "none").await;
        assert!(!path.exists(), "{stop:?}");
        assert!(
            !points.lock().unwrap().contains(&Point::BeforeReplace),
            "{stop:?}"
        );
        assert!(door.calls.lock().unwrap().is_empty());
        route.finish().await;
    }
}

#[tokio::test(start_paused = true)]
async fn cancel_before_activation_authorization_returns_route_cancelled_without_publishing() {
    let home = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let source = planes(&door);
    source
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
        .await;
    let prepared = call(&source, Op::Prepare.method(), params()).await;
    seal(&door, CUT, &prepared);
    let receiver = durable_planes(&home, &door);
    call(&receiver, Op::Import.method(), params()).await;
    let mut route = Route::new(receiver).await;
    let path = path(&route);
    let staged = fs::read(&path).unwrap();
    let (mut paused, _hook, points) = at_point(&path, Point::BeforeFinalAuthorization, 1);
    let running = route.start(1, Op::Activate, params()).await;
    paused.wait().await;
    Stop::Cancel.trigger(&route, &running, 1).await;
    assert_eq!(running.terminal.watch_reply().await, Ok(true));
    paused.resume();

    assert_eq!(
        route.body(1, FrameType::Response).await,
        json!({"outcome":"cancelled"})
    );
    route.status(2, "imported").await;
    assert_eq!(fs::read(&path).unwrap(), staged);
    assert!(!points.lock().unwrap().contains(&Point::BeforeReplace));
    assert_eq!(
        answer_for(&route.planes, AGENT),
        json!({"private_content":false,"sources":[]})
    );
    route.finish().await;
}

#[tokio::test(start_paused = true)]
async fn a_stop_during_the_final_write_or_before_reply_selection_is_silent() {
    for (point, stop) in [Point::BeforeReplace, Point::BeforePublication]
        .into_iter()
        .flat_map(|point| STOPS.map(|stop| (point, stop)))
        .chain([
            (Point::AfterPublication, Stop::Cancel),
            (Point::BeforePublication, Stop::RouteClose),
        ])
    {
        let home = Scratch::new();
        let door = Arc::new(FakeDoor::default());
        let source = planes(&door);
        source
            .private_content
            .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
            .await;
        let prepared = call(&source, Op::Prepare.method(), params()).await;
        seal(&door, CUT, &prepared);
        let receiver = durable_planes(&home, &door);
        call(&receiver, Op::Import.method(), params()).await;
        assert_eq!(answer_for(&receiver, AGENT)["private_content"], false);

        let mut route = Route::new(receiver).await;
        let path = path(&route);
        let (mut paused, _hook, _) = at_point(&path, point, 1);
        let running = route.start(1, Op::Activate, params()).await;
        paused.wait().await;
        let initial_step = if point == Point::BeforeReplace {
            "imported"
        } else {
            "activated"
        };
        let expected_view = if point == Point::AfterPublication {
            json!({"private_content":true,"sources":["desktop_app"]})
        } else {
            closed_answer()
        };
        assert_eq!(image(&path)["cuts"][CUT]["step"], initial_step, "{point:?}");
        assert_eq!(answer_for(&route.planes, AGENT), expected_view, "{point:?}");

        let deadlines = Arc::clone(&route.planes.egress_deadlines);
        let other_generation =
            deadlines.arm((CHANNEL, EPOCH, 1), running.connection_end + HANG_GUARD);
        let unrelated = if matches!((point, stop), (Point::BeforePublication, Stop::Cancel)) {
            Some(route.start(2, Op::Status, params()).await)
        } else {
            None
        };
        stop.trigger(&route, &running, 1).await;
        assert_silent(&route, &running).await;
        assert!(deadlines
            .pending
            .lock()
            .unwrap()
            .contains_key(&other_generation));
        deadlines.delivered(&[other_generation]);

        // This unrelated read waits for the same lock but keeps its own
        // deadline and stop reply, even while the silent writer is detached.
        if let Some(unrelated) = unrelated {
            Stop::Deadline.trigger(&route, &unrelated, 2).await;
            assert_eq!(unrelated.terminal.watch_reply().await, Ok(true));
            // Blocking I/O prevents the paused clock from auto-advancing
            // through the unrelated route's cooperative cleanup window.
            tokio::time::advance(Duration::from_millis(crate::budgets::RELEASE_BUDGET_MS + 1))
                .await;
            assert_eq!(
                route.body(2, FrameType::Response).await,
                Stop::Deadline.reply()
            );
        }
        if Instant::now() <= running.connection_end {
            tokio::time::advance(
                running.connection_end - Instant::now() + Duration::from_millis(1),
            )
            .await;
        }
        route.ping(3).await;
        assert_eq!(answer_for(&route.planes, AGENT), expected_view);
        paused.resume();
        route.planes.drain_signal.send_replace(false);
        if matches!(stop, Stop::RouteClose) {
            assert!(route.planes.routes.get(CHANNEL, EPOCH).is_none());
            // Wait for the detached write without reopening the closed route.
            drop(route.planes.agent_data.lock_checkpoint_for_test().await);
        } else {
            route.status(4, "activated").await;
        }
        assert_eq!(image(&path)["cuts"][CUT]["step"], "activated");
        assert_eq!(
            answer_for(&route.planes, AGENT)["sources"],
            json!(["desktop_app"])
        );
        route.ping(5).await;
        route.finish().await;
    }
}

#[tokio::test(start_paused = true)]
async fn prepare_does_not_authorize_another_write_or_upload_after_a_stop() {
    for (point, nth, stop, snapshot, uploaded, final_reply) in [
        (
            Point::BeforeSnapshotAuthorization,
            1,
            Stop::Deadline,
            false,
            false,
            false,
        ),
        (Point::BeforeReplace, 1, Stop::Cancel, true, false, false),
        (
            Point::BeforeFinalAuthorization,
            1,
            Stop::Drain,
            true,
            true,
            false,
        ),
        (Point::BeforeReplace, 2, Stop::Cancel, true, true, true),
    ] {
        let home = Scratch::new();
        let door = Arc::new(FakeDoor::default());
        let source = durable_planes(&home, &door);
        source
            .private_content
            .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
            .await;
        let mut route = Route::new(source).await;
        let path = path(&route);
        let (mut paused, _hook, points) = at_point(&path, point, nth);
        let running = route.start(1, Op::Prepare, params()).await;
        paused.wait().await;
        let calls = door.calls.lock().unwrap().clone();
        assert_eq!(calls.iter().any(|(op, _)| op == "session.admit"), uploaded);
        stop.trigger(&route, &running, 1).await;
        if final_reply {
            assert_silent(&route, &running).await;
        } else {
            assert_eq!(running.terminal.watch_reply().await, Ok(true));
        }
        paused.resume();
        if !final_reply {
            assert_eq!(route.body(1, FrameType::Response).await, stop.reply());
        }
        route.planes.drain_signal.send_replace(false);
        route
            .status(2, if final_reply { "prepared" } else { "none" })
            .await;
        assert_eq!(path.exists(), snapshot);
        if snapshot {
            let saved = image(&path);
            assert_eq!(
                saved["cuts"][CUT]["payloads"][AGENT]["sources"],
                json!(["desktop_app"])
            );
            assert_eq!(
                saved["cuts"][CUT]["replies"]
                    .get(Op::Prepare.method())
                    .is_some(),
                final_reply
            );
        }
        assert_eq!(*door.calls.lock().unwrap(), calls);
        assert_eq!(
            points
                .lock()
                .unwrap()
                .iter()
                .filter(|&&p| p == Point::BeforeReplace)
                .count(),
            usize::from(snapshot) + usize::from(final_reply)
        );
        route.finish().await;
    }
}

#[tokio::test(start_paused = true)]
async fn stops_at_migration_boundaries_leave_only_the_authorized_intermediate_image() {
    use cerebellum_core::format_floor::{read_floors, FORMAT_FLOOR_FILE};

    for (point, nth, stop, raised) in [
        (Point::BeforeReplace, 1, Stop::Deadline, false),
        // The second sync is after the bootstrap finished, before floor authorization.
        (Point::Sync, 2, Stop::Cancel, false),
        (Point::FloorRaise, 1, Stop::Drain, true),
        (Point::BeforeFinalAuthorization, 1, Stop::Cancel, true),
    ] {
        let home = Scratch::new();
        let door = Arc::new(FakeDoor::default());
        door.sealed.lock().unwrap().insert(CUT.into(), json!([]));
        let mut route = Route::new(durable_planes(&home, &door)).await;
        let path = path(&route);
        let floor = path.with_file_name(FORMAT_FLOOR_FILE);
        let (mut paused, _hook, points) = at_point(&path, point, nth);
        let running = route.start(1, Op::Import, params()).await;
        paused.wait().await;
        // In the floor call itself authorization is already held, but the
        // shared floor library hasn't started its replacement yet.
        assert_eq!(floor.exists(), point == Point::BeforeFinalAuthorization);
        let calls = door.calls.lock().unwrap().clone();
        stop.trigger(&route, &running, 1).await;
        assert_eq!(running.terminal.watch_reply().await, Ok(true));
        paused.resume();
        assert_eq!(route.body(1, FrameType::Response).await, stop.reply());
        route.planes.drain_signal.send_replace(false);
        route.status(2, "none").await;
        assert_eq!(image(&path), json!({"format_version":2,"cuts":{}}));
        assert_eq!(floor.exists(), raised);
        if raised {
            assert_eq!(read_floors(&floor).unwrap()["agent-data-cuts"], 3);
        }
        assert_eq!(*door.calls.lock().unwrap(), calls);
        assert_eq!(
            points
                .lock()
                .unwrap()
                .iter()
                .filter(|&&p| p == Point::BeforeReplace)
                .count(),
            1
        );
        route.finish().await;
    }
}

#[tokio::test(start_paused = true)]
async fn intermediate_sync_faults_and_definitive_final_failures_reply_unavailable() {
    for (op, fail_at, nth, step) in [
        (Op::Import, Point::AfterRename, 1, "none"),
        (Op::Prepare, Point::AfterRename, 1, "none"),
        (Op::Prepare, Point::BeforeReplace, 2, "none"),
        (Op::Abort, Point::BeforeReplace, 1, "none"),
    ] {
        let home = Scratch::new();
        let door = Arc::new(FakeDoor::default());
        door.sealed.lock().unwrap().insert(CUT.into(), json!([]));
        let mut route = Route::new(durable_planes(&home, &door)).await;
        let path = path(&route);
        let seen = Mutex::new(0);
        let _fault = faults::install(&path, move |point| {
            if point == fail_at {
                let mut count = seen.lock().unwrap();
                *count += 1;
                if *count == nth {
                    return Err(io::Error::other("injected replacement fault"));
                }
            }
            Ok(())
        });
        route.start(1, op, params()).await;
        let error = route.body(1, FrameType::Error).await;
        assert_eq!(error["code"], "unavailable", "{op:?} {fail_at:?}");
        route.status(2, step).await;
        assert_eq!(answer_for(&route.planes, AGENT)["private_content"], false);
        assert_eq!(path.exists(), op != Op::Abort);
        assert!(door
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|(op, _)| op == "session.read"));
        route.finish().await;
    }
}
