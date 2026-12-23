//! Bounded release and termination of a barred target before it runs.
//!
//! A barred target is the launcher's suspended direct child. A second direct
//! child, its guardian, resumes or kills it on one command byte read from a
//! pipe whose write end only the launcher holds. Every command waits for the
//! guardian to answer, and the caller is usually holding something until it
//! returns, such as a capture profile slot, so a guardian that never answers
//! (stopped, for example) must not hold it forever.
//!
//! Each command therefore runs against one absolute deadline. The guardian
//! gets the first part of it to answer. If it is still running then, the rest
//! is spent containing it: signal the guardian and target to stop, confirm
//! the guardian is gone, and only then reap the target.
//! The order matters because the guardian holds the target's PID. Until the
//! launcher reaps the target that PID cannot be reused, so a guardian still
//! alive after that reap could signal an unrelated process that took it.
//!
//! A command that runs out of time, or whose kill of the target is refused,
//! is a failure. It never means the target did not start or that either child
//! was reaped. A child it gave up on while still provably the launcher's own
//! and unreaped is handed to the late collector in `late_reap`, which from
//! then on is its only waiter; the command itself never waits or signals
//! again.
//!
//! The decisions here make no system calls of their own, so their tests run on
//! every host with each call scripted; `launch` supplies the real calls on
//! macOS.

use std::ffi::c_int;
use std::io;
use std::time::{Duration, Instant};

/// The longest one command to a barred target may take, from the command
/// write to the last reap, including any containment of a stalled guardian.
pub(crate) const BARRED_CLEANUP_BUDGET: Duration = Duration::from_secs(2);

/// The end of the budget held back for containing a guardian that has not
/// answered. A guardian answers within milliseconds unless something stopped
/// it, so giving up on it this early costs nothing in the normal case.
pub(crate) const GUARDIAN_CONTAINMENT_RESERVE: Duration = Duration::from_millis(500);

/// The longest single pause between two non-blocking reap attempts.
pub(crate) const REAP_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// Failures while controlling or reaping an exact process generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessControlError {
    AlreadyReleased,
    GenerationChanged,
    Signal(io::ErrorKind),
    /// The guardian exited without releasing, carrying its reason in the code.
    ///
    /// See the `GUARDIAN_*` constants in the launch module: the value
    /// distinguishes a launcher that died, a command byte that was not the
    /// release byte, and a read that failed outright, so an intermittent
    /// failure names its own branch rather than requiring a theory.
    GuardianExited(c_int),
    Reap(io::ErrorKind),
}

/// Reading the time and waiting, kept apart from the process calls so every
/// bounded wait shares one polling loop.
pub(crate) trait Clock {
    fn now(&mut self) -> Instant;
    fn pause(&mut self, duration: Duration);
}

/// Repeat `attempt` until it yields a value or `deadline` passes.
///
/// `Ok(None)` means "not yet" and is followed by a short pause. An interrupted
/// attempt is retried at once, but only after checking the deadline, so a
/// stream of interruptions cannot extend the wait. Any other error ends the
/// wait at once. At least one attempt is made even when the deadline has
/// already passed. Running out of time is reported as `TimedOut`, which says
/// nothing about whether the awaited event happens later.
pub(crate) fn poll_by<C: Clock, T>(
    calls: &mut C,
    deadline: Instant,
    mut attempt: impl FnMut(&mut C) -> Result<Option<T>, io::ErrorKind>,
) -> Result<T, io::ErrorKind> {
    loop {
        let interrupted = match attempt(calls) {
            Ok(Some(value)) => return Ok(value),
            Ok(None) => false,
            Err(io::ErrorKind::Interrupted) => true,
            Err(kind) => return Err(kind),
        };
        let now = calls.now();
        if now >= deadline {
            return Err(io::ErrorKind::TimedOut);
        }
        if !interrupted {
            calls.pause(REAP_POLL_INTERVAL.min(deadline - now));
        }
    }
}

