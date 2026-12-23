//! The one further front after a front that only measured the restore: what it
//! does, and everything between the two fronts that stops it.

use super::*;
use std::cell::Cell;
use std::rc::Rc;

/// The bound of a takeover gesture, which keeps no restore history on disk.
const GESTURE_BOUND: u64 = 300;

/// How long a confirmed front takes on a real desk.
const FRONT_MS: u64 = 39;

struct Call<'a> {
    predictor: Option<&'a RestorePredictor>,
    bound: u64,
    admission: FrontingAdmission,
    cancelled: &'a dyn Fn() -> bool,
}

impl Call<'_> {
    fn run(self, desk: &mut FakeDesk) -> BracketReport {
        run_fronting_bracket_with_predictor(
            desk,
            &mut UserIdleEstimator::new(),
            BracketPlan {
                maximum_interval_ms: self.bound,
                ..plan(1)
            },
            self.admission,
            self.cancelled,
            self.predictor,
        )
        .report
    }
}

/// One cold keystroke call with a restore predictor, and one cold gesture
/// without one, each on a desk that `prepare` set up.
fn cold_calls(
    prepare: impl Fn(&mut FakeDesk),
    cancelled: &dyn Fn() -> bool,
    mut check: impl FnMut(&str, BracketReport, FakeDesk),
) {
    let predictor = RestorePredictor::open(None);
    for (name, predictor, bound) in [
        ("shortcut", Some(&predictor), 200),
        ("gesture", None, GESTURE_BOUND),
    ] {
        let mut desk = cold_desk();
        prepare(&mut desk);
        let report = Call {
            predictor,
            bound,
            admission: admitted(),
            cancelled,
        }
        .run(&mut desk);
        check(name, report, desk);
    }
}

fn cold_desk() -> FakeDesk {
    let mut desk = FakeDesk::new();
    desk.restore_latencies = latency::RestoreLatencies::new();
    desk.front_latency_ms = FRONT_MS;
    desk
}

/// A bracket whose first front was made and put back, and which then stopped
/// without another front request or a post.
fn assert_stopped_between(name: &str, report: &BracketReport, desk: &FakeDesk) {
    assert_eq!(desk.front_requests, [TARGET, PREVIOUS], "{name}");
    assert!(desk.posted.is_empty(), "{name}");
    assert_eq!(report.chunks, 1, "{name}: {report:?}");
    assert_eq!(report.posts_returned, 0, "{name}");
    assert_eq!(report.restore, RestoreStatus::Restored, "{name}");
    assert!(report.restore_calibrated, "{name}");
}

#[test]
fn a_cold_call_measures_and_then_posts_exactly_once() {
    cold_calls(
        |_| {},
        &|| false,
        |name, report, desk| {
            assert_eq!(report.stop, None, "{name}: {report:?}");
            assert_eq!(desk.posted, [0], "{name}");
            assert_eq!(
                desk.front_requests,
                [TARGET, PREVIOUS, TARGET, PREVIOUS],
                "{name}"
            );
            assert_eq!(report.chunks, 2, "{name}");
            // The second front, the longer one: 40 ms to come forward on a
            // 2 ms poll, a 4 ms post, and 40 ms back. Not both fronts' sum.
            assert_eq!(report.longest_fronted_interval_ms, 84, "{name}");
            assert!(report.restore_calibrated, "{name}");
            assert!(!report.only_measured(), "{name}");
            assert_eq!(desk.frontmost, Some(PREVIOUS), "{name}");
        },
    );
}

/// The person can show in any one of the observers alone. Our own first
/// front shows in none of them.
#[test]
fn the_persons_input_between_the_fronts_stops_the_call_with_nothing_posted() {
    type Input = fn(&mut FakeDesk);
    let inputs: [(&str, Input); 3] = [
        ("tap", |desk| {
            desk.tap_events.push(SourcedInputEvent {
                source_unix_process_id: 0,
                detection_latency_ms: 1,
                platform_delivery_latency_ms: None,
            });
        }),
        ("hardware observer", |desk| {
            desk.hardware_input_ms = Some(desk.now);
        }),
        ("hardware table", |desk| {
            desk.evidence = Some(MarkerTailEvidence {
                observer_live: true,
                deliberate_idle: IdleReading::Milliseconds(0),
            });
        }),
    ];
    for (observer, input) in inputs {
        cold_calls(
            |desk| {
                desk.between_fronts = Some(Box::new(move |desk| {
                    input(desk);
                    true
                }));
            },
            &|| false,
            |name, report, desk| {
                let name = format!("{name}, {observer}");
                assert_stopped_between(&name, &report, &desk);
                assert!(
                    matches!(&report.stop, Some(BracketStop::Aborted(abort))
                        if abort.reason == AbortReason::UserSeizedControl),
                    "{name}: {:?}",
                    report.stop
                );
            },
        );
    }
}

