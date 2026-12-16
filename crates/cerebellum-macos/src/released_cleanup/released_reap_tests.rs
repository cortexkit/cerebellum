//! The cleanup of a released child, driven through scripted kernel calls so a
//! stalled, refused or interrupted call happens on demand and every call the
//! cleanup makes can be checked.

use super::*;
use crate::barred_cleanup::REAP_POLL_INTERVAL;
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Call {
    ReadGeneration,
    Kill,
    TryReap,
    Pause(Duration),
    Defer,
}

/// Scripted answers on a clock that moves only when the cleanup looks at
/// it or pauses: each reading advances it one millisecond, standing in for
/// the time real calls take, and a pause advances it by the pause.
struct ScriptedCalls {
    generation: GenerationReading,
    kill: Result<(), io::ErrorKind>,
    reaps: VecDeque<Result<bool, io::ErrorKind>>,
    /// The answer to every reap attempt after `reaps` runs out.
    then: Result<bool, io::ErrorKind>,
    start: Instant,
    elapsed: Duration,
    calls: Vec<Call>,
}

impl ScriptedCalls {
    /// A child that never becomes reapable unless `reaping` says so.
    fn new(generation: GenerationReading) -> Self {
        Self {
            generation,
            kill: Ok(()),
            reaps: VecDeque::new(),
            then: Ok(false),
            start: Instant::now(),
            elapsed: Duration::ZERO,
            calls: Vec::new(),
        }
    }

    fn reaping(
        mut self,
        first: impl IntoIterator<Item = Result<bool, io::ErrorKind>>,
        then: Result<bool, io::ErrorKind>,
    ) -> Self {
        self.reaps = first.into_iter().collect();
        self.then = then;
        self
    }

    fn count(&self, call: Call) -> usize {
        self.calls.iter().filter(|made| **made == call).count()
    }

    fn pauses(&self) -> Vec<Duration> {
        self.calls
            .iter()
            .filter_map(|call| match call {
                Call::Pause(duration) => Some(*duration),
                _ => None,
            })
            .collect()
    }
}

impl OwnedChildCalls for ScriptedCalls {
    fn read_generation(&mut self) -> GenerationReading {
        self.calls.push(Call::ReadGeneration);
        self.generation
    }

    fn send_kill(&mut self) -> Result<(), io::ErrorKind> {
        self.calls.push(Call::Kill);
        self.kill
    }

    fn try_reap(&mut self) -> Result<bool, io::ErrorKind> {
        self.calls.push(Call::TryReap);
        self.reaps.pop_front().unwrap_or(self.then)
    }

    fn defer_reap(&mut self) {
        self.calls.push(Call::Defer);
    }
}

impl Clock for ScriptedCalls {
    fn now(&mut self) -> Instant {
        self.elapsed += Duration::from_millis(1);
        self.start + self.elapsed
    }

    fn pause(&mut self, duration: Duration) {
        self.calls.push(Call::Pause(duration));
        self.elapsed += duration;
    }
}

/// The whole attempt stays within one budget, give or take the last pause
/// and the scripted clock's own millisecond steps.
fn assert_within_one_budget(calls: &ScriptedCalls) {
    assert!(
        calls.elapsed >= RELEASED_CHILD_CLEANUP_BUDGET,
        "gave up early, after {:?}",
        calls.elapsed
    );
    assert!(
        calls.elapsed <= RELEASED_CHILD_CLEANUP_BUDGET + 2 * REAP_POLL_INTERVAL,
        "took {:?}",
        calls.elapsed
    );
    assert!(calls
        .pauses()
        .iter()
        .all(|pause| !pause.is_zero() && *pause <= REAP_POLL_INTERVAL));
}

#[test]
fn a_killed_child_that_never_becomes_reapable_times_out_by_one_deadline() {
    let mut calls = ScriptedCalls::new(GenerationReading::Exact);
    let mut state = ReapState::default();

    assert_eq!(
        state.terminate(&mut calls),
        Err(ProcessControlError::Reap(io::ErrorKind::TimedOut))
    );

    assert!(!state.reaped);
    assert_eq!(calls.count(Call::ReadGeneration), 1);
    assert_eq!(calls.count(Call::Kill), 1);
    assert_eq!(calls.calls[..2], [Call::ReadGeneration, Call::Kill]);
    assert_within_one_budget(&calls);
}

