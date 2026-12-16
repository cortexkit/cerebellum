use std::collections::VecDeque;
use std::ffi::c_int;
use std::io;
use std::sync::{Mutex, TryLockError};
use std::time::Duration;

use super::{
    signal_exact_generation, wait_for_status, DeliberateWaitCalls, ExactSignalCalls, ExitNotice,
    FIRST_REAP_PACE, MAX_REAP_PACE,
};
use crate::barred_cleanup::ProcessControlError;
use crate::released_cleanup::GenerationReading;

/// Whether a reap that tried to take `lock` right now would have to wait.
fn reap_would_wait(lock: &Mutex<()>) -> bool {
    matches!(lock.try_lock(), Err(TryLockError::WouldBlock))
}

/// A termination whose kernel answers are scripted, recording each call and
/// whether a concurrent reap would have been held off at that moment.
struct ScriptedSignal<'a> {
    lock: &'a Mutex<()>,
    readings: VecDeque<GenerationReading>,
    kill: Result<(), io::ErrorKind>,
    calls: Vec<(&'static str, bool)>,
}

impl<'a> ScriptedSignal<'a> {
    fn new(
        lock: &'a Mutex<()>,
        readings: &[GenerationReading],
        kill: Result<(), io::ErrorKind>,
    ) -> Self {
        Self {
            lock,
            readings: readings.iter().copied().collect(),
            kill,
            calls: Vec::new(),
        }
    }
}

impl ExactSignalCalls for ScriptedSignal<'_> {
    fn read_generation(&mut self) -> GenerationReading {
        self.calls.push(("read", reap_would_wait(self.lock)));
        self.readings.pop_front().expect("an unscripted read")
    }

    fn send_kill(&mut self) -> Result<(), io::ErrorKind> {
        self.calls.push(("kill", reap_would_wait(self.lock)));
        self.kill
    }
}

#[test]
fn a_reap_cannot_run_between_a_terminations_generation_read_and_its_signal() {
    let lock = Mutex::new(());
    let mut calls = ScriptedSignal::new(&lock, &[GenerationReading::Exact], Ok(()));

    assert_eq!(signal_exact_generation(&lock, &mut calls), Ok(true));
    // A reap arriving at either moment would wait until the signal was sent,
    // so the pid cannot be released and reused in between.
    assert_eq!(calls.calls, [("read", true), ("kill", true)]);
    assert!(!reap_would_wait(&lock), "the guard is released afterwards");
}

#[test]
fn a_termination_signals_only_the_exact_generation_it_read() {
    use GenerationReading::{Absent, Exact, Replaced, Unreadable};
    let lock = Mutex::new(());
    let other = Err(io::ErrorKind::Other);
    let cases: [(&[GenerationReading], Result<(), io::ErrorKind>, _, usize); 6] = [
        (&[Absent], Ok(()), Ok(false), 1),
        (&[Replaced], Ok(()), Ok(false), 1),
        (
            &[Unreadable],
            Ok(()),
            Err(ProcessControlError::GenerationChanged),
            1,
        ),
        // The kill failed because the child left in the meantime.
        (&[Exact, Absent], other, Ok(false), 3),
        (
            &[Exact, Exact],
            other,
            Err(ProcessControlError::Signal(io::ErrorKind::Other)),
            3,
        ),
        (
            &[Exact, Unreadable],
            other,
            Err(ProcessControlError::Signal(io::ErrorKind::Other)),
            3,
        ),
    ];
    for (readings, kill, expected, call_count) in cases {
        let mut calls = ScriptedSignal::new(&lock, readings, kill);
        assert_eq!(
            signal_exact_generation(&lock, &mut calls),
            expected,
            "{readings:?}"
        );
        assert_eq!(calls.calls.len(), call_count, "{readings:?}");
        assert!(calls.readings.is_empty(), "{readings:?}");
    }
}

/// One step a scripted deliberate wait took, with whether a termination
/// would have been held off by the guard at that moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Reap { guarded: bool },
    AwaitExit { guarded: bool },
    Pause(Duration),
}

struct ScriptedWait<'a> {
    lock: &'a Mutex<()>,
    reaps: VecDeque<Result<Option<c_int>, io::ErrorKind>>,
    notices: VecDeque<ExitNotice>,
    /// Run during the first blocking wait, standing in for another thread's
    /// timeout cleanup.
    during_wait: Option<Box<dyn FnOnce() + 'a>>,
    steps: Vec<Step>,
}

impl<'a> ScriptedWait<'a> {
    fn new(
        lock: &'a Mutex<()>,
        reaps: &[Result<Option<c_int>, io::ErrorKind>],
        notices: &[ExitNotice],
    ) -> Self {
        Self {
            lock,
            reaps: reaps.iter().copied().collect(),
            notices: notices.iter().copied().collect(),
            during_wait: None,
            steps: Vec::new(),
        }
    }
}

