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
    DeferTarget,
    DeferPair,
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

    fn deferrals(&self) -> usize {
        self.count(Call::DeferTarget) + self.count(Call::DeferPair)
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

    fn defer_target_reap(&mut self) {
        self.calls.push(Call::DeferTarget);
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

    fn defer_pair_reap(&mut self) {
        self.calls.push(Call::DeferPair);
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

/// A caller with less time than a whole budget gets its answer by its own end,
/// and still nothing is left without a waiter.
#[test]
fn a_stalled_guardian_costs_a_caller_no_more_than_the_time_it_has() {
    for left in [Duration::from_millis(800), Duration::ZERO] {
        let mut script = Script::stalled();
        let end = script.start + left;
        assert_eq!(
            command_barred_target_until(&mut script, Release, end),
            Err(ProcessControlError::Reap(io::ErrorKind::TimedOut)),
        );
        assert!(
            script.guardian_signalled_at.unwrap() >= left * 3 / 4,
            "the guardian had time to answer"
        );
        assert!(
            script.elapsed <= left + 2 * REAP_POLL_INTERVAL,
            "took {:?} of {left:?}",
            script.elapsed
        );
        assert_eq!(script.signals(), 2);
        assert!(script.count(Call::ReapTarget) == 1 || script.deferrals() == 1);
    }

    let mut script = Script::stalled();
    let end = script.start + 10 * BARRED_CLEANUP_BUDGET;
    assert!(command_barred_target_until(&mut script, Release, end).is_err());
    script.assert_within_one_budget();

    let mut script = Script::answering(exited(0));
    let end = script.start + Duration::from_millis(800);
    assert_eq!(
        command_barred_target_until(&mut script, Release, end),
        Ok(())
    );
    assert_eq!(script.signals(), 0);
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
    // That reap found the target still unreaped, so it is handed off.
    assert_eq!(script.calls.last(), Some(&Call::DeferTarget));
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

/// A scenario that leaves the target, and only the target, to the late
/// collector: the guardian is reaped or never existed, and the target was
/// still unreaped when the budget ran out.
fn target_left_alone() -> Vec<(&'static str, Script, Result<(), ProcessControlError>)> {
    let mut scenarios = Vec::new();
    let timed_out = Err(ProcessControlError::Reap(io::ErrorKind::TimedOut));

    let mut refused = Script::answering(exited(102));
    refused.target_killed = Ok(false);
    let result = command_barred_target(&mut refused, Release);
    scenarios.push(("refused release", refused, result));

    // The guardian carried out the termination, but the dying target never
    // became reapable.
    let mut terminated = Script::answering(0);
    terminated.target_alive = Ok(false);
    let result = command_barred_target(&mut terminated, Terminate);
    scenarios.push(("carried-out termination", terminated, result));

    for (name, command) in [
        ("contained release", Release),
        ("contained termination", Terminate),
    ] {
        let mut contained = Script::stalled();
        contained.target_killed = Ok(false);
        let result = command_barred_target(&mut contained, command);
        scenarios.push((name, contained, result));
    }

    let mut unguarded = Script::stalled();
    unguarded.target_killed = Ok(false);
    let result = kill_and_reap_unguarded_target(&mut unguarded);
    scenarios.push(("unguarded target", unguarded, result));

    for (name, _, result) in &scenarios {
        assert_eq!(*result, timed_out, "{name}: a hand-off changed the result");
    }
    scenarios
}

#[test]
fn a_target_still_unreaped_once_no_guardian_can_signal_it_is_handed_off_alone() {
    for (name, script, _) in target_left_alone() {
        assert_eq!(
            script.count(Call::DeferTarget),
            1,
            "{name}: {:?}",
            script.calls
        );
        assert_eq!(script.count(Call::DeferPair), 0, "{name}");
        assert_eq!(
            script.calls.last(),
            Some(&Call::DeferTarget),
            "{name}: the command kept going after handing the target off"
        );
        assert!(
            script.last(Call::ReapGuardian) < script.first(Call::DeferTarget),
            "{name}: handed off before the guardian was confirmed gone"
        );
        script.assert_within_one_budget();
    }
}

#[test]
fn a_guardian_not_confirmed_gone_is_handed_off_with_its_target_and_neither_is_reaped() {
    for command in [Release, Terminate] {
        let mut survives = Script::stalled();
        survives.guardian_killed = Ok(None);
        let mut refuses_kill = Script::stalled();
        refuses_kill.kill_guardian = Err(io::ErrorKind::PermissionDenied);
        let mut interrupted = Script::stalled();
        interrupted.guardian_killed = Err(io::ErrorKind::Interrupted);

        for (name, mut script) in [
            ("survives its kill", survives),
            ("refuses its kill", refuses_kill),
            ("reaps interrupted", interrupted),
        ] {
            assert_eq!(
                command_barred_target(&mut script, command),
                Err(ProcessControlError::Reap(io::ErrorKind::TimedOut)),
                "{command:?}, guardian {name}"
            );

            assert_eq!(script.count(Call::DeferPair), 1, "{command:?}, {name}");
            assert_eq!(script.count(Call::DeferTarget), 0, "{command:?}, {name}");
            assert_eq!(script.calls.last(), Some(&Call::DeferPair));
            assert_eq!(
                script.count(Call::ReapTarget),
                0,
                "{command:?}, {name}: the target was reaped under a live guardian"
            );
            assert_eq!(script.signals(), 2, "{command:?}, {name}: signalled again");
            script.assert_within_one_budget();
        }
    }
}

#[test]
fn nothing_is_handed_off_when_cleanup_completes() {
    let mut released = Script::answering(0);
    assert_eq!(command_barred_target(&mut released, Release), Ok(()));

    let mut terminated = Script::answering(0);
    terminated.target_alive = Ok(true);
    assert_eq!(command_barred_target(&mut terminated, Terminate), Ok(()));

    let mut refused = Script::answering(exited(102));
    assert_eq!(
        command_barred_target(&mut refused, Release),
        Err(ProcessControlError::GuardianExited(102))
    );

    let mut unguarded = Script::stalled();
    // A stalled guardian whose containment still reaped both children: the
    // command fails, but nothing is left for anyone to wait for.
    let mut contained = Vec::new();
    for command in [Release, Terminate] {
        let mut script = Script::stalled();
        assert_eq!(
            command_barred_target(&mut script, command),
            Err(ProcessControlError::Reap(io::ErrorKind::TimedOut))
        );
        contained.push(script);
    }
    assert_eq!(kill_and_reap_unguarded_target(&mut unguarded), Ok(()));

    for script in [released, terminated, refused, unguarded]
        .into_iter()
        .chain(contained)
    {
        assert_eq!(script.deferrals(), 0, "{:?}", script.calls);
    }
}

#[test]
fn nothing_unproven_is_handed_off() {
    let mut scripts = Vec::new();
    for command in [Release, Terminate] {
        // A guardian whose wait fails, before or after it was seen running.
        for seen_running_first in [false, true] {
            let mut script = Script::stalled();
            if seen_running_first {
                script.guardian.push_back(Ok(None));
            }
            script.guardian_alive = Err(io::ErrorKind::NotFound);
            let _ = command_barred_target(&mut script, command);
            scripts.push((format!("{command:?}: missing guardian"), script));
        }

        // No reap attempt ever answered.
        let mut script = Script::stalled();
        script.write = Err(io::ErrorKind::Interrupted);
        script.guardian_alive = Err(io::ErrorKind::Interrupted);
        let _ = command_barred_target(&mut script, command);
        scripts.push((format!("{command:?}: only interruptions"), script));

        // The killed guardian's wait fails, so its exit is never confirmed.
        let mut script = Script::stalled();
        script.guardian_killed = Err(io::ErrorKind::NotFound);
        let _ = command_barred_target(&mut script, command);
        scripts.push((format!("{command:?}: killed guardian not ours"), script));

        // The guardian is gone, but no target reap ever answered.
        let mut script = Script::stalled();
        script.target_killed = Err(io::ErrorKind::Interrupted);
        let _ = command_barred_target(&mut script, command);
        scripts.push((format!("{command:?}: target only interrupted"), script));

        // The guardian is gone, and the target's wait fails.
        let mut script = Script::stalled();
        script.target_killed = Err(io::ErrorKind::NotFound);
        let _ = command_barred_target(&mut script, command);
        scripts.push((format!("{command:?}: target not ours"), script));

        // A second command on a used pipe makes no calls at all.
        let mut script = Script::stalled();
        script.target_killed = Ok(false);
        let _ = command_barred_target(&mut script, command);
        let before = script.deferrals();
        assert_eq!(
            command_barred_target(&mut script, Terminate),
            Err(ProcessControlError::AlreadyReleased)
        );
        assert_eq!(script.deferrals(), before, "{command:?}: second command");
    }

    // A target whose kill is refused gets its one reap. Unless that reap
    // finds it still unreaped, nothing shows it is still the launcher's
    // child, so it is not handed off.
    for (name, reap) in [
        ("interrupted", Err(io::ErrorKind::Interrupted)),
        ("not ours", Err(io::ErrorKind::NotFound)),
        ("reaped", Ok(true)),
    ] {
        let mut script = Script::answering(exited(102));
        script.kill_target = Err(io::ErrorKind::PermissionDenied);
        script.target_alive = reap;
        let _ = command_barred_target(&mut script, Release);
        scripts.push((format!("refused target kill, reap {name}"), script));
        let mut script = Script::stalled();
        script.kill_target = Err(io::ErrorKind::PermissionDenied);
        script.target_alive = reap;
        let _ = kill_and_reap_unguarded_target(&mut script);
        scripts.push((format!("refused unguarded kill, reap {name}"), script));
    }

    for (name, script) in scripts {
        assert_eq!(script.deferrals(), 0, "{name}: {:?}", script.calls);
    }
}

/// A target whose kill is refused may stay suspended for good, so it is not
/// waited for. But one reap that finds it still unreaped proves it is still
/// the launcher's own child, which nothing else will wait for, so it goes to
/// the late collector alone, and the refusal is still reported.
#[test]
fn a_target_whose_kill_is_refused_and_found_unreaped_is_handed_off_alone() {
    let refused = Err(ProcessControlError::Signal(io::ErrorKind::PermissionDenied));
    let mut scenarios = Vec::new();

    for (name, command, status) in [
        ("refused release", Release, exited(102)),
        ("termination after a nonzero exit", Terminate, exited(10)),
    ] {
        let mut script = Script::answering(status);
        script.kill_target = Err(io::ErrorKind::PermissionDenied);
        let result = command_barred_target(&mut script, command);
        scenarios.push((name, script, result));
    }
    let mut script = Script::stalled();
    script.kill_target = Err(io::ErrorKind::PermissionDenied);
    let result = kill_and_reap_unguarded_target(&mut script);
    scenarios.push(("unguarded target", script, result));

    for (name, script, result) in scenarios {
        assert_eq!(result, refused, "{name}: a hand-off changed the result");
        assert_eq!(
            script.calls[script.calls.len() - 3..],
            [Call::KillTarget, Call::ReapTarget, Call::DeferTarget],
            "{name}: {:?}",
            script.calls
        );
        assert_eq!(script.count(Call::DeferPair), 0, "{name}");
        assert_eq!(script.count(Call::ReapTarget), 1, "{name}: waited");
        assert_eq!(script.count(Call::KillTarget), 1, "{name}: signalled again");
        assert!(
            script.last(Call::ReapGuardian) < script.first(Call::DeferTarget),
            "{name}: handed off before the guardian was confirmed gone"
        );
    }

    // Containing a stalled guardian: once the guardian is confirmed gone, the
    // target its kill missed is reaped against the deadline and then handed
    // off, as any target still unreaped then is.
    for command in [Release, Terminate] {
        let mut script = Script::stalled();
        script.kill_target = Err(io::ErrorKind::PermissionDenied);
        assert_eq!(
            command_barred_target(&mut script, command),
            Err(ProcessControlError::Reap(io::ErrorKind::TimedOut))
        );
        assert_eq!(script.calls.last(), Some(&Call::DeferTarget), "{command:?}");
        assert_eq!(script.deferrals(), 1, "{command:?}");
        script.assert_within_one_budget();
    }
}