#[test]
fn drop_after_a_failed_or_timed_out_attempt_neither_signals_nor_waits() {
    type Attempt = fn(&mut ReapState, &mut ScriptedCalls);
    let attempts: [(&str, Attempt); 3] = [
        ("timed-out termination", |state, calls| {
            let _ = state.terminate(calls);
        }),
        ("timed-out reap", |state, calls| {
            let _ = state.reap_exited(calls);
        }),
        ("refused signal", |state, calls| {
            calls.kill = Err(io::ErrorKind::PermissionDenied);
            let _ = state.terminate(calls);
        }),
    ];
    for (name, attempt) in attempts {
        let mut state = ReapState::default();
        attempt(
            &mut state,
            &mut ScriptedCalls::new(GenerationReading::Exact),
        );
        assert!(!state.reaped, "{name}");

        let mut later = ScriptedCalls::new(GenerationReading::Exact);
        state.drop_cleanup(&mut later);

        assert!(later.calls.is_empty(), "{name}: drop ran a second cleanup");
    }
}

#[test]
fn an_unreadable_generation_is_never_signalled_and_gets_one_non_blocking_reap() {
    // A reap that finds the child still unreaped hands it to the late
    // collector; one that reaps it leaves nothing to hand off.
    for (reap, reaped, then) in [
        (Ok(false), false, Some(Call::Defer)),
        (Ok(true), true, None),
    ] {
        let mut calls = ScriptedCalls::new(GenerationReading::Unreadable).reaping([], reap);
        let mut state = ReapState::default();

        assert_eq!(
            state.terminate(&mut calls),
            Err(ProcessControlError::GenerationChanged)
        );

        let expected: Vec<Call> = [Call::ReadGeneration, Call::TryReap]
            .into_iter()
            .chain(then)
            .collect();
        assert_eq!(calls.calls, expected);
        assert_eq!(state.reaped, reaped);
    }

    // The destructor's own cleanup takes the same care.
    let mut calls = ScriptedCalls::new(GenerationReading::Unreadable);
    let mut state = ReapState::default();
    state.drop_cleanup(&mut calls);
    assert_eq!(
        calls.calls,
        [Call::ReadGeneration, Call::TryReap, Call::Defer]
    );
}

#[test]
fn a_replaced_generation_is_neither_signalled_nor_reaped() {
    let mut calls = ScriptedCalls::new(GenerationReading::Replaced).reaping([], Ok(true));
    let mut state = ReapState::default();

    assert_eq!(
        state.terminate(&mut calls),
        Err(ProcessControlError::GenerationChanged)
    );

    assert_eq!(calls.calls, [Call::ReadGeneration]);
    assert!(!state.reaped);
}

#[test]
fn a_refused_signal_gets_one_non_blocking_reap_and_no_wait() {
    let mut calls = ScriptedCalls::new(GenerationReading::Exact);
    calls.kill = Err(io::ErrorKind::PermissionDenied);
    let mut state = ReapState::default();

    assert_eq!(
        state.terminate(&mut calls),
        Err(ProcessControlError::Signal(io::ErrorKind::PermissionDenied))
    );

    assert_eq!(
        calls.calls,
        [Call::ReadGeneration, Call::Kill, Call::TryReap, Call::Defer],
        "a child found still unreaped is handed to the late collector"
    );
    assert!(!state.reaped);
}

#[test]
fn an_absent_generation_is_reaped_without_a_signal() {
    let mut calls = ScriptedCalls::new(GenerationReading::Absent).reaping([Ok(false)], Ok(true));
    let mut state = ReapState::default();

    assert_eq!(
        state.terminate(&mut calls),
        Err(ProcessControlError::GenerationChanged)
    );

    assert_eq!(calls.count(Call::Kill), 0);
    assert_eq!(calls.count(Call::TryReap), 2);
    assert!(state.reaped);
}