/// Reap one owned PID with `poll_by` until `deadline`, and hand it to the late
/// collector through `defer` if time runs out after an attempt found it
/// still unreaped.
///
/// That attempt is the evidence that the PID is still this launcher's own
/// unreaped child, so no other process can hold it and nothing else will wait
/// for it. Interruptions alone prove nothing, and any other failure, such as
/// `ECHILD`, means the PID may no longer be ours, so neither is handed off.
/// The result is unchanged by a hand-off: a timeout is still a timeout.
pub(crate) fn reap_or_defer<C: Clock>(
    calls: &mut C,
    deadline: Instant,
    mut try_reap: impl FnMut(&mut C) -> Result<bool, io::ErrorKind>,
    defer: impl FnOnce(&mut C),
) -> Result<(), io::ErrorKind> {
    let mut seen_unreaped = false;
    let result = poll_by(calls, deadline, |calls| {
        let attempt = try_reap(calls);
        seen_unreaped |= attempt == Ok(false);
        attempt.map(|reaped| reaped.then_some(()))
    });
    if result == Err(io::ErrorKind::TimedOut) && seen_unreaped {
        defer(calls);
    }
    result
}

/// The calls made on the barred target, the launcher's own direct child,
/// which no one else reaps. While it is unreaped its PID cannot be reused.
pub(crate) trait TargetCalls: Clock {
    /// Send `SIGKILL` to the target's PID.
    fn kill_target(&mut self) -> Result<(), io::ErrorKind>;
    /// One `waitpid(target, WNOHANG)`: `Ok(true)` when it reaped the target,
    /// `Ok(false)` while the target has not exited.
    fn try_reap_target(&mut self) -> Result<bool, io::ErrorKind>;
    /// Hand the target alone to the late collector, which becomes its only
    /// waiter. Made at most once per command, only once no live guardian can
    /// signal the target any more, and only after a reap attempt found the
    /// target still unreaped: when the reap budget ran out, or right after a
    /// refused kill.
    fn defer_target_reap(&mut self);
}

/// The calls made on a barred target's guardian and its command pipe.
pub(crate) trait GuardedCalls: TargetCalls {
    /// Whether the launcher still holds the command pipe. A barred target is
    /// commanded at most once, so a closed pipe means a command already ran.
    fn holds_command(&self) -> bool;
    /// One `write` of the command byte, reporting `Interrupted` for `EINTR`.
    /// The guardian reads one byte from a fresh, otherwise empty pipe, so the
    /// write itself does not wait for room.
    fn write_command(&mut self, byte: u8) -> Result<(), io::ErrorKind>;
    /// Close the launcher's end of the command pipe. A guardian that has not
    /// read a command then reads end-of-file, kills the target and exits.
    fn close_command(&mut self);
    /// One `waitpid(guardian, WNOHANG)`: `Ok(Some(status))` with the raw wait
    /// status when it reaped the guardian, `Ok(None)` while the guardian is
    /// still the launcher's own unreaped, running child.
    fn try_reap_guardian(&mut self) -> Result<Option<c_int>, io::ErrorKind>;
    /// Send `SIGKILL` to the guardian's PID.
    fn kill_guardian(&mut self) -> Result<(), io::ErrorKind>;
    /// Hand the guardian and its target together to the late collector,
    /// which reaps the guardian first and only then the target. Made at most
    /// once per command, only for a guardian a reap attempt found still
    /// running and that no reap has since confirmed gone.
    fn defer_pair_reap(&mut self);
}

/// What the launcher tells the guardian to do with the suspended target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GuardianCommand {
    /// Resume the target.
    Release,
    /// Kill the target.
    Terminate,
}

impl GuardianCommand {
    /// The byte the guardian reads for this command.
    fn byte(self) -> u8 {
        match self {
            Self::Release => b'R',
            Self::Terminate => b'T',
        }
    }
}

