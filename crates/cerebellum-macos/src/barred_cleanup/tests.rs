//! Commands to a barred target, driven through scripted calls so a stalled,
//! missing or interrupted guardian happens on demand and every call the
//! launcher makes, and when it makes it, can be checked.

use super::*;
use std::collections::VecDeque;

use super::GuardianCommand::{Release, Terminate};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Call {
    Write(u8),
    Close,
    ReapGuardian,
    KillGuardian,
    KillTarget,
    ReapTarget,
    Pause(Duration),
}

/// The raw wait status of a child killed by `SIGKILL`.
const KILLED_STATUS: c_int = 9;

/// The raw wait status of a child that exited with `code`.
fn exited(code: c_int) -> c_int {
    code << 8
}

/// Scripted answers on a clock that moves only when the launcher looks at it
/// or pauses: each reading advances it one millisecond, standing in for the
/// time real calls take, and a pause advances it by the pause.
struct Script {
    command_held: bool,
    /// The answer to every write of the command byte.
    write: Result<(), io::ErrorKind>,
    /// Guardian reap answers used first, in order.
    guardian: VecDeque<Result<Option<c_int>, io::ErrorKind>>,
    /// Every later guardian reap answer until the guardian is killed.
    guardian_alive: Result<Option<c_int>, io::ErrorKind>,
    /// Every later guardian reap answer once the guardian has been killed.
    guardian_killed: Result<Option<c_int>, io::ErrorKind>,
    kill_guardian: Result<(), io::ErrorKind>,
    /// Target reap answers until the launcher kills the target.
    target_alive: Result<bool, io::ErrorKind>,
    /// Target reap answers once the launcher has killed the target.
    target_killed: Result<bool, io::ErrorKind>,
    kill_target: Result<(), io::ErrorKind>,
    guardian_signalled: bool,
    target_signalled: bool,
    start: Instant,
    elapsed: Duration,
    calls: Vec<Call>,
    /// When the guardian was first signalled, measured on the scripted clock.
    guardian_signalled_at: Option<Duration>,
}

impl Script {
    /// A guardian that is running at the first reap attempt and exits with
    /// the raw `status` by the second, and a target that stays suspended
    /// until the launcher kills it.
    fn answering(status: c_int) -> Self {
        Self {
            command_held: true,
            write: Ok(()),
            guardian: VecDeque::from([Ok(None)]),
            guardian_alive: Ok(Some(status)),
            guardian_killed: Ok(Some(KILLED_STATUS)),
            kill_guardian: Ok(()),
            target_alive: Ok(false),
            target_killed: Ok(true),
            kill_target: Ok(()),
            guardian_signalled: false,
            target_signalled: false,
            start: Instant::now(),
            elapsed: Duration::ZERO,
            calls: Vec::new(),
            guardian_signalled_at: None,
        }
    }

    /// A guardian that never answers, as when something stopped it, but dies
    /// when killed; the target stays suspended until the launcher kills it.
    fn stalled() -> Self {
        let mut script = Self::answering(0);
        script.guardian.clear();
        script.guardian_alive = Ok(None);
        script
    }

    fn count(&self, call: Call) -> usize {
        self.calls.iter().filter(|made| **made == call).count()
    }

    fn first(&self, call: Call) -> Option<usize> {
        self.calls.iter().position(|made| *made == call)
    }

    fn last(&self, call: Call) -> Option<usize> {
        self.calls.iter().rposition(|made| *made == call)
    }

    fn pauses(&self) -> usize {
        self.calls
            .iter()
            .filter(|call| matches!(call, Call::Pause(_)))
            .count()
    }

    fn signals(&self) -> usize {
        self.count(Call::KillGuardian) + self.count(Call::KillTarget)
    }

    /// The whole command fits in one budget, give or take the last pause and
    /// the scripted clock's own millisecond steps.
    fn assert_within_one_budget(&self) {
        assert!(
            self.elapsed <= BARRED_CLEANUP_BUDGET + 2 * REAP_POLL_INTERVAL,
            "took {:?}",
            self.elapsed
        );
    }
}

impl Clock for Script {
    fn now(&mut self) -> Instant {
        self.elapsed += Duration::from_millis(1);
        self.start + self.elapsed
    }

