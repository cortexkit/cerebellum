//! Bounded cleanup of a released target: the launcher's direct child after its
//! guardian resumed it.
//!
//! The caller is usually holding something until a cleanup returns, such as a
//! profile slot, so each cleanup reaps against one deadline. A child still
//! unreaped at that deadline, or left running because it could not be
//! signalled or its generation could not be read, but shown by a reap attempt
//! to be the launcher's own, is handed to the late collector in `late_reap`,
//! which from then on is its only waiter; the handle never signals or waits
//! for it again, and the cleanup still reports its failure.
//!
//! The decisions make no system calls of their own, so their tests run on
//! every host with each call scripted; `launch` supplies the real calls on
//! macOS.

use std::io;
use std::time::{Duration, Instant};

use crate::barred_cleanup::{reap_or_defer, Clock, ProcessControlError};

/// The longest one cleanup of a released child may spend reaping it.
///
/// The caller is usually holding something until cleanup ends, such as a
/// profile slot, so a child that will not exit must not hold it forever.
/// After a `SIGKILL` the kernel normally makes the child reapable within
/// milliseconds; the budget only bounds the case where it does not.
pub(crate) const RELEASED_CHILD_CLEANUP_BUDGET: Duration = Duration::from_secs(2);

/// What the kernel says now holds a released child's pid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GenerationReading {
    /// The recorded generation still holds the pid.
    Exact,
    /// No process holds the pid: the child has exited and is at most a zombie
    /// waiting for this launcher to reap it.
    Absent,
    /// A different process holds the pid, so the child was reaped by someone
    /// else and the pid may now belong to another child of this launcher.
    Replaced,
    /// The start time could not be read, so nothing is known about the pid.
    Unreadable,
}

/// The kernel calls that cleaning up one released child makes.
///
/// A seam so tests can make each call stall, fail or be interrupted on demand,
/// which a real child cannot be made to do reliably.
pub(crate) trait OwnedChildCalls: Clock {
    fn read_generation(&mut self) -> GenerationReading;
    /// Send `SIGKILL` to the owned pid.
    fn send_kill(&mut self) -> Result<(), io::ErrorKind>;
    /// One `waitpid(pid, WNOHANG)`: `Ok(true)` when it reaped the child,
    /// `Ok(false)` when the child has not exited yet.
    fn try_reap(&mut self) -> Result<bool, io::ErrorKind>;
    /// Hand the owned pid to the late collector, which becomes its only
    /// waiter. Made at most once per handle, only after a reap attempt found
    /// the child still unreaped: when a bounded reap ran out of time, or when
    /// the child could not be signalled or its generation could not be read.
    fn defer_reap(&mut self);
}

/// Whether a released child has been reaped, and whether its one cleanup
/// attempt has been used up.
#[derive(Debug, Default)]
pub(crate) struct ReapState {
    reaped: bool,
    /// Set by the first bounded reap or termination, whatever its result,
    /// so a failed or timed-out attempt is not followed by a second budget
    /// when the handle is dropped.
    cleanup_spent: bool,
}

impl ReapState {
    /// Whether this handle has reaped its child. A reaped child no longer
    /// owns its pid, so the handle must not wait for or signal that pid again.
    pub(crate) fn is_reaped(&self) -> bool {
        self.reaped
    }

    /// Record a reap the handle made itself, outside these cleanups.
    pub(crate) fn note_reaped(&mut self) {
        self.reaped = true;
    }

    /// Run the caller's unbounded blocking wait, unless the child is already
    /// reaped: then the pid may name another child of this launcher, so the
    /// wait is skipped and reports success, since the child did exit. A failed
    /// wait leaves the drop cleanup in place, and nothing here hands the child
    /// to the late collector: whoever blocks here is the child's waiter.
    pub(crate) fn wait(
        &mut self,
        block: impl FnOnce() -> Result<(), ProcessControlError>,
    ) -> Result<(), ProcessControlError> {
        if self.reaped {
            return Ok(());
        }
        let result = block();
        if result.is_ok() {
            self.reaped = true;
        }
        result
    }