/// Send one command to a barred target's guardian and settle both children
/// within `BARRED_CLEANUP_BUDGET`.
///
/// `Ok` means the command is known to have been carried out: for a release,
/// the guardian resumed the target and exited, leaving the target running and
/// unreaped for the caller; for a termination, the target was killed and both
/// children were reaped. Every error is a failure whose cleanup may be
/// incomplete, and a second command on the same pipe is refused at once with
/// `AlreadyReleased`, spending no time.
pub(crate) fn command_barred_target(
    calls: &mut impl GuardedCalls,
    command: GuardianCommand,
) -> Result<(), ProcessControlError> {
    command_barred_target_within(calls, command, |_| BARRED_CLEANUP_BUDGET)
}

/// [`command_barred_target`] for a caller that has until `end` only.
///
/// When that is less than `BARRED_CLEANUP_BUDGET`, the guardian has three
/// quarters of the time to answer, as it has of the whole budget, and the rest
/// is for stopping it. A child that can't be reaped by `end` is left to the
/// collector thread in `late_reap`.
pub(crate) fn command_barred_target_until(
    calls: &mut impl GuardedCalls,
    command: GuardianCommand,
    end: Instant,
) -> Result<(), ProcessControlError> {
    command_barred_target_within(calls, command, |now| end.saturating_duration_since(now))
}

fn command_barred_target_within(
    calls: &mut impl GuardedCalls,
    command: GuardianCommand,
    left: impl FnOnce(Instant) -> Duration,
) -> Result<(), ProcessControlError> {
    if !calls.holds_command() {
        return Err(ProcessControlError::AlreadyReleased);
    }
    let started = calls.now();
    let budget = left(started).min(BARRED_CLEANUP_BUDGET);
    let deadline = started + budget;
    let answer_by = deadline - GUARDIAN_CONTAINMENT_RESERVE.min(budget / 4);
    let written = poll_by(calls, answer_by, |calls| {
        calls.write_command(command.byte()).map(Some)
    });
    calls.close_command();

    // A reap attempt that found the guardian still running is the evidence
    // that its PID is still the launcher's own child, which is what makes
    // signalling it safe. Interruptions alone prove nothing.
    let mut seen_running = false;
    let guardian = poll_by(calls, answer_by, |calls| {
        let attempt = calls.try_reap_guardian();
        seen_running |= attempt == Ok(None);
        attempt
    });
    let status = match guardian {
        Ok(status) => status,
        Err(io::ErrorKind::TimedOut) if seen_running => {
            contain_stalled_guardian(calls, deadline);
            // Reported as a timeout even when containment succeeded: the
            // command was not carried out as asked, and the caller must not
            // read this as a release or as a proven clean termination.
            return Err(ProcessControlError::Reap(io::ErrorKind::TimedOut));
        }
        // The guardian is missing, already reaped by someone else, or its
        // state could not be read. Its PID, and so the target's, may no
        // longer be this launcher's, so nothing is signalled or reaped.
        Err(kind) => return Err(ProcessControlError::Reap(kind)),
    };

    match (command, written, status) {
        (GuardianCommand::Release, Ok(()), 0) => Ok(()),
        // The guardian killed the target before exiting zero, so the target
        // is dying rather than suspended and only needs reaping.
        (GuardianCommand::Terminate, Ok(()), 0) => reap_target_by(calls, deadline),
        // The guardian exited without showing it carried out the command.
        // It can no longer signal anything, so the launcher kills and reaps
        // its own unreaped target itself.
        (command, written, status) => {
            let contained = kill_and_reap_target(calls, deadline);
            match command {
                GuardianCommand::Terminate => contained,
                GuardianCommand::Release => {
                    contained?;
                    // Prefer the guardian's recorded reason over the write's
                    // symptom: a failed write means the guardian had already
                    // exited, and its exit code says why.
                    Err(match written {
                        Err(kind) if status == 0 => ProcessControlError::Signal(kind),
                        _ => ProcessControlError::GuardianExited(exit_code(status)),
                    })
                }
            }
        }
    }
}

