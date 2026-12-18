//! One process-wide guard between consuming the exit status of one of the
//! launcher's own children and an independent, generation-checked `SIGKILL`.
//!
//! A pid identifies a process only until its parent reaps it; after the reap
//! the kernel may hand that pid to an unrelated program. A termination that
//! reads the pid's start time, finds the generation it expects and then
//! signals is therefore only safe if no reap of that pid can happen between
//! the read and the signal. Every nonblocking `waitpid` in `launch` that can
//! consume a child's status takes this guard, and so does the termination,
//! for the read and the signal together. Whichever runs first finishes before
//! the other starts: a termination that wins signals a child that is at worst
//! an unreaped zombie, and one that loses reads the pid as gone or replaced
//! and signals nothing.
//!
//! The guard is held only for one such short step and never across a
//! blocking wait, a sleep or a call back into the caller. A deliberate wait
//! for a running child blocks on an exit notification with the guard
//! released, so another thread can still terminate that child, and reaps
//! under the guard only once the child has exited.
//!
//! This covers only reaps made through these paths in this process. It says
//! nothing about processes that are not the launcher's own children.
//!
//! The decisions make no system calls of their own, so their tests run on
//! every host with each call scripted; `launch` supplies the real calls on
//! macOS.

use std::ffi::c_int;
use std::io;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use crate::barred_cleanup::ProcessControlError;
use crate::released_cleanup::GenerationReading;

/// The guard that every child-status reap and every generation-checked
/// termination in `launch` share.
pub(crate) static CHILD_STATUS: Mutex<()> = Mutex::new(());

/// The first pause between nonblocking reaps once no exit notification is
/// left to wait for: the child has exited but its status is not waitable yet,
/// or the notification could not be set up or read.
pub(crate) const FIRST_REAP_PACE: Duration = Duration::from_millis(1);

/// The longest pause between those reaps. Each pause doubles up to this, so a
/// child that is still running when notification is unavailable costs a few
/// calls a second rather than a busy loop.
pub(crate) const MAX_REAP_PACE: Duration = Duration::from_millis(100);

/// Run one short, nonblocking step while holding `lock`.
///
/// The step must not block, sleep or call back into code outside this crate.
/// A poisoned guard is still used: it protects no data, only ordering.
pub(crate) fn exclusively<T>(lock: &Mutex<()>, step: impl FnOnce() -> T) -> T {
    let _held = lock.lock().unwrap_or_else(PoisonError::into_inner);
    step()
}

/// The two kernel calls a generation-checked termination makes.
pub(crate) trait ExactSignalCalls {
    /// What the kernel says now holds the recorded pid.
    fn read_generation(&mut self) -> GenerationReading;
    /// Send `SIGKILL` to the recorded pid.
    fn send_kill(&mut self) -> Result<(), io::ErrorKind>;
}

/// Signal the recorded generation only if it still holds its pid, with the
/// read and the signal under `lock` together.
///
/// `Ok(true)` when the signal was sent, `Ok(false)` when the generation had
/// already exited or the pid now names another process. An unreadable start
/// time refuses with `GenerationChanged` rather than reading as "gone": not
/// knowing whether this is the same process is not knowing that it is not.
pub(crate) fn signal_exact_generation(
    lock: &Mutex<()>,
    calls: &mut impl ExactSignalCalls,
) -> Result<bool, ProcessControlError> {
    exclusively(lock, || {
        match calls.read_generation() {
            GenerationReading::Exact => {}
            GenerationReading::Absent | GenerationReading::Replaced => return Ok(false),
            GenerationReading::Unreadable => return Err(ProcessControlError::GenerationChanged),
        }
        if calls.send_kill().is_ok() {
            return Ok(true);
        }
        // A signal that fails because the process left in the meantime is the
        // outcome wanted, not a failure.
        match calls.read_generation() {
            GenerationReading::Absent | GenerationReading::Replaced => Ok(false),
            GenerationReading::Exact | GenerationReading::Unreadable => {
                Err(ProcessControlError::Signal(io::ErrorKind::Other))
            }
        }
    })
}

/// What a blocking wait for a child's exit notification ended with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExitNotice {
    /// The kernel reported the child's exit, or the child had already exited
    /// when the notification was set up.
    Exited,
    /// A signal interrupted the wait; the notification is still armed.
    Interrupted,
    /// No notification can be waited for: it could not be set up, or the wait
    /// failed or returned without one.
    Unavailable,
}

/// The calls a deliberate, unbounded wait for one owned child makes.
pub(crate) trait DeliberateWaitCalls {
    /// One `waitpid(pid, WNOHANG)`: `Ok(Some(status))` when it reaped the
    /// child, `Ok(None)` while the child has no status to collect. The caller
    /// holds the guard around it.
    fn try_reap(&mut self) -> Result<Option<c_int>, io::ErrorKind>;
    /// Block with no deadline until the kernel reports the child's exit. The
    /// guard is not held.
    fn await_exit(&mut self) -> ExitNotice;
    /// Sleep for `duration`. The guard is not held.
    fn pause(&mut self, duration: Duration);
}

/// Wait for the child to exit, then reap it; returns its raw `waitpid` status.
///
/// Each reap is one nonblocking `waitpid` under `lock`. While the child is
/// running the wait blocks on its exit notification with the lock released,
/// so it costs nothing while idle and never holds back a termination. Once
/// the notification has arrived, or when there is none to wait for, reaps are
/// paced by a doubling pause rather than repeated at once, which covers both
/// the short gap between an exit and its status becoming waitable and a host
/// where the notification is unavailable. An interrupted reap or wait is
/// simply retried; any other reap error ends the wait with that error.
pub(crate) fn wait_for_status(
    lock: &Mutex<()>,
    calls: &mut impl DeliberateWaitCalls,
) -> Result<c_int, io::ErrorKind> {
    let mut watching = true;
    let mut pace = FIRST_REAP_PACE;
    loop {
        match exclusively(lock, || calls.try_reap()) {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(io::ErrorKind::Interrupted) => continue,
            Err(error) => return Err(error),
        }
        if watching {
            match calls.await_exit() {
                ExitNotice::Exited => {
                    // The notification fires once; from here on, pace.
                    watching = false;
                    continue;
                }
                ExitNotice::Interrupted => continue,
                ExitNotice::Unavailable => watching = false,
            }
        }
        calls.pause(pace);
        pace = (pace * 2).min(MAX_REAP_PACE);
    }
}

#[cfg(test)]
mod tests;