    fn pause(&mut self, duration: Duration) {
        self.calls.push(Call::Pause(duration));
        self.elapsed += duration;
    }
}

impl TargetCalls for Script {
    fn kill_target(&mut self) -> Result<(), io::ErrorKind> {
        self.calls.push(Call::KillTarget);
        self.target_signalled |= self.kill_target.is_ok();
        self.kill_target
    }

    fn try_reap_target(&mut self) -> Result<bool, io::ErrorKind> {
        self.calls.push(Call::ReapTarget);
        if self.target_signalled {
            self.target_killed
        } else {
            self.target_alive
        }
    }
}

impl GuardedCalls for Script {
    fn holds_command(&self) -> bool {
        self.command_held
    }

    fn write_command(&mut self, byte: u8) -> Result<(), io::ErrorKind> {
        self.calls.push(Call::Write(byte));
        self.write
    }

    fn close_command(&mut self) {
        self.calls.push(Call::Close);
        self.command_held = false;
    }

    fn try_reap_guardian(&mut self) -> Result<Option<c_int>, io::ErrorKind> {
        self.calls.push(Call::ReapGuardian);
        match self.guardian.pop_front() {
            Some(answer) => answer,
            None if self.guardian_signalled => self.guardian_killed,
            None => self.guardian_alive,
        }
    }

    fn kill_guardian(&mut self) -> Result<(), io::ErrorKind> {
        self.calls.push(Call::KillGuardian);
        self.guardian_signalled_at.get_or_insert(self.elapsed);
        self.guardian_signalled |= self.kill_guardian.is_ok();
        self.kill_guardian
    }
}

#[test]
fn a_release_the_guardian_carries_out_signals_and_reaps_nothing() {
    let mut script = Script::answering(0);

    assert_eq!(command_barred_target(&mut script, Release), Ok(()));

    assert_eq!(script.calls[..2], [Call::Write(b'R'), Call::Close]);
    assert_eq!(script.count(Call::ReapGuardian), 2);
    assert_eq!(script.signals(), 0);
    assert_eq!(script.count(Call::ReapTarget), 0, "a released target runs");
    assert!(!script.command_held);
}

#[test]
fn a_termination_the_guardian_carries_out_reaps_the_target_after_the_guardian() {
    let mut script = Script::answering(0);
    // The guardian killed the target before it exited.
    script.target_alive = Ok(true);

    assert_eq!(command_barred_target(&mut script, Terminate), Ok(()));

    assert_eq!(script.calls[..2], [Call::Write(b'T'), Call::Close]);
    assert_eq!(script.signals(), 0);
    assert_eq!(script.count(Call::ReapTarget), 1);
    assert!(script.last(Call::ReapGuardian) < script.first(Call::ReapTarget));
}

#[test]
fn a_release_the_guardian_refuses_reports_its_exit_code_after_reaping_the_target() {
    let mut script = Script::answering(exited(102));

    assert_eq!(
        command_barred_target(&mut script, Release),
        Err(ProcessControlError::GuardianExited(102))
    );

    assert_eq!(script.count(Call::KillGuardian), 0);
    assert_eq!(script.count(Call::KillTarget), 1);
    assert_eq!(script.count(Call::ReapTarget), 1);
    assert!(script.last(Call::ReapGuardian) < script.first(Call::KillTarget));
}

#[test]
fn a_refused_release_whose_target_never_becomes_reapable_reports_the_timeout() {
    let mut script = Script::answering(exited(102));
    script.target_killed = Ok(false);

    assert_eq!(
        command_barred_target(&mut script, Release),
        Err(ProcessControlError::Reap(io::ErrorKind::TimedOut)),
        "an unreaped target must not read as a refusal that cleaned up"
    );
    script.assert_within_one_budget();
}

#[test]
fn a_termination_after_a_nonzero_guardian_exit_kills_and_reaps_the_target_itself() {
    let mut script = Script::answering(exited(10));

    assert_eq!(command_barred_target(&mut script, Terminate), Ok(()));

    assert_eq!(script.count(Call::KillGuardian), 0);
    assert_eq!(script.count(Call::KillTarget), 1);
    assert!(script.last(Call::ReapGuardian) < script.first(Call::KillTarget));
    assert!(script.first(Call::KillTarget) < script.first(Call::ReapTarget));
}