/// Kill and reap a suspended target that no guardian watches yet, such as
/// after the guardian could not be created, within `BARRED_CLEANUP_BUDGET`.
pub(crate) fn kill_and_reap_unguarded_target(
    calls: &mut impl TargetCalls,
) -> Result<(), ProcessControlError> {
    let deadline = calls.now() + BARRED_CLEANUP_BUDGET;
    kill_and_reap_target(calls, deadline)
}

/// Contain a guardian that reap attempts found still running at the end of
/// its answer time.
///
/// The launcher never sends a resume signal here. The guardian may already
/// have sent one. The target is reaped only once the guardian's own exit has been
/// confirmed, so its PID is never released while the guardian could still
/// signal it. Nothing here reports success: the caller fails either way.
///
/// A guardian not confirmed gone by the deadline is still the launcher's own
/// unreaped child, as the earlier reap attempt that found it running showed,
/// so it goes to the late collector together with its target, in that order.
/// A reap that fails outright, such as with `ECHILD`, leaves both PIDs
/// unproven, and neither is handed off.
fn contain_stalled_guardian(calls: &mut impl GuardedCalls, deadline: Instant) {
    let guardian_signalled = calls.kill_guardian().is_ok();
    // The target is still the launcher's unreaped direct child, so its PID
    // cannot have been reused.
    let _ = calls.kill_target();
    if !guardian_signalled {
        calls.defer_pair_reap();
        return;
    }
    match poll_by(calls, deadline, |calls| calls.try_reap_guardian()) {
        Ok(_) => {
            let _ = reap_target_by(calls, deadline);
        }
        Err(io::ErrorKind::TimedOut) => calls.defer_pair_reap(),
        Err(_) => {}
    }
}

/// Kill the launcher's own target and reap it by `deadline`. Only for a target
/// no live guardian can signal any more.
///
/// A refused signal leaves the target possibly suspended for good, so it gets
/// one non-blocking reap and no wait, and the refusal is still reported. If
/// that reap finds the target still unreaped, it is still the launcher's own
/// child, so it goes to the late collector rather than being left with no
/// waiter. An interrupted or failed reap proves nothing and hands nothing off.
fn kill_and_reap_target(
    calls: &mut impl TargetCalls,
    deadline: Instant,
) -> Result<(), ProcessControlError> {
    match calls.kill_target() {
        Ok(()) => reap_target_by(calls, deadline),
        Err(kind) => {
            if calls.try_reap_target() == Ok(false) {
                calls.defer_target_reap();
            }
            Err(ProcessControlError::Signal(kind))
        }
    }
}

/// Reap the target by `deadline`, handing it to the late collector if it is
/// still unreaped then. Only for a target no live guardian can signal any more.
fn reap_target_by(
    calls: &mut impl TargetCalls,
    deadline: Instant,
) -> Result<(), ProcessControlError> {
    reap_or_defer(
        calls,
        deadline,
        |calls| calls.try_reap_target(),
        |calls| calls.defer_target_reap(),
    )
    .map_err(ProcessControlError::Reap)
}

/// The exit code inside a `waitpid` status.
///
/// A normal exit packs the code into the high byte of the low 16 bits. A status
/// that does not describe a normal exit -- a signalled or stopped child -- has
/// no exit code, and is reported as the raw value negated so it cannot be
/// mistaken for one. Reporting the raw status instead would turn a guardian
/// that exited 102 into 26112, a number that looks like corruption and hides
/// the reason the guardian went to the trouble of recording.
pub(crate) fn exit_code(status: c_int) -> c_int {
    const WAIT_STATUS_MASK: c_int = 0x7f;
    if status & WAIT_STATUS_MASK == 0 {
        (status >> 8) & 0xff
    } else {
        -status
    }
}

#[cfg(test)]
mod tests;
