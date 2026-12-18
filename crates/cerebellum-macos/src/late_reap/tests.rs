//! The late collector, driven through scripted waits so a child exits, stays
//! stuck or fails its wait on demand, and every wait it makes can be checked.

use super::*;
use std::collections::HashMap;
use std::sync::{mpsc, Arc, Mutex};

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
        reaper.sweep(script, |_, pid| reaped.push(pid));
    }
    reaped
}

#[test]
fn a_child_that_exits_after_the_hand_off_is_reaped_once_and_then_left_alone() {
    let mut script = Script::default().answer(10, [RUNNING, RUNNING, EXITED]);
    let mut reaper = LateReaper::default();
    assert!(reaper.admit(HandOff(0), LateChild::Alone(10)));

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
    assert!(reaper.admit(
        HandOff(0),
        LateChild::Pair {
            guardian: 20,
            target: 21
        }
    ));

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
    assert!(reaper.admit(
        HandOff(0),
        LateChild::Pair {
            guardian: 30,
            target: 31
        }
    ));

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
    assert!(reaper.admit(
        HandOff(0),
        LateChild::Pair {
            guardian: 32,
            target: 33
        }
    ));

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
    assert!(reaper.admit(
        HandOff(0),
        LateChild::Pair {
            guardian: 40,
            target: 41
        }
    ));
    assert!(reaper.admit(HandOff(0), LateChild::Alone(42)));
    assert!(reaper.admit(HandOff(0), LateChild::Alone(43)));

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
        assert!(!reaper.admit(HandOff(0), refused), "{refused:?}");
    }
    assert!(reaper.is_empty());

    assert!(reaper.admit(
        HandOff(0),
        LateChild::Pair {
            guardian: 51,
            target: 52
        }
    ));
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
        assert!(!reaper.admit(HandOff(0), duplicate), "{duplicate:?}");
    }

    // Each outstanding PID is waited for once per round, by one record.
    let mut script = Script::default().answer(51, [EXITED]).answer(52, [EXITED]);
    assert_eq!(sweep(&mut reaper, &mut script, 2), [51, 52]);
    assert_eq!(script.log, [51, 52]);

    // Once reaped, the PID is free for a new child of the launcher.
    assert!(reaper.admit(HandOff(0), LateChild::Alone(51)));
}

#[test]
fn each_report_names_the_hand_off_its_pid_came_in() {
    let mut script = Script::default()
        .answer(54, [EXITED])
        .answer(55, [EXITED])
        .answer(56, [RUNNING, EXITED]);
    let mut reaper = LateReaper::default();
    assert!(reaper.admit(
        HandOff(7),
        LateChild::Pair {
            guardian: 54,
            target: 55
        }
    ));
    assert!(reaper.admit(HandOff(8), LateChild::Alone(56)));

    let mut reports = Vec::new();
    for _ in 0..2 {
        reaper.sweep(&mut script, |hand_off, pid| reports.push((hand_off, pid)));
    }

    assert_eq!(
        reports,
        [(HandOff(7), 54), (HandOff(7), 55), (HandOff(8), 56)]
    );
}

#[test]
fn publishing_numbers_each_accepted_hand_off_and_refuses_what_it_would_never_wait_for() {
    let collector = Collector::new();

    assert_eq!(collector.publish(LateChild::Alone(0)), None);
    assert_eq!(
        collector.publish(LateChild::Pair {
            guardian: 57,
            target: 57
        }),
        None
    );
    let first = collector.publish(LateChild::Alone(57));
    let second = collector.publish(LateChild::Pair {
        guardian: 58,
        target: 59,
    });

    assert_eq!(first, Some(HandOff(0)));
    assert_eq!(second, Some(HandOff(1)));
    assert_eq!(
        collector.lock().pending,
        [
            (HandOff(0), LateChild::Alone(57)),
            (
                HandOff(1),
                LateChild::Pair {
                    guardian: 58,
                    target: 59
                }
            )
        ]
    );
}

/// A wait shared with the collector's thread, logging each wait.
fn shared_wait(script: Script) -> (Arc<Mutex<Script>>, impl LateWait + Send + 'static) {
    let shared = Arc::new(Mutex::new(script));
    let handle = Arc::clone(&shared);
    (shared, move |pid: c_int| {
        handle.lock().unwrap().try_reap(pid)
    })
}

/// A collector of the test's own. Its thread runs for the rest of the test
/// binary, as the launcher's does for the rest of the process, and sleeps
/// once nothing is outstanding.
fn test_collector() -> &'static Collector {
    Box::leak(Box::new(Collector::new()))
}

/// How long a test waits for a report before it fails. Far longer than any
/// round here takes, so it only ends a test whose collector is stuck.
const WATCHDOG: Duration = Duration::from_secs(10);