#[test]
fn a_failed_write_reports_the_guardians_reason_when_it_has_one() {
    let mut script = Script::answering(exited(101));
    script.write = Err(io::ErrorKind::BrokenPipe);
    assert_eq!(
        command_barred_target(&mut script, Release),
        Err(ProcessControlError::GuardianExited(101))
    );

    let mut script = Script::answering(0);
    script.write = Err(io::ErrorKind::BrokenPipe);
    assert_eq!(
        command_barred_target(&mut script, Release),
        Err(ProcessControlError::Signal(io::ErrorKind::BrokenPipe))
    );
    assert_eq!(script.count(Call::KillTarget), 1);
    assert_eq!(script.count(Call::ReapTarget), 1);
}

#[test]
fn a_stalled_guardian_fails_the_command_by_one_deadline_even_after_containment() {
    for command in [Release, Terminate] {
        let mut script = Script::stalled();

        assert_eq!(
            command_barred_target(&mut script, command),
            Err(ProcessControlError::Reap(io::ErrorKind::TimedOut)),
            "{command:?} after a stalled guardian"
        );

        // Contained in order: guardian stopped, target killed, guardian
        // confirmed gone, and only then the target reaped.
        let stopped = script.first(Call::KillGuardian).expect("guardian stopped");
        let killed = script.first(Call::KillTarget).expect("target killed");
        let reaped = script.first(Call::ReapTarget).expect("target reaped");
        assert!(stopped < killed, "{:?}", script.calls);
        assert!(killed < script.last(Call::ReapGuardian).unwrap());
        assert!(script.last(Call::ReapGuardian).unwrap() < reaped);
        assert_eq!(script.signals(), 2, "each child is signalled once");
        assert!(
            script.guardian_signalled_at.unwrap()
                >= BARRED_CLEANUP_BUDGET - GUARDIAN_CONTAINMENT_RESERVE,
            "the guardian was given up on early"
        );
        script.assert_within_one_budget();
    }
}

#[test]
fn a_guardian_that_survives_its_kill_leaves_the_target_unreaped() {
    let mut script = Script::stalled();
    script.guardian_killed = Ok(None);

    assert_eq!(
        command_barred_target(&mut script, Terminate),
        Err(ProcessControlError::Reap(io::ErrorKind::TimedOut))
    );

    assert_eq!(script.count(Call::KillTarget), 1);
    assert_eq!(script.count(Call::ReapTarget), 0);
    script.assert_within_one_budget();
}

#[test]
fn a_refused_guardian_kill_leaves_the_target_unreaped() {
    let mut script = Script::stalled();
    script.kill_guardian = Err(io::ErrorKind::PermissionDenied);

    assert_eq!(
        command_barred_target(&mut script, Release),
        Err(ProcessControlError::Reap(io::ErrorKind::TimedOut))
    );

    let stopped = script.first(Call::KillGuardian).unwrap();
    assert_eq!(script.count(Call::KillTarget), 1);
    assert!(
        script.last(Call::ReapGuardian) < Some(stopped),
        "an unproven kill was followed by a wait for the guardian"
    );
    assert_eq!(script.count(Call::ReapTarget), 0);
}

#[test]
fn a_missing_or_already_reaped_guardian_is_never_signalled() {
    for command in [Release, Terminate] {
        for seen_running_first in [false, true] {
            let mut script = Script::stalled();
            if seen_running_first {
                script.guardian.push_back(Ok(None));
            }
            // Stands in for `waitpid`'s ECHILD (no such child to wait for),
            // which has no stable `ErrorKind` of its own.
            script.guardian_alive = Err(io::ErrorKind::NotFound);

            assert_eq!(
                command_barred_target(&mut script, command),
                Err(ProcessControlError::Reap(io::ErrorKind::NotFound))
            );

            assert_eq!(script.signals(), 0, "{command:?}: {:?}", script.calls);
            assert_eq!(script.count(Call::ReapTarget), 0);
        }
    }
}

