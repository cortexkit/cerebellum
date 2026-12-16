//! The late collector, driven through scripted waits so a child exits, stays
//! stuck or fails its wait on demand, and every wait it makes can be checked.

use super::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// A scripted wait: each PID answers from its own queue, then with its last
/// answer for good. Every wait is logged in order.
#[derive(Default)]
struct Script {
    answers: HashMap<c_int, VecDeque<Result<Option<c_int>, io::ErrorKind>>>,
    log: Vec<c_int>,
}

impl Script {
    fn answer(
        mut self,
        pid: c_int,
        answers: impl IntoIterator<Item = Result<Option<c_int>, io::ErrorKind>>,
    ) -> Self {
        self.answers.insert(pid, answers.into_iter().collect());
        self
    }

    fn waits_on(&self, pid: c_int) -> usize {
        self.log.iter().filter(|waited| **waited == pid).count()
    }
}

impl LateWait for Script {
    fn try_reap(&mut self, pid: c_int) -> Result<Option<c_int>, io::ErrorKind> {
        self.log.push(pid);
        let answers = self
            .answers
            .get_mut(&pid)
            .expect("the collector waited on a PID it was never handed");
        if answers.len() > 1 {
            answers.pop_front().unwrap()
        } else {
            *answers.front().unwrap()
        }
    }
}

const RUNNING: Result<Option<c_int>, io::ErrorKind> = Ok(None);
const EXITED: Result<Option<c_int>, io::ErrorKind> = Ok(Some(9));
/// Stands in for `waitpid`'s `ECHILD` (no such child to wait for), which has
/// no stable `ErrorKind` of its own.
const NOT_OURS: Result<Option<c_int>, io::ErrorKind> = Err(io::ErrorKind::NotFound);

/// Run `rounds` rounds and return every PID reaped, in order.
fn sweep(reaper: &mut LateReaper, script: &mut Script, rounds: usize) -> Vec<c_int> {
    let mut reaped = Vec::new();
    for _ in 0..rounds {
        reaper.sweep(script, |pid| reaped.push(pid));
    }
    reaped
}

#[test]
fn a_child_that_exits_after_the_hand_off_is_reaped_once_and_then_left_alone() {
    let mut script = Script::default().answer(10, [RUNNING, RUNNING, EXITED]);
    let mut reaper = LateReaper::default();
    assert!(reaper.admit(LateChild::Alone(10)));

    assert_eq!(sweep(&mut reaper, &mut script, 2), []);
    assert!(!reaper.is_empty(), "a running child was given up on");
    assert_eq!(sweep(&mut reaper, &mut script, 1), [10]);
    assert!(reaper.is_empty());

    assert_eq!(sweep(&mut reaper, &mut script, 3), []);
    assert_eq!(script.log, [10, 10, 10], "one wait per round, none after");
}

#[test]
fn a_pairs_target_is_waited_for_only_after_its_guardian_is_reaped() {
    // The target is reapable from the start; the guardian exits late.
    let mut script = Script::default()
        .answer(
            20,
            [RUNNING, Err(io::ErrorKind::Interrupted), RUNNING, EXITED],
        )
        .answer(21, [EXITED]);
    let mut reaper = LateReaper::default();
    assert!(reaper.admit(LateChild::Pair {
        guardian: 20,
        target: 21
    }));

    assert_eq!(sweep(&mut reaper, &mut script, 3), []);
    assert_eq!(script.waits_on(21), 0, "the target was waited for early");
    assert_eq!(sweep(&mut reaper, &mut script, 1), [20, 21]);
    assert_eq!(script.log, [20, 20, 20, 20, 21]);
    assert!(reaper.is_empty());
}

#[test]
fn a_guardian_whose_wait_fails_takes_its_target_with_it_unwaited() {
    let mut script = Script::default()
        .answer(30, [RUNNING, NOT_OURS])
        .answer(31, [EXITED]);
    let mut reaper = LateReaper::default();
    assert!(reaper.admit(LateChild::Pair {
        guardian: 30,
        target: 31
    }));

    assert_eq!(sweep(&mut reaper, &mut script, 4), []);

    assert!(reaper.is_empty());
    assert_eq!(script.log, [30, 30], "no fallback to the target, no retry");
}

#[test]
fn a_reaped_guardian_whose_target_wait_fails_is_not_retried() {
    let mut script = Script::default()
        .answer(32, [EXITED])
        .answer(33, [NOT_OURS]);
    let mut reaper = LateReaper::default();
    assert!(reaper.admit(LateChild::Pair {
        guardian: 32,
        target: 33
    }));

    assert_eq!(sweep(&mut reaper, &mut script, 3), [32]);
    assert!(reaper.is_empty());
    assert_eq!(script.log, [32, 33]);
}