#[test]
fn an_observer_that_cannot_vouch_for_the_time_between_stops_the_call() {
    type Loss = fn(&mut FakeDesk);
    let losses: [(&str, Loss); 3] = [
        ("process-wide observer", |desk| desk.observer_lost = true),
        ("tap", |desk| {
            desk.evidence = Some(MarkerTailEvidence {
                observer_live: false,
                deliberate_idle: IdleReading::Milliseconds(60_000),
            });
        }),
        ("hardware table", |desk| {
            desk.evidence = Some(MarkerTailEvidence {
                observer_live: true,
                deliberate_idle: IdleReading::Unreadable(
                    crate::platform::IdleUnreadable::TableUnavailable,
                ),
            });
        }),
    ];
    for (observer, loss) in losses {
        cold_calls(
            |desk| {
                desk.between_fronts = Some(Box::new(move |desk| {
                    loss(desk);
                    true
                }));
            },
            &|| false,
            |name, report, desk| {
                let name = format!("{name}, {observer}");
                assert_stopped_between(&name, &report, &desk);
                assert_eq!(report.stop, Some(BracketStop::BoundExceeded), "{name}");
                assert!(report.only_measured(), "{name}");
            },
        );
    }
}

#[test]
fn an_application_that_came_forward_between_the_fronts_is_the_one_put_back() {
    cold_calls(
        |desk| {
            desk.between_fronts = Some(Box::new(|desk| {
                desk.set_frontmost(THIRD);
                true
            }));
        },
        &|| false,
        |name, report, desk| {
            assert_eq!(report.stop, None, "{name}: {report:?}");
            assert_eq!(
                desk.front_requests,
                [TARGET, PREVIOUS, TARGET, THIRD],
                "{name}"
            );
            assert_eq!(desk.posted, [0], "{name}");
            assert_eq!(report.previous_frontmost, Some(THIRD), "{name}");
            assert_eq!(report.restore, RestoreStatus::Restored, "{name}");
            assert_eq!(desk.frontmost, Some(THIRD), "{name}");
        },
    );
}

#[test]
fn a_target_that_is_already_in_front_or_an_unreadable_front_stops_the_call() {
    for front in [Some(TARGET), None] {
        cold_calls(
            |desk| {
                desk.between_fronts = Some(Box::new(move |desk| {
                    desk.frontmost = front;
                    true
                }));
            },
            &|| false,
            |name, report, desk| {
                assert_stopped_between(name, &report, &desk);
                assert_eq!(report.stop, Some(BracketStop::BoundExceeded), "{name}");
            },
        );
    }
}

/// Before the host's own checks, and during them.
#[test]
fn a_cancel_between_the_fronts_stops_the_call() {
    for at_host in [false, true] {
        let cancelled = Rc::new(Cell::new(false));
        let signal = Rc::clone(&cancelled);
        let fronts_seen = Rc::new(Cell::new(false));
        let seen = Rc::clone(&fronts_seen);
        let poll = || cancelled.get();
        let mut desk = cold_desk();
        if at_host {
            desk.between_fronts = Some(Box::new(move |_| {
                signal.set(true);
                true
            }));
            let report = Call {
                predictor: None,
                bound: GESTURE_BOUND,
                admission: admitted(),
                cancelled: &poll,
            }
            .run(&mut desk);
            assert_stopped_between("at the host", &report, &desk);
            assert_eq!(report.stop, Some(BracketStop::Cancelled));
        } else {
            // The bracket asks at the start of the first chunk, then while
            // the target comes forward, then at the start of the second.
            let asked = Cell::new(0);
            let started_again = || {
                asked.set(asked.get() + 1);
                asked.get() > 1 + usize::try_from(FRONT_MS.div_ceil(FRONTING_POLL_MS)).unwrap() + 1
            };
            desk.between_fronts = Some(Box::new(move |_| {
                seen.set(true);
                true
            }));
            let report = Call {
                predictor: None,
                bound: GESTURE_BOUND,
                admission: admitted(),
                cancelled: &started_again,
            }
            .run(&mut desk);
            assert_stopped_between("at the chunk", &report, &desk);
            assert_eq!(report.stop, Some(BracketStop::Cancelled));
            assert!(!fronts_seen.get(), "stopped before the host was asked");
        }
    }
}