#[test]
fn the_service_reaps_late_exits_in_pair_order_and_then_goes_idle() {
    let (script, wait) = shared_wait(
        Script::default()
            .answer(60, [RUNNING, RUNNING, EXITED])
            .answer(61, [EXITED])
            .answer(62, [RUNNING, EXITED]),
    );
    let (reaped_send, reaped) = mpsc::channel();
    let collector = test_collector();
    start(
        collector,
        wait,
        Duration::from_millis(1),
        move |hand_off, pid| {
            let _ = reaped_send.send((hand_off, pid));
        },
    )
    .expect("start a collector");

    let pair = collector
        .publish(LateChild::Pair {
            guardian: 60,
            target: 61,
        })
        .expect("a pair is accepted");
    let alone = collector
        .publish(LateChild::Alone(62))
        .expect("a lone child is accepted");

    let mut order = Vec::new();
    for _ in 0..3 {
        order.push(
            reaped
                .recv_timeout(WATCHDOG)
                .expect("the collector reaped a late child"),
        );
    }
    let position = |report| order.iter().position(|held| *held == report).unwrap();
    assert!(
        position((pair, 60)) < position((pair, 61)),
        "target before guardian: {order:?}"
    );
    assert!(order.contains(&(alone, 62)), "{order:?}");

    // Nothing outstanding: no further waits however long it is left.
    let waits = script.lock().unwrap().log.len();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(
        script.lock().unwrap().log.len(),
        waits,
        "an idle collector kept waiting"
    );
    assert_eq!(script.lock().unwrap().waits_on(61), 1);

    // An idle collector still takes up the next hand-off.
    script.lock().unwrap().answers.insert(63, [EXITED].into());
    let later = collector
        .publish(LateChild::Alone(63))
        .expect("a later child is accepted");
    assert_eq!(reaped.recv_timeout(WATCHDOG), Ok((later, 63)));
}

#[test]
fn a_child_published_before_the_thread_starts_is_served_once_it_starts() {
    let (_script, wait) = shared_wait(Script::default().answer(70, [RUNNING, EXITED]));
    let collector = test_collector();
    let hand_off = collector
        .publish(LateChild::Alone(70))
        .expect("the child is accepted");

    let (reaped_send, reaped) = mpsc::channel();
    start(
        collector,
        wait,
        Duration::from_millis(1),
        move |hand_off, pid| {
            let _ = reaped_send.send((hand_off, pid));
        },
    )
    .expect("start a collector");

    assert_eq!(reaped.recv_timeout(WATCHDOG), Ok((hand_off, 70)));
}

#[test]
fn a_report_that_hands_off_another_child_is_made_with_the_queue_unlocked() {
    let (_script, wait) = shared_wait(Script::default().answer(80, [EXITED]).answer(81, [EXITED]));
    let collector = test_collector();
    let (reaped_send, reaped) = mpsc::channel();
    start(
        collector,
        wait,
        Duration::from_millis(1),
        move |hand_off, pid| {
            // Publishing from the report re-enters the queue: a report made under
            // its lock would deadlock the collector here.
            if pid == 80 {
                collector.publish(LateChild::Alone(81));
            }
            let _ = reaped_send.send((hand_off, pid));
        },
    )
    .expect("start a collector");

    let first = collector
        .publish(LateChild::Alone(80))
        .expect("the child is accepted");

    assert_eq!(reaped.recv_timeout(WATCHDOG), Ok((first, 80)));
    let (_, pid) = reaped
        .recv_timeout(WATCHDOG)
        .expect("the child handed off from a report was reaped");
    assert_eq!(pid, 81);
}

#[test]
fn a_wait_in_progress_never_holds_up_a_hand_off() {
    let (entered_send, entered) = mpsc::channel();
    let (finish_send, finish) = mpsc::channel::<()>();
    let (held_send, held) = mpsc::channel();
    let collector = test_collector();
    let (reaped_send, reaped) = mpsc::channel();
    let mut finished = false;
    start(
        collector,
        move |pid: c_int| {
            if pid == 90 && !finished {
                // Only an explicit release proves publication finished while
                // this wait was still in progress. A watchdog expiry does not.
                let _ = entered_send.send(());
                let _ = held_send.send(finish.recv_timeout(WATCHDOG * 2));
                finished = true;
            }
            Ok(Some(0))
        },
        Duration::from_millis(1),
        move |hand_off, pid| {
            let _ = reaped_send.send((hand_off, pid));
        },
    )
    .expect("start a collector");

    let first = collector
        .publish(LateChild::Alone(90))
        .expect("the child is accepted");
    entered
        .recv_timeout(WATCHDOG)
        .expect("the collector began its wait");

    // Published from another thread, so a publish blocked by the wait ends
    // the test at the watchdog instead of hanging it.
    let (published_send, published) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = published_send.send(collector.publish(LateChild::Alone(91)));
    });
    let second = published
        .recv_timeout(WATCHDOG)
        .expect("a hand-off waited for a wait in progress")
        .expect("the child is accepted");
    finish_send.send(()).expect("end the held wait");
    assert_eq!(held.recv_timeout(WATCHDOG), Ok(Ok(())));

    assert_eq!(reaped.recv_timeout(WATCHDOG), Ok((first, 90)));
    assert_eq!(reaped.recv_timeout(WATCHDOG), Ok((second, 91)));
}

#[test]
fn a_start_that_fails_is_tried_again_and_one_that_succeeded_is_not_repeated() {
    let started = Mutex::new(false);
    let mut attempts = 0;

    let failed = start_once(&started, || {
        attempts += 1;
        Err(io::ErrorKind::WouldBlock.into())
    });
    assert_eq!(
        failed.map_err(|error| error.kind()),
        Err(io::ErrorKind::WouldBlock)
    );
    assert!(
        !*started.lock().unwrap(),
        "a failed start counted as started"
    );

    for _ in 0..2 {
        start_once(&started, || {
            attempts += 1;
            Ok(())
        })
        .expect("the retry starts the collector");
    }

    assert_eq!(attempts, 2, "one failed start, then exactly one more");
    assert!(*started.lock().unwrap());
}