impl DeliberateWaitCalls for ScriptedWait<'_> {
    fn try_reap(&mut self) -> Result<Option<c_int>, io::ErrorKind> {
        self.steps.push(Step::Reap {
            guarded: reap_would_wait(self.lock),
        });
        self.reaps.pop_front().expect("an unscripted reap")
    }

    fn await_exit(&mut self) -> ExitNotice {
        self.steps.push(Step::AwaitExit {
            guarded: reap_would_wait(self.lock),
        });
        if let Some(cleanup) = self.during_wait.take() {
            cleanup();
        }
        self.notices.pop_front().expect("an unscripted wait")
    }

    fn pause(&mut self, duration: Duration) {
        self.steps.push(Step::Pause(duration));
    }
}

#[test]
fn a_timeout_cleanup_can_terminate_the_child_a_deliberate_wait_is_blocked_on() {
    let lock = Mutex::new(());
    let signalled = Mutex::new(None);
    let mut wait = ScriptedWait::new(&lock, &[Ok(None), Ok(Some(9))], &[ExitNotice::Exited]);
    wait.during_wait = Some(Box::new(|| {
        // Fail rather than hang if the wait still holds the guard: the
        // termination below would block on it forever. The temporary guard
        // from `try_lock` is dropped at the end of this statement.
        assert!(
            lock.try_lock().is_ok(),
            "the guard is held while the wait is blocked"
        );
        // Another thread's timeout terminates the child while the wait is
        // blocked.
        std::thread::scope(|scope| {
            let outcome = scope
                .spawn(|| {
                    let mut calls = ScriptedSignal::new(&lock, &[GenerationReading::Exact], Ok(()));
                    signal_exact_generation(&lock, &mut calls)
                })
                .join()
                .expect("the termination thread panicked");
            *signalled.lock().unwrap() = Some(outcome);
        });
    }));

    assert_eq!(wait_for_status(&lock, &mut wait), Ok(9));
    assert_eq!(*signalled.lock().unwrap(), Some(Ok(true)));
    assert_eq!(
        wait.steps,
        [
            Step::Reap { guarded: true },
            Step::AwaitExit { guarded: false },
            Step::Reap { guarded: true },
        ]
    );
}

#[test]
fn an_exit_notice_before_the_status_is_waitable_is_followed_by_paced_reaps() {
    let lock = Mutex::new(());
    let mut wait = ScriptedWait::new(
        &lock,
        &[Ok(None), Ok(None), Ok(None), Ok(Some(3))],
        &[ExitNotice::Exited],
    );

    assert_eq!(wait_for_status(&lock, &mut wait), Ok(3));
    // The notice fires once, so the wait does not block on it again, and the
    // reaps after it are spaced out rather than repeated at once.
    assert_eq!(
        wait.steps,
        [
            Step::Reap { guarded: true },
            Step::AwaitExit { guarded: false },
            Step::Reap { guarded: true },
            Step::Pause(FIRST_REAP_PACE),
            Step::Reap { guarded: true },
            Step::Pause(FIRST_REAP_PACE * 2),
            Step::Reap { guarded: true },
        ]
    );
}

#[test]
fn an_interrupted_wait_waits_again_and_an_unavailable_one_falls_back_to_paced_reaps() {
    let lock = Mutex::new(());
    let mut reaps = vec![Ok(None); 10];
    reaps.push(Ok(Some(0)));
    let mut wait = ScriptedWait::new(
        &lock,
        &reaps,
        &[ExitNotice::Interrupted, ExitNotice::Unavailable],
    );

    assert_eq!(wait_for_status(&lock, &mut wait), Ok(0));
    let waits = wait
        .steps
        .iter()
        .filter(|step| matches!(step, Step::AwaitExit { .. }))
        .count();
    assert_eq!(waits, 2);
    let pauses: Vec<Duration> = wait
        .steps
        .iter()
        .filter_map(|step| match step {
            Step::Pause(duration) => Some(*duration),
            _ => None,
        })
        .collect();
    assert_eq!(pauses.len(), 9);
    assert_eq!(pauses[0], FIRST_REAP_PACE);
    assert!(pauses.windows(2).all(|pair| pair[1] >= pair[0]));
    assert_eq!(pauses.last(), Some(&MAX_REAP_PACE));
    assert!(wait
        .steps
        .iter()
        .all(|step| !matches!(step, Step::Reap { guarded: false })));
}

#[test]
fn an_interrupted_reap_is_retried_and_any_other_reap_error_ends_the_wait() {
    let lock = Mutex::new(());
    let mut wait = ScriptedWait::new(&lock, &[Err(io::ErrorKind::Interrupted), Ok(Some(5))], &[]);
    assert_eq!(wait_for_status(&lock, &mut wait), Ok(5));

    let mut wait = ScriptedWait::new(&lock, &[Err(io::ErrorKind::NotFound)], &[]);
    assert_eq!(
        wait_for_status(&lock, &mut wait),
        Err(io::ErrorKind::NotFound)
    );
    assert_eq!(wait.steps, [Step::Reap { guarded: true }]);
}