#[test]
fn a_host_that_refuses_the_second_front_leaves_a_call_that_only_measured() {
    cold_calls(
        |desk| desk.between_fronts = Some(Box::new(|_| false)),
        &|| false,
        |name, report, desk| {
            assert_stopped_between(name, &report, &desk);
            assert_eq!(report.stop, Some(BracketStop::BoundExceeded), "{name}");
            assert!(report.only_measured(), "{name}");
        },
    );
}

/// A second front that turns out too slow for the action is not followed by
/// another measurement or another front.
#[test]
fn a_call_measures_once_and_fronts_at_most_twice() {
    cold_calls(
        |desk| {
            desk.between_fronts = Some(Box::new(|desk| {
                desk.front_latency_ms = 170;
                true
            }));
        },
        &|| false,
        |name, report, desk| {
            assert_eq!(
                desk.front_requests,
                [TARGET, PREVIOUS, TARGET, PREVIOUS],
                "{name}"
            );
            assert!(desk.posted.is_empty(), "{name}");
            assert_eq!(report.stop, Some(BracketStop::BoundExceeded), "{name}");
            assert_eq!(report.chunks, 2, "{name}");
            assert!(report.restore_calibrated, "{name}");
            assert!(!report.only_measured(), "{name}: the second front did more");
        },
    );
}

#[test]
fn a_gesture_goes_on_only_after_a_quick_restore_the_person_did_not_touch() {
    type Setup = fn(&mut FakeDesk);
    let setups: [(&str, FrontingAdmission, Setup); 3] = [
        ("over the bound", admitted(), |desk| {
            desk.restore_wait_ms = Some(RESTORE_WAIT_MS);
            desk.restore_latency_ms = Some(GESTURE_BOUND - 10);
        }),
        ("the person's input in front", admitted(), |desk| {
            desk.input_at = Some(FRONT_MS - 1);
        }),
        // An unadmitted bracket does not watch for the person while it
        // restores, so it stops as it always has.
        ("unadmitted", FrontingAdmission::default(), |_| {}),
    ];
    for (name, admission, setup) in setups {
        let mut desk = cold_desk();
        setup(&mut desk);
        let report = Call {
            predictor: None,
            bound: GESTURE_BOUND,
            admission,
            cancelled: &|| false,
        }
        .run(&mut desk);
        assert_eq!(desk.front_requests, [TARGET, PREVIOUS], "{name}");
        assert!(desk.posted.is_empty(), "{name}");
        assert_eq!(report.stop, Some(BracketStop::BoundExceeded), "{name}");
        assert!(!report.restore_calibrated, "{name}");
    }
}

/// A slow restore that is already known is not a missing measurement: the
/// gesture is refused as before, with one front.
#[test]
fn a_gesture_refused_for_known_slow_restores_does_not_front_again() {
    let mut desk = cold_desk();
    desk.restore_latencies.record(290);
    let report = Call {
        predictor: None,
        bound: GESTURE_BOUND,
        admission: admitted(),
        cancelled: &|| false,
    }
    .run(&mut desk);
    assert_eq!(desk.front_requests, [TARGET, PREVIOUS]);
    assert!(desk.posted.is_empty());
    assert!(report.waiting_out_slow_restore, "{report:?}");
    assert!(!report.restore_calibrated);
}

#[test]
fn a_cold_picture_is_read_once_in_the_second_front() {
    let predictor = RestorePredictor::open(None);
    let mut desk = cold_desk();
    let mut reads = 0;
    let report = run_fronting_read_with_predictor(
        &mut desk,
        &mut UserIdleEstimator::new(),
        BracketPlan {
            maximum_interval_ms: 200,
            ..plan(1)
        },
        admitted(),
        &|| false,
        &mut || reads += 1,
        Some(&predictor),
    )
    .report;
    assert_eq!(reads, 1);
    assert_eq!(report.chunks, 2);
    assert!(report.held(200), "{report:?}");
    assert_eq!(desk.front_requests, [TARGET, PREVIOUS, TARGET, PREVIOUS]);
}