    pub(crate) fn reap_exited(
        &mut self,
        calls: &mut impl OwnedChildCalls,
    ) -> Result<(), ProcessControlError> {
        self.cleanup_spent = true;
        if self.reaped {
            return Ok(());
        }
        let deadline = calls.now() + RELEASED_CHILD_CLEANUP_BUDGET;
        let result = reap_by(calls, deadline);
        self.reaped = result.is_ok();
        result
    }

    pub(crate) fn terminate(
        &mut self,
        calls: &mut impl OwnedChildCalls,
    ) -> Result<(), ProcessControlError> {
        self.cleanup_spent = true;
        if self.reaped {
            // An already reaped child no longer owns its pid, so there is
            // nothing this handle may signal.
            return Err(ProcessControlError::GenerationChanged);
        }
        let (result, reaped) = terminate_then_reap(calls);
        self.reaped = reaped;
        result
    }

    pub(crate) fn drop_cleanup(&mut self, calls: &mut impl OwnedChildCalls) {
        if self.reaped || self.cleanup_spent {
            return;
        }
        self.cleanup_spent = true;
        self.reaped = terminate_then_reap(calls).1;
    }
}

/// Kill the released child if its exact generation still holds the pid, then
/// reap it by one deadline. Returns the result and whether the child was
/// reaped, which can be true even when the result is an error.
///
/// Nothing is signalled unless the generation reads as exact. When it cannot
/// be read, or the signal is refused, the child may still be running, so it
/// gets one non-blocking reap attempt and no wait, and goes to the late
/// collector if that attempt finds it still unreaped.
fn terminate_then_reap(
    calls: &mut impl OwnedChildCalls,
) -> (Result<(), ProcessControlError>, bool) {
    let deadline = calls.now() + RELEASED_CHILD_CLEANUP_BUDGET;
    match calls.read_generation() {
        GenerationReading::Exact => match calls.send_kill() {
            Ok(()) => {
                let result = reap_by(calls, deadline);
                let reaped = result.is_ok();
                (result, reaped)
            }
            Err(kind) => (Err(ProcessControlError::Signal(kind)), reap_once(calls)),
        },
        // The child has already exited, so reaping it waits on no live process.
        // Still reported as a changed generation, because it was not this call
        // that ended it.
        GenerationReading::Absent => {
            let reaped = reap_by(calls, deadline).is_ok();
            (Err(ProcessControlError::GenerationChanged), reaped)
        }
        // Not even a non-blocking reap: the pid may now name a different child
        // of this launcher, and reaping that one would take its exit status
        // from whoever owns it.
        GenerationReading::Replaced => (Err(ProcessControlError::GenerationChanged), false),
        GenerationReading::Unreadable => (
            Err(ProcessControlError::GenerationChanged),
            reap_once(calls),
        ),
    }
}

/// One non-blocking reap of a child that may still be running, with no wait,
/// reporting whether it reaped the child.
///
/// The handle has not reaped its child, so a reap that finds the pid still
/// unreaped proves the child is still the launcher's own: no other process
/// can hold its pid until it is reaped. Such a child goes to the late
/// collector rather than being left with no waiter. An interrupted or failed
/// reap proves nothing and hands nothing off.
fn reap_once(calls: &mut impl OwnedChildCalls) -> bool {
    match calls.try_reap() {
        Ok(true) => true,
        Ok(false) => {
            calls.defer_reap();
            false
        }
        Err(_) => false,
    }
}

/// Reap the owned pid with `WNOHANG` until it is reaped or `deadline` passes,
/// handing it to the late collector if a reap attempt found it still unreaped
/// and the deadline then passed.
///
/// Makes at least one attempt even when the deadline has already passed. An
/// interrupted attempt is retried at once, but only after checking the
/// deadline, so a stream of interruptions cannot extend the wait.
fn reap_by(calls: &mut impl OwnedChildCalls, deadline: Instant) -> Result<(), ProcessControlError> {
    reap_or_defer(
        calls,
        deadline,
        |calls| calls.try_reap(),
        |calls| calls.defer_reap(),
    )
    .map_err(ProcessControlError::Reap)
}

#[cfg(test)]
mod released_reap_tests;