#[test]
fn a_killed_child_is_reaped_once_it_becomes_reapable() {
    let mut calls =
        ScriptedCalls::new(GenerationReading::Exact).reaping([Ok(false), Ok(false)], Ok(true));
    let mut state = ReapState::default();

    assert_eq!(state.terminate(&mut calls), Ok(()));

    assert!(state.reaped);
    assert_eq!(calls.count(Call::Kill), 1);
    assert_eq!(calls.count(Call::TryReap), 3);
    assert_eq!(calls.pauses(), [REAP_POLL_INTERVAL, REAP_POLL_INTERVAL]);

    let mut later = ScriptedCalls::new(GenerationReading::Exact);
    state.drop_cleanup(&mut later);
    assert!(later.calls.is_empty());
}

#[test]
fn interrupted_reaps_retry_at_once_but_never_past_the_deadline() {
    let interrupted = Err(io::ErrorKind::Interrupted);
    let mut calls = ScriptedCalls::new(GenerationReading::Exact)
        .reaping([interrupted, interrupted, interrupted], Ok(true));
    let mut state = ReapState::default();

    assert_eq!(state.terminate(&mut calls), Ok(()));
    assert_eq!(calls.count(Call::TryReap), 4);
    assert!(calls.pauses().is_empty());

    // Interrupted forever: the deadline still ends it.
    let mut calls = ScriptedCalls::new(GenerationReading::Exact).reaping([], interrupted);
    let mut state = ReapState::default();

    assert_eq!(
        state.terminate(&mut calls),
        Err(ProcessControlError::Reap(io::ErrorKind::TimedOut))
    );
    assert!(!state.reaped);
    assert_within_one_budget(&calls);
}

#[test]
fn a_reap_failure_other_than_an_interruption_ends_the_attempt_at_once() {
    let mut calls =
        ScriptedCalls::new(GenerationReading::Exact).reaping([], Err(io::ErrorKind::Other));
    let mut state = ReapState::default();

    assert_eq!(
        state.terminate(&mut calls),
        Err(ProcessControlError::Reap(io::ErrorKind::Other))
    );
    assert_eq!(calls.count(Call::TryReap), 1);
    assert!(calls.pauses().is_empty());
}

#[test]
fn reaping_an_observed_exit_never_reads_the_generation_or_signals() {
    let mut calls = ScriptedCalls::new(GenerationReading::Exact).reaping([Ok(false)], Ok(true));
    let mut state = ReapState::default();

    assert_eq!(state.reap_exited(&mut calls), Ok(()));

    assert_eq!(
        calls.calls,
        [
            Call::TryReap,
            Call::Pause(REAP_POLL_INTERVAL),
            Call::TryReap
        ]
    );
    assert!(state.reaped);

    let mut calls = ScriptedCalls::new(GenerationReading::Exact);
    let mut state = ReapState::default();
    assert_eq!(
        state.reap_exited(&mut calls),
        Err(ProcessControlError::Reap(io::ErrorKind::TimedOut))
    );
    assert_eq!(calls.count(Call::ReadGeneration), 0);
    assert_eq!(calls.count(Call::Kill), 0);
    assert_within_one_budget(&calls);
}

#[test]
fn a_drop_with_no_earlier_attempt_cleans_up_exactly_once() {
    let mut calls = ScriptedCalls::new(GenerationReading::Exact).reaping([], Ok(true));
    let mut state = ReapState::default();

    state.drop_cleanup(&mut calls);

    assert_eq!(
        calls.calls,
        [Call::ReadGeneration, Call::Kill, Call::TryReap]
    );
    assert!(state.reaped);

    // A child that is never reaped still gets only the one budget.
    let mut calls = ScriptedCalls::new(GenerationReading::Exact);
    let mut state = ReapState::default();
    state.drop_cleanup(&mut calls);
    assert_within_one_budget(&calls);
    let mut later = ScriptedCalls::new(GenerationReading::Exact);
    state.drop_cleanup(&mut later);
    assert!(later.calls.is_empty());
}