#[test]
fn a_stuck_first_pair_does_not_hold_up_children_handed_off_after_it() {
    let mut script = Script::default()
        .answer(40, [RUNNING])
        .answer(41, [EXITED])
        .answer(42, [RUNNING, EXITED])
        .answer(43, [EXITED]);
    let mut reaper = LateReaper::default();
    assert!(reaper.admit(LateChild::Pair {
        guardian: 40,
        target: 41
    }));
    assert!(reaper.admit(LateChild::Alone(42)));
    assert!(reaper.admit(LateChild::Alone(43)));

    assert_eq!(sweep(&mut reaper, &mut script, 1), [43]);
    assert_eq!(sweep(&mut reaper, &mut script, 1), [42]);
    assert_eq!(sweep(&mut reaper, &mut script, 5), []);

    assert_eq!(
        script.waits_on(40),
        7,
        "one wait per round on the stuck guardian"
    );
    assert_eq!(script.waits_on(41), 0, "its target stays unwaited");
    assert_eq!(script.waits_on(42), 2);
    assert_eq!(script.waits_on(43), 1);
    assert!(!reaper.is_empty());
}

#[test]
fn only_distinct_positive_pids_not_already_outstanding_are_admitted() {
    let mut reaper = LateReaper::default();
    for refused in [
        LateChild::Alone(0),
        LateChild::Alone(-1),
        LateChild::Pair {
            guardian: -1,
            target: 50,
        },
        LateChild::Pair {
            guardian: 50,
            target: 0,
        },
        LateChild::Pair {
            guardian: 50,
            target: 50,
        },
    ] {
        assert!(!reaper.admit(refused), "{refused:?}");
    }
    assert!(reaper.is_empty());

    assert!(reaper.admit(LateChild::Pair {
        guardian: 51,
        target: 52
    }));
    for duplicate in [
        LateChild::Alone(51),
        LateChild::Alone(52),
        LateChild::Pair {
            guardian: 52,
            target: 53,
        },
        LateChild::Pair {
            guardian: 53,
            target: 51,
        },
    ] {
        assert!(!reaper.admit(duplicate), "{duplicate:?}");
    }

    // Each outstanding PID is waited for once per round, by one record.
    let mut script = Script::default().answer(51, [EXITED]).answer(52, [EXITED]);
    assert_eq!(sweep(&mut reaper, &mut script, 2), [51, 52]);
    assert_eq!(script.log, [51, 52]);

    // Once reaped, the PID is free for a new child of the launcher.
    assert!(reaper.admit(LateChild::Alone(51)));
}

/// A wait shared with the collector's thread, logging each wait.
fn shared_wait(script: Script) -> (Arc<Mutex<Script>>, impl LateWait + Send + 'static) {
    let shared = Arc::new(Mutex::new(script));
    let handle = Arc::clone(&shared);
    (shared, move |pid: c_int| {
        handle.lock().unwrap().try_reap(pid)
    })
}

#[test]
fn the_service_reaps_late_exits_in_pair_order_and_then_goes_idle() {
    let (script, wait) = shared_wait(
        Script::default()
            .answer(60, [RUNNING, RUNNING, EXITED])
            .answer(61, [EXITED])
            .answer(62, [RUNNING, EXITED]),
    );
    let (reaped_send, reaped) = mpsc::channel();
    let collector = start(wait, Duration::from_millis(1), move |pid| {
        let _ = reaped_send.send(pid);
    })
    .expect("start a collector");

    collector
        .send(LateChild::Pair {
            guardian: 60,
            target: 61,
        })
        .unwrap();
    collector.send(LateChild::Alone(62)).unwrap();

    let mut order = Vec::new();
    for _ in 0..3 {
        order.push(
            reaped
                .recv_timeout(Duration::from_secs(10))
                .expect("the collector reaped a late child"),
        );
    }
    let position = |pid| order.iter().position(|reaped| *reaped == pid).unwrap();
    assert!(
        position(60) < position(61),
        "target before guardian: {order:?}"
    );
    assert!(order.contains(&62), "{order:?}");

    // Nothing outstanding: no further waits however long it is left.
    let waits = script.lock().unwrap().log.len();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(
        script.lock().unwrap().log.len(),
        waits,
        "an idle collector kept waiting"
    );
    assert_eq!(script.lock().unwrap().waits_on(61), 1);

    // Dropping the last sender ends the idle thread, which drops `reaped_send`.
    drop(collector);
    assert_eq!(
        reaped.recv_timeout(Duration::from_secs(10)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}

#[test]
fn the_service_keeps_serving_outstanding_children_after_its_senders_are_gone() {
    let (_script, wait) = shared_wait(Script::default().answer(70, [RUNNING, RUNNING, EXITED]));
    let (reaped_send, reaped) = mpsc::channel();
    let collector = start(wait, Duration::from_millis(1), move |pid| {
        let _ = reaped_send.send(pid);
    })
    .expect("start a collector");

    collector.send(LateChild::Alone(70)).unwrap();
    drop(collector);

    assert_eq!(reaped.recv_timeout(Duration::from_secs(10)), Ok(70));
    assert_eq!(
        reaped.recv_timeout(Duration::from_secs(10)),
        Err(mpsc::RecvTimeoutError::Disconnected),
        "the thread did not end once nothing was outstanding"
    );
}
