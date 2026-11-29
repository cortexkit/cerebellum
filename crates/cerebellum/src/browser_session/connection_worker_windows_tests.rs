use super::*;
use crate::browser_launch_readiness::{CdpPipeIo, PipeRead};
use crate::cdp::WindowsCdpPipe;
use cerebellum_windows::PreparedDevToolsPipe;
use std::io::{self, Read, Write};
use std::sync::mpsc::{self, Receiver, SyncSender};

const GUARD: Duration = Duration::from_secs(3);
const CLOSE_BUDGET: Duration = Duration::from_secs(20);
const BROWSER_CLOSE: &[u8] = b"{\"id\":2,\"method\":\"Browser.close\"}\0";

struct Clock;
impl MonotonicClock for Clock {
    fn now(&self) -> MonoInstant {
        MonoInstant::from_nanos(0)
    }
}

#[derive(Default)]
struct State {
    killed: AtomicBool,
    reaped: AtomicBool,
    close_timed_out: AtomicBool,
    transport_dropped: AtomicBool,
    settled: AtomicBool,
}

impl BrowserExitProbe for State {
    fn generation_matches(&self) -> bool {
        !self.killed.load(Ordering::Acquire)
    }

    fn generation_gone(&self) -> bool {
        self.killed.load(Ordering::Acquire)
    }
}

struct Cleanup(Arc<State>);
impl SessionCleanup for Cleanup {
    fn custody_holder_id(&self) -> Option<&str> {
        Some("isolated-windows-pipe-fixture")
    }

    fn after_reap(&mut self) -> Result<SessionCleanupOutcome, CleanupStage> {
        assert!(self.0.reaped.load(Ordering::Acquire));
        assert!(self.0.transport_dropped.load(Ordering::Acquire));
        self.0.settled.store(true, Ordering::Release);
        Ok(SessionCleanupOutcome::Complete)
    }
}

struct Process {
    pipe: Option<WindowsCdpPipe>,
    state: Arc<State>,
    read: SyncSender<u8>,
    dropping: SyncSender<()>,
    finish_drop: Receiver<()>,
}

impl Process {
    fn pipe(&mut self) -> &mut WindowsCdpPipe {
        self.pipe.as_mut().unwrap()
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.dropping.send(());
        let _ = self.finish_drop.recv_timeout(GUARD);
        // The peer is still open: dropping the armed read must cancel it.
        drop(self.pipe.take());
        self.state.transport_dropped.store(true, Ordering::Release);
    }
}

impl OwnedBrowserProcess for Process {
    fn connection_readiness(&self) -> io::Result<Option<PipeReadiness>> {
        Ok(self.pipe.as_ref().map(WindowsCdpPipe::readiness))
    }

    fn service_connection(&mut self) -> Result<bool, NavigationDriveError> {
        let mut byte = [0];
        match self.pipe().read(&mut byte) {
            Ok(PipeRead::Bytes(1)) => {
                self.read.send(byte[0]).unwrap();
                Ok(true)
            }
            Ok(PipeRead::WouldBlock) => Ok(false),
            _ => Err(NavigationDriveError::Unavailable),
        }
    }

    fn main_frame_url(&mut self, action: &str, _: u64) -> Result<String, NavigationDriveError> {
        let pipe = self.pipe();
        let deadline = Instant::now() + Duration::from_millis(200);
        match action {
            "begin" => pipe.write_frame_until(b"begin\0", deadline).unwrap(),
            "fill" => {
                // The peer stops draining commands after reading `begin`.
                // Verify that even one byte no longer fits before trying close.
                let bytes = [0; 65_536];
                while pipe.write_frame_until(&bytes, deadline).is_ok() {}
                let deadline = Instant::now() + Duration::from_millis(200);
                let error = (0..65_536)
                    .find_map(|_| pipe.write_frame_until(&[0], deadline).err())
                    .expect("the command pipe should be full");
                assert_eq!(error.kind(), io::ErrorKind::TimedOut);
            }
            _ => unreachable!(),
        }
        Ok(String::new())
    }

    fn generation_matches(&self) -> bool {
        self.state.generation_matches()
    }

    fn exit_probe(&self) -> Option<Arc<dyn BrowserExitProbe>> {
        Some(self.state.clone())
    }

    fn request_graceful_termination(&mut self) -> Result<(), ProcessControlFailure> {
        self.request_graceful_termination_with_budget(Duration::from_millis(100))
            .map(|_| ())
    }