#[test]
fn a_child_still_unreaped_when_the_budget_ends_is_handed_off_once() {
    type Attempt = fn(&mut ReapState, &mut ScriptedCalls) -> Result<(), ProcessControlError>;
    let timed_out = Err(ProcessControlError::Reap(io::ErrorKind::TimedOut));
    // Each attempt: its name, the generation it reads, the call, its result,
    // and how many signals it sends.
    let attempts: [(&str, GenerationReading, Attempt, _, usize); 4] = [
        (
            "reap of an observed exit",
            GenerationReading::Exact,
            |state, calls| state.reap_exited(calls),
            timed_out.clone(),
            0,
        ),
        (
            "termination",
            GenerationReading::Exact,
            |state, calls| state.terminate(calls),
            timed_out,
            1,
        ),
        (
            "termination of an exited child",
            GenerationReading::Absent,
            |state, calls| state.terminate(calls),
            Err(ProcessControlError::GenerationChanged),
            0,
        ),
        (
            "drop",
            GenerationReading::Exact,
            |state, calls| {
                state.drop_cleanup(calls);
                Ok(())
            },
            Ok(()),
            1,
        ),
    ];
    for (name, generation, attempt, expected, kills) in attempts {
        // Seen unreaped once, then only interruptions: still the launcher's.
        for later_answers in [Ok(false), Err(io::ErrorKind::Interrupted)] {
            let mut calls = ScriptedCalls::new(generation).reaping([Ok(false)], later_answers);
            let mut state = ReapState::default();

            assert_eq!(attempt(&mut state, &mut calls), expected, "{name}");

            assert_eq!(calls.count(Call::Defer), 1, "{name}: {:?}", calls.calls);
            assert_eq!(calls.calls.last(), Some(&Call::Defer), "{name}");
            assert_eq!(calls.count(Call::Kill), kills, "{name}");
            assert!(!state.reaped, "{name}: a hand-off is not a reap");
            assert_within_one_budget(&calls);

            // The handle is done with the child: the collector is its only
            // waiter from here on.
            let mut later = ScriptedCalls::new(GenerationReading::Exact);
            state.drop_cleanup(&mut later);
            assert!(
                later.calls.is_empty(),
                "{name}: the drop waited or signalled"
            );
        }
    }
}

#[test]
fn nothing_is_handed_off_without_proof_the_child_is_still_the_launchers_and_unreaped() {
    let interrupted = Err(io::ErrorKind::Interrupted);
    let mut cases = vec![
        // The pid may name another child now.
        ("replaced", ScriptedCalls::new(GenerationReading::Replaced)),
        // Only interruptions: no attempt ever answered.
        (
            "only interruptions",
            ScriptedCalls::new(GenerationReading::Exact).reaping([], interrupted),
        ),
        // The wait failed outright, before or after seeing the child running.
        (
            "failed wait",
            ScriptedCalls::new(GenerationReading::Exact).reaping([], Err(io::ErrorKind::Other)),
        ),
        (
            "failed wait after a running answer",
            ScriptedCalls::new(GenerationReading::Exact)
                .reaping([Ok(false)], Err(io::ErrorKind::Other)),
        ),
        // Reaped within the budget: nothing is left to wait for.
        (
            "reaped in time",
            ScriptedCalls::new(GenerationReading::Exact).reaping([Ok(false)], Ok(true)),
        ),
    ];
    // A child left unsignalled gets one reap, which proves nothing when it is
    // interrupted or fails, and leaves nothing to wait for when it reaps.
    for (name, reap) in [
        ("interrupted", interrupted),
        ("failed", Err(io::ErrorKind::Other)),
        ("reaped", Ok(true)),
    ] {
        let mut refused = ScriptedCalls::new(GenerationReading::Exact).reaping([], reap);
        refused.kill = Err(io::ErrorKind::PermissionDenied);
        cases.push((name, refused));
        cases.push((
            name,
            ScriptedCalls::new(GenerationReading::Unreadable).reaping([], reap),
        ));
    }

    for (name, mut calls) in cases {
        let _ = ReapState::default().terminate(&mut calls);
        assert_eq!(calls.count(Call::Defer), 0, "{name}: {:?}", calls.calls);
    }

    // A child the handle already reaped is not its child any more.
    type Attempt = fn(&mut ReapState, &mut ScriptedCalls);
    let attempts: [Attempt; 3] = [
        |state, calls| {
            assert_eq!(state.reap_exited(calls), Ok(()));
        },
        |state, calls| {
            assert_eq!(
                state.terminate(calls),
                Err(ProcessControlError::GenerationChanged)
            );
        },
        |state, calls| state.drop_cleanup(calls),
    ];
    for attempt in attempts {
        let mut state = ReapState::default();
        state.note_reaped();
        let mut calls = ScriptedCalls::new(GenerationReading::Exact);
        attempt(&mut state, &mut calls);
        assert!(calls.calls.is_empty(), "{:?}", calls.calls);
    }
}

