//! The macOS browser paths reap a released browser with the bounded
//! `ReleasedChild::reap_exited`, never the unbounded `wait`. They are reached
//! only after the browser was seen to exit or was killed, but if it is still
//! running anyway, the call must give up within the cleanup budget instead of
//! holding its caller, and whatever was holding the profile, until the browser
//! exits by itself.
//!
//! Each test leaves its `/bin/sleep` child running on purpose, because a
//! blocking wait or a signal from the handle's destructor is exactly what the
//! test must rule out. It then kills that exact generation itself; the dead
//! child stays a zombie of this test binary until the binary exits.

use super::*;
use crate::browser_launch::PlatformLaunchError;
use crate::browser_launch_readiness::HandshakeProcess;
use std::os::unix::net::UnixStream;

/// Longer than the two-second reap budget plus scheduling slack, and far
/// shorter than the thirty seconds the child takes to exit by itself.
const BOUNDED: Duration = Duration::from_secs(10);

fn running_child() -> cerebellum_macos::ReleasedChild {
    let (command_child, _command_parent) = UnixStream::pair().expect("command pair");
    let (_response_parent, response_child) = UnixStream::pair().expect("response pair");
    cerebellum_macos::spawn_barred(
        Path::new("/bin/sleep"),
        &[OsString::from("30")],
        &[],
        command_child.as_raw_fd(),
        response_child.as_raw_fd(),
    )
    .expect("spawn sleep fixture")
    .release()
    .expect("release sleep fixture")
}

/// The handle neither waited the child out nor signalled it on drop: the same
/// generation is still running. Then end it, since nothing else will.
fn assert_still_running_then_kill(generation: cerebellum_macos::ProcessGeneration) {
    assert_eq!(
        cerebellum_macos::process_start_time_micros(generation.pid),
        Some(generation.start_time_micros),
        "the reap path signalled the child instead of leaving it alone"
    );
    assert_eq!(
        cerebellum_macos::terminate_exact_generation(generation),
        Ok(cerebellum_macos::TerminationOutcome::Signalled)
    );
}

#[test]
fn a_failed_handshake_reaps_an_exited_child_with_the_bounded_reap() {
    let child = running_child();
    let generation = child.generation();
    let started = Instant::now();

    let result = HandshakeProcess::wait_and_reap(child);

    assert!(
        started.elapsed() < BOUNDED,
        "the handshake reap waited {:?} on a running child",
        started.elapsed()
    );
    assert_eq!(result, Err(PlatformLaunchError::ProcessControl));
    assert_still_running_then_kill(generation);
}

#[test]
fn a_session_reap_after_exit_uses_the_bounded_reap() {
    assert_session_reap_times_out(false);
}

/// The macOS shutdown killer only sends a signal, so its record that the
/// browser is dead must not turn a reap that timed out into a reaped browser.
#[test]
fn a_session_reap_after_the_shutdown_kill_still_reports_a_timeout() {
    assert_session_reap_times_out(true);
}

fn assert_session_reap_times_out(shutdown_killed: bool) {
    let child = running_child();
    let generation = child.generation();
    let mut process = ProductionProcess {
        process: Some(child),
        driver: None,
        reaped: false,
        shutdown_kill: Arc::new(ShutdownKillState {
            dead: AtomicBool::new(shutdown_killed),
        }),
    };
    let started = Instant::now();

    let failure = process
        .wait_until_reaped()
        .expect_err("a running child cannot be reaped");

    assert!(
        started.elapsed() < BOUNDED,
        "the session reap waited {:?} on a running child",
        started.elapsed()
    );
    assert_eq!(failure.step, ProcessControlStep::ReapWait);
    assert_eq!(failure.error_kind, Some(io::ErrorKind::TimedOut));
    assert!(!process.reaped, "a timed-out reap was recorded as reaped");
    assert!(process.process.is_none(), "the handle was not consumed");
    // With the handle gone and nothing reaped, a retried reap or kill must
    // still fail rather than report the browser finished.
    assert!(process.wait_until_reaped().is_err());
    assert!(process.force_terminate().is_err());
    assert!(!process.reaped);
    drop(process);
    assert_still_running_then_kill(generation);
}