#[test]
fn endless_interruptions_end_at_the_answer_time_without_signals() {
    for command in [Release, Terminate] {
        let mut script = Script::stalled();
        script.write = Err(io::ErrorKind::Interrupted);
        script.guardian_alive = Err(io::ErrorKind::Interrupted);

        assert_eq!(
            command_barred_target(&mut script, command),
            Err(ProcessControlError::Reap(io::ErrorKind::TimedOut))
        );

        assert!(script.count(Call::Write(command.byte())) > 1);
        assert!(script.count(Call::ReapGuardian) >= 1);
        assert_eq!(script.signals(), 0, "no evidence the guardian is ours");
        assert_eq!(script.count(Call::ReapTarget), 0);
        assert_eq!(script.pauses(), 0, "interruptions are retried at once");
        assert!(
            script.elapsed
                <= BARRED_CLEANUP_BUDGET - GUARDIAN_CONTAINMENT_RESERVE + 2 * REAP_POLL_INTERVAL,
            "took {:?}",
            script.elapsed
        );
    }
}

#[test]
fn interruptions_during_containment_stay_within_the_budget() {
    // The killed guardian's reap is interrupted for good: its exit is never
    // confirmed, so the target is never reaped.
    let mut script = Script::stalled();
    script.guardian_killed = Err(io::ErrorKind::Interrupted);
    assert_eq!(
        command_barred_target(&mut script, Release),
        Err(ProcessControlError::Reap(io::ErrorKind::TimedOut))
    );
    assert_eq!(script.count(Call::ReapTarget), 0);
    script.assert_within_one_budget();

    // The guardian is confirmed gone but the target's reap is interrupted for
    // good.
    let mut script = Script::stalled();
    script.target_killed = Err(io::ErrorKind::Interrupted);
    assert_eq!(
        command_barred_target(&mut script, Terminate),
        Err(ProcessControlError::Reap(io::ErrorKind::TimedOut))
    );
    assert!(script.count(Call::ReapTarget) > 1);
    script.assert_within_one_budget();
}

#[test]
fn a_second_command_is_refused_without_spending_time() {
    for first in [Release, Terminate] {
        let mut script = Script::stalled();
        let _ = command_barred_target(&mut script, first);
        let (calls, elapsed) = (script.calls.len(), script.elapsed);

        // What a handle's destructor does after an earlier command failed.
        assert_eq!(
            command_barred_target(&mut script, Terminate),
            Err(ProcessControlError::AlreadyReleased)
        );

        assert_eq!(script.calls.len(), calls, "the second command made calls");
        assert_eq!(script.elapsed, elapsed, "the second command spent time");
    }
}

#[test]
fn an_unguarded_target_that_never_becomes_reapable_times_out_by_one_deadline() {
    let mut script = Script::stalled();
    script.target_killed = Ok(false);

    assert_eq!(
        kill_and_reap_unguarded_target(&mut script),
        Err(ProcessControlError::Reap(io::ErrorKind::TimedOut))
    );

    assert_eq!(script.count(Call::KillTarget), 1);
    assert_eq!(script.count(Call::KillGuardian), 0);
    assert!(script.elapsed >= BARRED_CLEANUP_BUDGET);
    script.assert_within_one_budget();
}

#[test]
fn an_unguarded_target_that_refuses_its_kill_gets_one_reap_and_no_wait() {
    let mut script = Script::stalled();
    script.kill_target = Err(io::ErrorKind::PermissionDenied);

    assert_eq!(
        kill_and_reap_unguarded_target(&mut script),
        Err(ProcessControlError::Signal(io::ErrorKind::PermissionDenied))
    );

    assert_eq!(script.count(Call::ReapTarget), 1);
    assert_eq!(script.pauses(), 0);
}

#[test]
fn an_unguarded_target_is_killed_then_reaped() {
    let mut script = Script::stalled();

    assert_eq!(kill_and_reap_unguarded_target(&mut script), Ok(()));

    assert_eq!(script.calls, [Call::KillTarget, Call::ReapTarget]);
}

#[test]
fn exit_codes_are_read_from_the_wait_status_and_signals_stay_distinct() {
    assert_eq!(exit_code(exited(101)), 101);
    assert_eq!(exit_code(0), 0);
    assert_eq!(exit_code(KILLED_STATUS), -KILLED_STATUS);
}