#[test]
fn a_blocking_wait_on_an_already_reaped_child_returns_at_once_without_waiting() {
    let mut state = ReapState::default();
    state.note_reaped();
    assert_eq!(
        state.wait(|| panic!("waited on the pid of an already reaped child")),
        Ok(())
    );

    // An unreaped child is waited for once, and the drop then has nothing to
    // do.
    let mut state = ReapState::default();
    let mut waits = 0;
    assert_eq!(
        state.wait(|| {
            waits += 1;
            Ok(())
        }),
        Ok(())
    );
    assert_eq!(waits, 1);
    assert!(state.is_reaped());
    let mut later = ScriptedCalls::new(GenerationReading::Exact);
    state.drop_cleanup(&mut later);
    assert!(later.calls.is_empty());

    // A failed wait hands nothing off and leaves the drop's one bounded
    // cleanup in place.
    let mut state = ReapState::default();
    let failed = Err(ProcessControlError::Reap(io::ErrorKind::Other));
    assert_eq!(state.wait(|| failed.clone()), failed);
    let mut later = ScriptedCalls::new(GenerationReading::Exact).reaping([], Ok(true));
    state.drop_cleanup(&mut later);
    assert_eq!(
        later.calls,
        [Call::ReadGeneration, Call::Kill, Call::TryReap]
    );
}

/// A child the cleanup could not signal, because the signal was refused or
/// its generation could not be read, may keep running. Its one non-blocking
/// reap finding it still unreaped proves it is still the launcher's own, so
/// it goes to the late collector instead of being left with no waiter. The
/// cleanup still fails, and the handle never waits or signals again.
#[test]
fn a_child_left_unsignalled_but_found_unreaped_is_handed_off_once() {
    type Attempt = fn(&mut ReapState, &mut ScriptedCalls) -> Result<(), ProcessControlError>;
    let attempts: [(&str, Attempt, bool); 2] = [
        ("termination", |state, calls| state.terminate(calls), true),
        (
            "drop",
            |state, calls| {
                state.drop_cleanup(calls);
                Ok(())
            },
            false,
        ),
    ];
    for (attempt_name, attempt, reports) in attempts {
        let mut refused = ScriptedCalls::new(GenerationReading::Exact);
        refused.kill = Err(io::ErrorKind::PermissionDenied);
        let unreadable = ScriptedCalls::new(GenerationReading::Unreadable);
        for (name, mut calls, expected) in [
            (
                "refused signal",
                refused,
                Err(ProcessControlError::Signal(io::ErrorKind::PermissionDenied)),
            ),
            (
                "unreadable generation",
                unreadable,
                Err(ProcessControlError::GenerationChanged),
            ),
        ] {
            let mut state = ReapState::default();

            let result = attempt(&mut state, &mut calls);

            if reports {
                assert_eq!(result, expected, "{attempt_name}, {name}");
            }
            assert_eq!(calls.count(Call::TryReap), 1, "{attempt_name}, {name}");
            assert_eq!(calls.count(Call::Defer), 1, "{attempt_name}, {name}");
            assert_eq!(calls.calls.last(), Some(&Call::Defer));
            assert!(calls.pauses().is_empty(), "{attempt_name}, {name}: waited");
            assert!(
                !state.reaped,
                "{attempt_name}, {name}: a hand-off is not a reap"
            );

            let mut later = ScriptedCalls::new(GenerationReading::Exact);
            state.drop_cleanup(&mut later);
            assert!(
                later.calls.is_empty(),
                "{attempt_name}, {name}: the drop waited or signalled"
            );
        }
    }
}