    fn request_graceful_termination_with_budget(
        &mut self,
        budget: Duration,
    ) -> Result<Duration, ProcessControlFailure> {
        let deadline = Instant::now() + budget;
        self.pipe()
            .write_frame_until(BROWSER_CLOSE, deadline)
            .map_err(|error| {
                self.state
                    .close_timed_out
                    .store(error.kind() == io::ErrorKind::TimedOut, Ordering::Release);
                ProcessControlFailure::from_io(ProcessControlStep::GracefulCloseRequest, &error)
            })?;
        Ok(deadline.saturating_duration_since(Instant::now()))
    }

    fn wait_for_exit(&mut self, _: Duration) -> Result<bool, ProcessControlFailure> {
        Ok(false)
    }

    fn force_terminate(&mut self) -> Result<(), ProcessControlFailure> {
        self.state.killed.store(true, Ordering::Release);
        Ok(())
    }

    fn wait_until_reaped(&mut self) -> Result<(), ProcessControlFailure> {
        assert!(self.state.killed.load(Ordering::Acquire));
        self.state.reaped.store(true, Ordering::Release);
        Ok(())
    }
}

#[test]
fn windows_cdp_close_joins_the_connection_owner_before_custody_settles() {
    let config = BrowserConfig {
        executable_path: None,
        expected_identity: None,
        launch_handshake_deadline_ms: 1_000,
        termination_grace_period_ms: 100,
        browser_idle_timeout_ms: 1_000,
        browser_exit_observation_deadline_ms: 100,
        navigation_settle_deadline_ms: 1_000,
    };
    let state = Arc::new(State::default());
    let (command, response, mut child_command, mut child_response) =
        PreparedDevToolsPipe::new().unwrap().into_local_test_ends();
    let (read, observed) = mpsc::sync_channel(1);
    let (dropping, drop_started) = mpsc::sync_channel(1);
    let (finish_drop, reached) = mpsc::sync_channel(1);
    let sessions = BrowserSessions::default();
    let route = "windows-transport-fixture";
    assert!(matches!(
        sessions.acquire_launch_slot(route),
        LaunchSlot::Acquired { .. }
    ));
    let (id, _, _) = sessions
        .establish_ready(
            route,
            ProfileDisposition::Durable,
            &config,
            &Clock,
            Box::new(Process {
                pipe: Some(WindowsCdpPipe::new(command, response)),
                state: state.clone(),
                read,
                dropping,
                finish_drop: reached,
            }),
            Box::new(Cleanup(state.clone())),
        )
        .unwrap();
    let cell = sessions.active_cell(route).unwrap().unwrap();
    let mut owner = cell.worker.get().unwrap().clone();
    owner.main_frame_url("begin", 1_000).unwrap();
    let mut begin = [0; 6];
    child_command.read_exact(&mut begin).unwrap();
    assert_eq!(&begin, b"begin\0");

    // No mailbox work follows this response. The owner must wake for the
    // pending read itself rather than waiting for its next foreground call.
    let metrics = owner.metrics();
    std::thread::sleep(Duration::from_millis(50));
    let turns = metrics.idle_turns.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(metrics.idle_turns.load(Ordering::Relaxed), turns);
    child_response.write_all(b"x").unwrap();
    assert_eq!(observed.recv_timeout(GUARD).unwrap(), b'x');
    assert_eq!(metrics.ready_wakes.load(Ordering::Relaxed), 1);

    let started = Instant::now();
    let (tx, done) = mpsc::sync_channel(1);
    std::thread::scope(|scope| {
        let mut filling = owner.clone();
        let (sessions, id, config) = (&sessions, &id, &config);
        scope.spawn(move || {
            filling.main_frame_url("fill", 1_000).unwrap();
            tx.send(sessions.close(route, id, config)).unwrap();
        });
        let entered = drop_started.recv_timeout(GUARD);
        // Release both peers before propagating a failure: even an unbounded
        // close write must not leave a test thread stuck in the kernel.
        if entered.is_err() {
            drop((child_command, child_response));
        }
        entered.expect("close did not reach the owner destructor");
        assert!(state.close_timed_out.load(Ordering::Acquire));
        assert!(state.reaped.load(Ordering::Acquire));
        assert!(!state.settled.load(Ordering::Acquire));
        assert!(matches!(
            sessions.acquire_launch_slot(route),
            LaunchSlot::Occupied { .. }
        ));
        assert!(matches!(
            done.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        finish_drop.send(()).unwrap();
        assert_eq!(done.recv_timeout(GUARD).unwrap()["outcome"], "closed");
    });
    assert!(started.elapsed() < CLOSE_BUDGET);
    assert!(state.settled.load(Ordering::Acquire));
    assert!(!owner.has_unjoined_connection_owner());
}
