use super::*;
use crate::dispatch::{BracketOutcome, CutoffGate, HeartbeatMarker, OBSERVED_DISPATCH_IDLE_MS};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

const ORIGINAL: u32 = 1;
const TARGET: u32 = 2;
const SIBLING: u32 = 3;

struct Screen {
    front: Option<u32>,
    desktop_safe: bool,
    original_safe: bool,
    original_elevated: bool,
    original_present: bool,
    deny_front: bool,
    accept_without_move: bool,
    deny_restore: bool,
    /// Another program has registered the shortcut that is to be sent.
    shortcut_taken: bool,
    activate_after_ms: u64,
    writes: Vec<u32>,
    foreground_reads: usize,
}

impl Default for Screen {
    fn default() -> Self {
        Self {
            front: Some(ORIGINAL),
            desktop_safe: true,
            original_safe: true,
            original_elevated: false,
            original_present: true,
            deny_front: false,
            accept_without_move: false,
            deny_restore: false,
            shortcut_taken: false,
            activate_after_ms: 0,
            writes: Vec::new(),
            foreground_reads: 0,
        }
    }
}

struct Desk {
    screen: Mutex<Screen>,
    start: Instant,
}

impl Desktop for Desk {
    type Window = u32;

    fn now(&self) -> u64 {
        crate::fronting_clock::now()
            .duration_since(self.start)
            .as_millis() as u64
    }
    fn pause(&self, ms: u64) {
        assert!(crate::fronting_clock::advance(Duration::from_millis(ms)));
    }
    fn safe(&self) -> bool {
        self.screen.lock().unwrap().desktop_safe
    }
    fn foreground(&self) -> Option<u32> {
        let mut screen = self.screen.lock().unwrap();
        screen.foreground_reads += 1;
        screen.front
    }
    fn bind(&self, number: u32) -> Option<u32> {
        Some(number)
    }
    fn number(&self, window: &u32) -> u32 {
        *window
    }
    fn pid(&self, window: &u32) -> u32 {
        if *window == ORIGINAL {
            10
        } else {
            20
        }
    }
    fn current(&self, window: &u32) -> bool {
        *window != ORIGINAL || self.screen.lock().unwrap().original_present
    }
    fn safe_integrity(&self, window: &u32) -> bool {
        *window != ORIGINAL || self.screen.lock().unwrap().original_safe
    }
    fn previous_integrity_stop(&self, window: &u32) -> Option<BracketStop> {
        let integrity = if *window == ORIGINAL && self.screen.lock().unwrap().original_elevated {
            TokenIntegrity::Elevated
        } else if self.safe_integrity(window) {
            TokenIntegrity::Safe
        } else {
            TokenIntegrity::Unreadable
        };
        integrity_refusal(integrity).map(PreflightRefusal::bracket_stop)
    }
    fn shortcut_leaves_app(&self) -> bool {
        self.screen.lock().unwrap().shortcut_taken
    }
    fn activate(&self, window: &u32) -> bool {
        let mut screen = self.screen.lock().unwrap();
        screen.writes.push(*window);
        if (*window == TARGET && screen.deny_front) || (*window == ORIGINAL && screen.deny_restore)
        {
            return false;
        }
        if *window == TARGET {
            if screen.accept_without_move {
                return true;
            }
            self.pause(screen.activate_after_ms);
        }
        screen.front = Some(*window);
        true
    }
}

#[derive(Default)]
struct Echo(AtomicUsize, Arc<AtomicBool>);

impl Observer for Echo {
    fn may_front(&self) -> bool {
        !self.1.load(Ordering::Relaxed)
    }
    fn idle(&self) -> IdleReading {
        IdleReading::Milliseconds(OBSERVED_DISPATCH_IDLE_MS + 1)
    }
    fn drain(&self) -> Vec<SourcedInputEvent> {
        Vec::new()
    }
    fn probe(&self) -> HeartbeatProbe {
        self.0.fetch_add(1, Ordering::Relaxed);
        HeartbeatProbe {
            marker: HeartbeatMarker::new(1),
            posted_at_ms: 0,
            our_pid: i64::from(std::process::id()),
        }
    }
    fn echo(&self, probe: HeartbeatProbe, _: &mut SeizeWatcher) -> HeartbeatObservation {
        HeartbeatObservation::Seen {
            marker: probe.marker,
            source_unix_process_id: probe.our_pid,
            observed_at_ms: probe.posted_at_ms,
        }
    }
    fn snapshot(&self) -> Option<HardwareInputSnapshot> {
        Some(HardwareInputSnapshot {
            coverage_start_ms: 0,
            last_input_ms: None,
        })
    }
}

#[derive(Default)]
struct Hooks {
    restore: Option<(u32, u32, Box<dyn FrontingRestoreHost>)>,
    finished: Option<BracketReport>,
    denied: bool,
    /// Set when the permission to bring the app forward is asked for.
    asked: Arc<AtomicBool>,
}

impl FrontedDispatchHooks for Hooks {
    fn prepare_next_windows_piece(&mut self) -> bool {
        self.restore.is_none()
            && self
                .finished
                .as_ref()
                .is_some_and(|report| report.restore == RestoreStatus::Restored)
    }

    fn register(
        &mut self,
        previous: u32,
        target: u32,
        mut host: Box<dyn FrontingRestoreHost>,
        _: &Arc<CutoffGate>,
    ) -> bool {
        assert!(host.remember_previous(previous));
        self.restore = Some((previous, target, host));
        true
    }
    fn restore_reserve_ms(&self) -> Option<u64> {
        Some(50)
    }
    fn front_permission(&self) -> Option<crate::dispatch::MayAct> {
        self.asked.store(true, Ordering::Relaxed);
        crate::dispatch::may_act(
            &crate::dispatch::OpenGate,
            || true,
            &cerebellum_core::dispatch_witness::DispatchWitness::outside_tool_calls(),
        )
        .ok()
    }
    fn begin_front_attempt(
        &mut self,
        _: u64,
        leave: crate::dispatch::MayAct,
    ) -> Option<crate::dispatch::MayAct> {
        (true).then_some(leave)
    }
    fn front_attempt_returned(&mut self) {}
    fn front_attempt_denied(&mut self) {
        self.denied = true;
    }
    fn decide_restore(&mut self) -> HookedRestore {
        let (previous, target, mut host) = self.restore.take().unwrap();
        let status = match host.frontmost_pid() {
            Some(pid) if pid == previous && self.denied => RestoreStatus::NotNeeded,
            Some(pid) if pid == previous => RestoreStatus::Failed {
                left_in_front: Some(pid),
            },
            Some(pid) if pid == target => {
                if host.request_front(previous) && host.frontmost_pid() == Some(previous) {
                    RestoreStatus::Restored
                } else {
                    RestoreStatus::Failed {
                        left_in_front: host.frontmost_pid(),
                    }
                }
            }
            now_front => RestoreStatus::SkippedPerson { now_front },
        };
        HookedRestore {
            restore: status,
            person_input_during_fronting: false,
            input_coverage_unavailable: false,
            restore_ms: None,
        }
    }
    fn forgo_restore(&mut self) {
        panic!("picture holds no input");
    }
    fn finished(&mut self, outcome: &BracketOutcome) {
        self.finished = Some(outcome.report.clone());
    }
}

fn scripted_pieces(deny_restore: bool, cancel_after_one: bool) -> (BracketReport, Vec<u32>) {
    crate::fronting_clock::FakeClock::frozen().run(|| {
        let desk = Arc::new(Desk {
            screen: Mutex::new(Screen {
                deny_restore,
                ..Screen::default()
            }),
            start: crate::fronting_clock::now(),
        });
        let observer = Arc::new(Echo::default());
        let sent = std::cell::Cell::new(0);
        let report = run_pieces(
            || 3,
            &mut Hooks::default(),
            || (cancel_after_one && sent.get() == 1).then_some(BracketStop::Cancelled),
            |index, hooks| {
                assert_eq!(
                    desk.screen.lock().unwrap().front,
                    Some(ORIGINAL),
                    "piece {index} starts after restore"
                );
                run(
                    Arc::clone(&desk),
                    || Ok(TARGET),
                    Some(observer.clone()),
                    BracketPlan {
                        target_pid: desk.pid(&TARGET),
                        units: 1,
                        maximum_interval_ms: 300,
                        maximum_seize_detection_latency_ms: 50,
                    },
                    hooks,
                    &|| false,
                    Work::Dispatch(&mut |_, _| {
                        assert_eq!(desk.screen.lock().unwrap().front, Some(TARGET));
                        sent.set(sent.get() + 1);
                        Ok(UnitPosted {
                            posts_returned: 2,
                            generation_verifications: 2,
                        })
                    }),
                )
            },
        )
        .unwrap();
        let writes = desk.screen.lock().unwrap().writes.clone();
        (report, writes)
    })
}

#[test]
fn windows_touch_between_pieces_stops_them_like_the_persons_own_input() {
    let idle = NativeObserver::keyboard_only_probe_for_test(Arc::default());
    assert_eq!(stop_between_pieces(&idle, &|| false), None);
    let touched = NativeObserver::touched_for_test();
    // The hooks report nothing for a touch.
    assert!(!touched.person());
    assert_eq!(
        stop_between_pieces(&touched, &|| false),
        Some(BracketStop::PostFailed(super::super::pieces::failure(
            "person_active"
        )))
    );
}

#[test]
fn windows_person_is_named_although_their_input_also_made_the_observer_miss_an_echo() {
    crate::fronting_clock::FakeClock::frozen().run(|| {
        let observer = NativeObserver::keyboard_only_probe_for_test(Arc::default());
        observer.probe();
        let reason = |observer| {
            stop_between_pieces(observer, &|| false).map(|stop| match stop {
                BracketStop::PostFailed(failure) => failure.refusal,
                stop => panic!("{stop:?}"),
            })
        };
        let refusal = |reason| Some(super::super::pieces::failure(reason).refusal);
        assert!(observer.lost());
        assert_eq!(reason(&observer), refusal("observer_lost"));
        observer.person_types_for_test();
        assert_eq!(reason(&observer), refusal("person_active"));
    });
}

#[test]
fn windows_reply_tells_of_the_persons_input_also_when_the_watch_was_lost() {
    crate::fronting_clock::FakeClock::frozen().run(|| {
        let observer = NativeObserver::keyboard_only_probe_for_test(Arc::default());
        observer.probe();
        assert!(observer.lost());
        assert!(!input_progress(None, &observer).person_input_swallowed);
        assert!(observer.person_types_for_test(), "kept from the app");
        assert!(input_progress(None, &observer).person_input_swallowed);
    });
}

#[test]
fn windows_each_piece_fronts_only_after_the_previous_piece_restored() {
    let (report, writes) = scripted_pieces(false, false);
    assert_eq!(
        writes,
        [TARGET, ORIGINAL, TARGET, ORIGINAL, TARGET, ORIGINAL]
    );
    assert_eq!(report.units_posted, 3);
    assert_eq!(report.stop, None);
}

/// The look at the person's input before the permission is too old after it.
#[test]
fn windows_a_person_who_types_during_the_permission_keeps_their_window() {
    crate::fronting_clock::FakeClock::frozen().run(|| {
        let desk = Arc::new(Desk {
            screen: Mutex::new(Screen::default()),
            start: crate::fronting_clock::now(),
        });
        let typing = Arc::new(AtomicBool::new(false));
        let mut hooks = Hooks {
            asked: Arc::clone(&typing),
            ..Hooks::default()
        };
        let report = run(
            Arc::clone(&desk),
            || Ok(TARGET),
            Some(Arc::new(Echo(AtomicUsize::new(0), Arc::clone(&typing)))),
            BracketPlan {
                target_pid: desk.pid(&TARGET),
                units: 1,
                maximum_interval_ms: 300,
                maximum_seize_detection_latency_ms: 50,
            },
            &mut hooks,
            &|| false,
            Work::Dispatch(&mut |_, _| panic!("nothing is sent")),
        )
        .unwrap();
        assert!(
            typing.load(Ordering::Relaxed),
            "the permission was asked for"
        );
        assert_eq!(report.units_posted, 0);
        assert!(report.stop.is_some());
        let screen = desk.screen.lock().unwrap();
        assert_eq!(screen.front, Some(ORIGINAL));
        assert!(!screen.writes.contains(&TARGET), "{:?}", screen.writes);
    });
}

/// Every reason for which the focus found in front stops the input.
#[test]
fn windows_refused_focus_in_front_sends_nothing_and_puts_the_window_back() {
    for reason in [
        "focus_not_known",
        "secure_field_focused",
        "focus_unreadable",
        "caret_unavailable",
        "person_active",
    ] {
        crate::fronting_clock::FakeClock::frozen().run(|| {
            let desk = Arc::new(Desk {
                screen: Mutex::new(Screen::default()),
                start: crate::fronting_clock::now(),
            });
            let observer = Arc::new(Echo::default());
            let units = std::cell::Cell::new(0);
            let report = run_pieces(
                || 3,
                &mut Hooks::default(),
                || None,
                |_, hooks| {
                    run(
                        Arc::clone(&desk),
                        || Ok(TARGET),
                        Some(observer.clone()),
                        BracketPlan {
                            target_pid: desk.pid(&TARGET),
                            units: 1,
                            maximum_interval_ms: 300,
                            maximum_seize_detection_latency_ms: 50,
                        },
                        hooks,
                        &|| false,
                        Work::Dispatch(&mut |_, _| {
                            assert_eq!(desk.screen.lock().unwrap().front, Some(TARGET));
                            units.set(units.get() + 1);
                            Err(super::super::pieces::failure(reason))
                        }),
                    )
                },
            )
            .unwrap();
            assert_eq!(units.get(), 1, "no further piece brings it forward");
            assert_eq!(report.posts_returned, 0, "{reason}");
            assert_eq!(report.restore, RestoreStatus::Restored, "{reason}");
            assert_eq!(desk.screen.lock().unwrap().front, Some(ORIGINAL));
            assert!(matches!(
                report.stop,
                Some(BracketStop::PostFailed(failure))
                    if matches!(&failure.refusal,
                        ProcessEventRefusal::WindowServerUnreadable { reason: stopped }
                            if stopped == reason)
            ));
        });
    }
}

/// What one piece costs while its app is in front, in milliseconds.
#[derive(Clone, Copy)]
struct Costs {
    focus: u64,
    read: u64,
    send: u64,
}

/// Send three pieces, each with the reads and checks of a real one, on a
/// machine with these `costs`. Returns the report, how many pieces went out and
/// how long the app was in front for each.
fn timed_pieces(costs: Costs, bound: u64) -> (BracketReport, usize, Vec<u64>) {
    crate::fronting_clock::FakeClock::frozen().run(|| {
        let desk = Arc::new(Desk {
            screen: Mutex::new(Screen::default()),
            start: crate::fronting_clock::now(),
        });
        let observer = Arc::new(Echo::default());
        let sent = std::cell::Cell::new(0);
        let mut stays = Vec::new();
        let report = run_pieces(
            || 3,
            &mut Hooks::default(),
            || None,
            |_, hooks| {
                let piece = run(
                    Arc::clone(&desk),
                    || Ok(TARGET),
                    Some(observer.clone()),
                    BracketPlan {
                        target_pid: desk.pid(&TARGET),
                        units: 1,
                        maximum_interval_ms: bound,
                        maximum_seize_detection_latency_ms: 50,
                    },
                    hooks,
                    &|| false,
                    Work::Dispatch(&mut |_, observed| {
                        let gate = observed.cutoff.expect("a front has a bound");
                        let read_and_check = |ms| {
                            desk.pause(ms);
                            !gate.closed()
                        };
                        // The focus, then the field, the same field, its caret.
                        desk.pause(costs.focus);
                        if ![costs.read; 3].into_iter().all(read_and_check) {
                            return Err(super::super::pieces::failure("focus_unreadable"));
                        }
                        assert!(gate.begin_post(true));
                        sent.set(sent.get() + 1);
                        desk.pause(costs.send);
                        if gate.closed() || !read_and_check(costs.read) {
                            return Err(SequencePostFailure {
                                posts_returned: 65,
                                ..super::super::pieces::failure("piece_uncertain")
                            });
                        }
                        Ok(UnitPosted {
                            posts_returned: 65,
                            generation_verifications: 65,
                        })
                    }),
                )?;
                stays.push(piece.longest_fronted_interval_ms);
                Ok(piece)
            },
        )
        .unwrap();
        assert_eq!(desk.screen.lock().unwrap().front, Some(ORIGINAL));
        (report, sent.get(), stays)
    })
}

#[test]
fn windows_piece_has_time_on_a_slow_machine_and_takes_none_on_a_fast_one() {
    let (slow, fast) = (
        Costs {
            focus: 100,
            read: 25,
            send: 30,
        },
        Costs {
            focus: 4,
            read: 12,
            send: 5,
        },
    );
    let (report, sent, stays) = timed_pieces(slow, 500);
    assert_eq!((report.stop, sent), (None, 3));
    assert_eq!(stays, [230; 3]);
    // The same piece doesn't fit into a bound of 200 ms.
    let (report, sent, _) = timed_pieces(slow, 200);
    assert!(report.stop.is_some());
    assert_eq!(sent, 0);
    // The app goes back as soon as its piece is done, whatever the bound.
    for bound in [200, 500] {
        let (report, sent, stays) = timed_pieces(fast, bound);
        assert_eq!((report.stop, sent), (None, 3));
        assert_eq!(stays, [57; 3], "bound {bound}");
    }
    // Past the bound nothing is sent and no further piece begins.
    let (report, sent, stays) = timed_pieces(Costs { read: 200, ..slow }, 500);
    assert!(report.stop.is_some());
    assert_eq!((sent, stays.len()), (0, 1));
    assert_eq!(report.posts_returned, 0);
    assert_eq!(report.restore, RestoreStatus::Restored);
}

#[test]
fn windows_failed_restore_names_the_pieces_sent_and_prevents_another_front() {
    let (report, writes) = scripted_pieces(true, false);
    assert_eq!(writes, [TARGET, ORIGINAL]);
    assert_eq!(report.units_posted, 1);
    assert_eq!(report.posts_returned, 2);
    assert_eq!(report.stop, Some(BracketStop::RestoreFailed));
}

#[test]
fn windows_cancel_between_pieces_sends_nothing_more() {
    let (report, writes) = scripted_pieces(false, true);
    assert_eq!(writes, [TARGET, ORIGINAL]);
    assert_eq!(report.units_posted, 1);
    assert_eq!(report.stop, Some(BracketStop::Cancelled));
}

fn picture(
    screen: Screen,
    observer: Option<Arc<dyn Observer>>,
    read: impl FnOnce(&Desk),
) -> (BracketReport, Arc<Desk>) {
    crate::fronting_clock::FakeClock::frozen().run(|| {
        let desk = Arc::new(Desk {
            screen: Mutex::new(screen),
            start: crate::fronting_clock::now(),
        });
        let mut hooks = Hooks::default();
        let mut read = Some(read);
        let report = run(
            Arc::clone(&desk),
            || Ok(TARGET),
            observer,
            BracketPlan {
                target_pid: desk.pid(&TARGET),
                units: 1,
                maximum_interval_ms: 300,
                maximum_seize_detection_latency_ms: 50,
            },
            &mut hooks,
            &|| false,
            Work::Read(&mut |window| {
                assert_eq!(*window, TARGET);
                (read.take().expect("only one picture"))(&desk);
            }),
        )
        .unwrap();
        assert_eq!(hooks.finished, Some(report.clone()));
        (report, desk)
    })
}

/// Read a window's picture with the production observer on a desk whose
/// last-input time our marker moves. `during` runs while the target is in front.
fn read_picture(
    last_input: &Arc<std::sync::atomic::AtomicU32>,
    idle: &UserIdleHistory,
    during: impl FnOnce(&NativeObserver),
) -> BracketReport {
    let observer = NativeObserver::on_desk_for_test(last_input, idle);
    read_picture_from(Screen::default(), &observer, during).0
}

/// [`read_picture`] from `screen` with `observer`, and the windows that were
/// asked to come to the front.
fn read_picture_from(
    screen: Screen,
    observer: &Arc<NativeObserver>,
    during: impl FnOnce(&NativeObserver),
) -> (BracketReport, Vec<u32>) {
    let desk = Arc::new(Desk {
        screen: Mutex::new(screen),
        // The production observer's clock, as on a real desk. Otherwise its
        // coverage would seem to begin after the sequence did.
        start: crate::fronting_clock::now() - Duration::from_millis(super::super::now_ms()),
    });
    let mut during = Some(during);
    let report = run(
        Arc::clone(&desk),
        || Ok(TARGET),
        Some(observer.clone()),
        BracketPlan {
            target_pid: desk.pid(&TARGET),
            units: 1,
            maximum_interval_ms: 300,
            maximum_seize_detection_latency_ms: 50,
        },
        &mut Hooks::default(),
        &|| false,
        Work::Read(&mut |_| {
            desk.pause(20);
            during.take().expect("only one picture")(observer);
        }),
    )
    .unwrap();
    let writes = desk.screen.lock().unwrap().writes.clone();
    (report, writes)
}

/// An observer on a desk that nobody has used for two seconds.
fn observer_on_idle_desk() -> Arc<NativeObserver> {
    let last_input = Arc::new(std::sync::atomic::AtomicU32::new(
        super::super::now_ms() as u32
    ));
    assert!(crate::fronting_clock::advance(Duration::from_secs(2)));
    NativeObserver::on_desk_for_test(&last_input, &Default::default())
}

#[test]
fn windows_own_marker_is_not_the_persons_input_for_the_next_action() {
    use crate::dispatch::idle_gate;
    use std::sync::atomic::AtomicU32;

    let pause = |ms| assert!(crate::fronting_clock::advance(Duration::from_millis(ms)));
    for touch_after_marker in [None, Some(60)] {
        crate::fronting_clock::FakeClock::frozen().run(|| {
            // Nobody has used this desk for two seconds.
            let last_input = Arc::new(AtomicU32::new(super::super::now_ms() as u32));
            let idle = UserIdleHistory::default();
            pause(2_000);
            let report = read_picture(&last_input, &idle, |_| {
                if let Some(after) = touch_after_marker {
                    // No hook sees it. The last-input time does.
                    pause(after);
                    last_input.store(super::super::now_ms() as u32, Ordering::Release);
                }
            });
            assert_eq!((report.units_posted, &report.stop), (1, &None));
            // The pointer action right after it asks a new observer.
            let next = NativeObserver::on_desk_for_test(&last_input, &idle);
            assert_eq!(
                idle_gate(next.idle()).is_ok(),
                touch_after_marker.is_none(),
                "touch {touch_after_marker:?}: {:?}",
                next.idle()
            );
            // It sends its own marker, and records nothing for it.
            next.probe();
            let after = NativeObserver::on_desk_for_test(&last_input, &idle);
            assert!(idle_gate(after.idle()).is_err(), "{:?}", after.idle());
        });
    }
}

#[test]
fn windows_person_who_types_after_the_restore_is_heard_and_not_held_up() {
    crate::fronting_clock::FakeClock::frozen().run(|| {
        let observer = NativeObserver::on_desk_for_test(&Arc::default(), &Default::default());
        assert!(
            observer.person_types_for_test(),
            "input is kept from the target while it is in front"
        );
        let observer = NativeObserver::on_desk_for_test(&Arc::default(), &Default::default());
        assert!(observer.marker_tail_evidence().is_some());
        assert!(!observer.person_types_for_test());
        assert!(observer.person());
        assert!(!observer.marker_tail_evidence().unwrap().observer_live);
    });
}

#[test]
fn windows_touch_right_before_the_front_keeps_the_target_back() {
    crate::fronting_clock::FakeClock::frozen().run(|| {
        let (report, writes) =
            read_picture_from(Screen::default(), &observer_on_idle_desk(), |_| {});
        assert_eq!(report.stop, None);
        assert_eq!(writes, [TARGET, ORIGINAL]);

        let mut observer = observer_on_idle_desk();
        NativeObserver::touch_for_test(&mut observer);
        let (report, writes) = read_picture_from(Screen::default(), &observer, |_| {
            panic!("the target came forward")
        });
        // Everything that the hooks and the marker can show was in order.
        assert!(!observer.person() && !observer.lost());
        assert_eq!(report.stop, Some(BracketStop::FrontFailed));
        assert!(writes.is_empty(), "{writes:?}");
    });
}

#[test]
fn windows_persons_keys_pass_after_a_stopped_picture_or_a_failed_return() {
    for (stopped, deny_restore) in [(false, true), (true, false), (true, true)] {
        crate::fronting_clock::FakeClock::frozen().run(|| {
            let observer = observer_on_idle_desk();
            let screen = Screen {
                deny_restore,
                ..Screen::default()
            };
            let (report, writes) = read_picture_from(screen, &observer, |observer| {
                if stopped {
                    assert!(
                        observer.person_types_for_test(),
                        "input is kept from the target while it is in front"
                    );
                }
            });
            assert_eq!(writes, [TARGET, ORIGINAL]);
            assert_eq!(report.stop.is_some(), stopped, "{report:?}");
            assert_eq!(
                matches!(report.restore, RestoreStatus::Failed { .. }),
                deny_restore,
                "{report:?}"
            );
            // The observer can live on while the return is cleaned up.
            assert!(
                !observer.person_types_for_test(),
                "the keyboard seems dead: {report:?}"
            );
            assert!(observer.person());
        });
    }
}

/// Send two pieces with the production observer, as a text to an app that is
/// behind. The person types nothing until all of it is over.
fn type_two_pieces(
    screen: Screen,
    observer: &Arc<NativeObserver>,
    piece: Result<(), &'static str>,
) -> BracketReport {
    let desk = Arc::new(Desk {
        screen: Mutex::new(screen),
        start: crate::fronting_clock::now() - Duration::from_millis(super::super::now_ms()),
    });
    run_watched_pieces(
        observer,
        || 2,
        &mut Hooks::default(),
        &|| false,
        |_, hooks| {
            run(
                Arc::clone(&desk),
                || Ok(TARGET),
                Some(observer.clone()),
                BracketPlan {
                    target_pid: desk.pid(&TARGET),
                    units: 1,
                    maximum_interval_ms: 300,
                    maximum_seize_detection_latency_ms: 50,
                },
                hooks,
                &|| false,
                Work::Dispatch(&mut |_, _| {
                    assert!(
                        !observer.only_watches_for_test(),
                        "a further piece still needs the person's keys kept back"
                    );
                    piece.map_err(super::super::pieces::failure)?;
                    Ok(UnitPosted {
                        posts_returned: 2,
                        generation_verifications: 2,
                    })
                }),
            )
        },
    )
    .unwrap()
}

#[test]
fn windows_persons_keys_pass_after_typing_that_ended_well_or_badly() {
    for (piece, deny_restore) in [
        (Ok(()), false),
        (Ok(()), true),
        (Err("piece_uncertain"), false),
        (Err("piece_uncertain"), true),
    ] {
        crate::fronting_clock::FakeClock::frozen().run(|| {
            let observer = observer_on_idle_desk();
            let screen = Screen {
                deny_restore,
                ..Screen::default()
            };
            let report = type_two_pieces(screen, &observer, piece);
            assert_eq!(
                report.stop.is_some(),
                piece.is_err() || deny_restore,
                "{report:?}"
            );
            // The observer lives on while the person's window is brought back.
            assert!(
                !observer.person_types_for_test(),
                "the keyboard seems dead: {report:?}"
            );
            assert!(observer.person(), "their key is still noticed");
        });
    }
}

#[test]
fn windows_piece_that_came_forward_too_late_gets_another_front() {
    let late = || BracketReport {
        chunks: 1,
        restore: RestoreStatus::Restored,
        ..refusal(BracketStop::BoundExceeded)
    };
    let refused_in_front = || BracketReport {
        stop: Some(BracketStop::PostFailed(super::super::pieces::failure(
            "front_time_over",
        ))),
        ..late()
    };
    let typed = || BracketReport {
        units_posted: 1,
        posts_returned: 2,
        stop: None,
        ..late()
    };
    // The outcome of each front, and which piece came forward each time.
    let run = |fronts: Vec<BracketReport>| {
        let mut fronts = fronts.into_iter();
        let mut order = Vec::new();
        let report = run_pieces(
            || 2,
            &mut Hooks::default(),
            || None,
            |index, hooks| {
                order.push(index);
                let report = fronts.next().expect("no further front");
                report_finished(hooks, &report, false);
                Ok(report)
            },
        )
        .unwrap();
        (report, order)
    };

    let (report, order) = run(vec![typed(), late(), refused_in_front(), typed()]);
    assert_eq!((report.stop, report.units_posted), (None, 2));
    assert_eq!(order, [0, 1, 1, 1]);

    let (report, order) = run(vec![
        typed(),
        late(),
        late(),
        refused_in_front(),
        refused_in_front(),
    ]);
    assert_eq!(report.stop, Some(BracketStop::BoundExceeded));
    assert_eq!((report.posts_returned, order), (2, vec![0, 1, 1, 1, 1]));

    // Something was sent, or the person's window isn't back: no second try.
    for ended in [
        BracketReport {
            posts_returned: 1,
            ..late()
        },
        BracketReport {
            restore: RestoreStatus::Failed {
                left_in_front: None,
            },
            ..late()
        },
    ] {
        let (report, order) = run(vec![ended]);
        assert_eq!(report.stop, Some(BracketStop::BoundExceeded));
        assert_eq!(order, [0]);
    }
}

#[test]
fn windows_persons_keys_pass_after_a_piece_that_could_not_be_run() {
    crate::fronting_clock::FakeClock::frozen().run(|| {
        let observer = observer_on_idle_desk();
        let ended = run_watched_pieces(
            &observer,
            || 1,
            &mut Hooks::default(),
            &|| false,
            |_, _| Err(DriverError::Unsupported("the window is gone")),
        );
        assert!(ended.is_err());
        assert!(!observer.person_types_for_test());
    });
}

#[test]
fn windows_shortcut_taken_right_before_the_front_is_not_sent() {
    for (front, taken) in [
        (ORIGINAL, true),
        (TARGET, true),
        (ORIGINAL, false),
        (TARGET, false),
    ] {
        crate::fronting_clock::FakeClock::frozen().run(|| {
            let observer = observer_on_idle_desk();
            let sent = std::cell::Cell::new(0);
            let desk = Arc::new(Desk {
                screen: Mutex::new(Screen {
                    front: Some(front),
                    shortcut_taken: taken,
                    ..Screen::default()
                }),
                start: crate::fronting_clock::now() - Duration::from_millis(super::super::now_ms()),
            });
            let report = run(
                Arc::clone(&desk),
                || Ok(TARGET),
                Some(observer.clone()),
                BracketPlan {
                    target_pid: desk.pid(&TARGET),
                    units: 1,
                    maximum_interval_ms: 300,
                    maximum_seize_detection_latency_ms: 50,
                },
                &mut Hooks::default(),
                &|| false,
                Work::Dispatch(&mut |_, _| {
                    sent.set(sent.get() + 1);
                    Ok(UnitPosted::default())
                }),
            )
            .unwrap();
            assert_eq!(sent.get(), usize::from(!taken));
            if taken {
                assert_eq!(
                    report.stop,
                    Some(BracketStop::PostFailed(super::super::pieces::failure(
                        "modifier_chord_needs_foreground"
                    )))
                );
                assert_eq!(report.chunks, 0);
                assert!(desk.screen.lock().unwrap().writes.is_empty());
            } else {
                assert_eq!(report.stop, None);
            }
        });
    }
}

#[test]
fn observer_absence_refuses_before_desktop_reads_or_writes() {
    let (report, desk) = picture(Screen::default(), None, |_| panic!("read without observer"));
    assert_eq!(report.stop, Some(BracketStop::ObserverUnavailable));
    let screen = desk.screen.lock().unwrap();
    assert_eq!(screen.foreground_reads, 0);
    assert!(screen.writes.is_empty());
}

#[test]
fn a_keyboard_probe_without_mouse_echo_refuses_before_front_or_payload() {
    crate::fronting_clock::FakeClock::frozen().run(|| {
        let desk = Arc::new(Desk {
            screen: Mutex::new(Screen::default()),
            start: crate::fronting_clock::now(),
        });
        let probes = Arc::new(AtomicUsize::new(0));
        let observer = NativeObserver::keyboard_only_probe_for_test(Arc::clone(&probes));
        let report = run(
            Arc::clone(&desk),
            || Ok(TARGET),
            Some(observer.clone()),
            BracketPlan {
                target_pid: desk.pid(&TARGET),
                units: 1,
                maximum_interval_ms: 300,
                maximum_seize_detection_latency_ms: 50,
            },
            &mut Hooks::default(),
            &|| false,
            Work::Dispatch(&mut |_, _| panic!("keyboard echo alone admitted payload")),
        )
        .unwrap();
        assert!(matches!(
            report.stop,
            Some(BracketStop::Aborted(abort))
                if abort.reason == crate::dispatch::AbortReason::ObserverUnavailable
        ));
        assert_eq!(
            probes.load(Ordering::Relaxed),
            2,
            "the original probe pair was posted once"
        );
        assert!(
            observer.lost(),
            "a keyboard echo alone cannot prove both hooks live"
        );
        assert_eq!(report.posts_returned, 0, "no payload was posted");
        assert_eq!(report.restore, RestoreStatus::NotNeeded);
        assert!(
            desk.screen.lock().unwrap().writes.is_empty(),
            "no front was requested"
        );
    });
}

#[test]
fn a_pointer_position_change_during_probe_refuses_before_front_or_payload() {
    crate::fronting_clock::FakeClock::frozen().run(|| {
        let desk = Arc::new(Desk {
            screen: Mutex::new(Screen::default()),
            start: crate::fronting_clock::now(),
        });
        let probes = Arc::new(AtomicUsize::new(0));
        let observer = NativeObserver::moved_pointer_probe_for_test(Arc::clone(&probes));
        let report = run(
            Arc::clone(&desk),
            || Ok(TARGET),
            Some(observer.clone()),
            BracketPlan {
                target_pid: desk.pid(&TARGET),
                units: 1,
                maximum_interval_ms: 300,
                maximum_seize_detection_latency_ms: 50,
            },
            &mut Hooks::default(),
            &|| false,
            Work::Dispatch(&mut |_, _| panic!("pointer movement admitted payload")),
        )
        .unwrap();
        assert!(matches!(
            report.stop,
            Some(BracketStop::Aborted(abort))
                if abort.reason == crate::dispatch::AbortReason::ObserverUnavailable
        ));
        assert_eq!(
            probes.load(Ordering::Relaxed),
            2,
            "only the probe pair was posted"
        );
        assert!(
            observer.person(),
            "unexpected movement is treated as person input"
        );
        assert!(
            observer.lost(),
            "matching echoes do not clear the position fault"
        );
        assert_eq!(report.posts_returned, 0, "no payload was posted");
        assert_eq!(report.restore, RestoreStatus::NotNeeded);
        assert!(
            desk.screen.lock().unwrap().writes.is_empty(),
            "no front was requested"
        );
    });
}

#[test]
fn previous_window_missing_or_a_same_pid_sibling_refuses_without_probes() {
    for front in [None, Some(SIBLING)] {
        let echo = Arc::new(Echo::default());
        let (report, desk) = picture(
            Screen {
                front,
                ..Screen::default()
            },
            Some(echo.clone()),
            |_| panic!("unbound previous"),
        );
        assert_eq!(report.stop, Some(BracketStop::PreviousUnknown));
        assert_eq!(report.restore, RestoreStatus::NotNeeded);
        assert_eq!(echo.0.load(Ordering::Relaxed), 0);
        assert!(desk.screen.lock().unwrap().writes.is_empty());
    }
}

#[test]
fn native_preflight_distinguishes_refusals_and_blocks_posting() {
    use std::cell::Cell;

    fn check<const CONFIRM_ELEVATION: bool>(
        desktop_safe: bool,
        bound: bool,
        token: Option<TokenFacts>,
        still_foreground: bool,
        expected: Result<(), PreflightRefusal>,
        checks: usize,
    ) {
        let stage = Cell::new(0);
        let visited = |next| {
            assert_eq!(stage.replace(next), next - 1);
        };
        let result = foreground_preflight::<CONFIRM_ELEVATION, _>(
            || {
                visited(1);
                desktop_safe
            },
            || {
                visited(2);
                bound.then_some(())
            },
            |()| {
                visited(3);
                token_integrity(token)
            },
            |()| {
                visited(4);
                still_foreground
            },
        );
        let mut posted = false;
        // A fake post records entry past the same Result gate as native dispatch.
        let dispatch = result.map(|()| posted = true);
        assert_eq!(dispatch, expected);
        assert_eq!(stage.get(), checks);
        assert_eq!(posted, expected.is_ok());
    }

    use PreflightRefusal::*;
    let medium = Some(TokenFacts {
        elevated: false,
        integrity_rid: 0x2000,
    });
    let elevated = Some(TokenFacts {
        elevated: true,
        integrity_rid: 0x2000,
    });
    let high = Some(TokenFacts {
        elevated: false,
        integrity_rid: 0x3000,
    });

    check::<true>(false, true, medium, true, Err(UnsafeDesktop), 1);
    check::<true>(true, false, medium, true, Err(UnboundForeground), 2);
    check::<true>(true, true, None, true, Err(UnreadableIntegrity), 3);
    check::<true>(true, true, elevated, true, Err(Elevated), 4);
    check::<true>(true, true, high, true, Err(Elevated), 4);
    check::<true>(true, true, elevated, false, Err(Changed), 4);
    check::<true>(true, true, medium, false, Err(Changed), 4);
    check::<true>(true, true, medium, true, Ok(()), 4);

    // Native dispatch still refuses at the token read, before rechecking the route.
    check::<false>(true, true, elevated, false, Err(Elevated), 3);
    check::<false>(true, true, None, false, Err(UnreadableIntegrity), 3);
}

#[test]
fn only_known_elevation_gets_the_administrator_window_stop() {
    for (token, stop) in [
        (
            Some(TokenFacts {
                elevated: false,
                integrity_rid: 0x3000,
            }),
            BracketStop::AdministratorWindow,
        ),
        (None, BracketStop::ObserverUnavailable),
    ] {
        let native = foreground_preflight::<false, _>(
            || true,
            || Some(()),
            |()| token_integrity(token),
            |()| true,
        );
        assert_eq!(native.unwrap_err().bracket_stop(), stop);

        let screen = Screen {
            original_elevated: token.is_some(),
            original_safe: false,
            ..Screen::default()
        };
        let echo = Arc::new(Echo::default());
        let (report, desk) = picture(screen, Some(echo.clone()), |_| panic!("unsafe foreground"));
        assert_eq!(report.stop, Some(stop));
        assert_eq!(report.posts_returned, 0);
        assert_eq!(echo.0.load(Ordering::Relaxed), 0);
        assert!(desk.screen.lock().unwrap().writes.is_empty());
    }
}

#[test]
fn non_default_desktop_or_unreadable_foreground_integrity_sends_no_probes() {
    for screen in [
        Screen {
            desktop_safe: false,
            ..Screen::default()
        },
        Screen {
            original_safe: false,
            ..Screen::default()
        },
    ] {
        let echo = Arc::new(Echo::default());
        let (report, desk) = picture(screen, Some(echo.clone()), |_| panic!("unsafe foreground"));
        assert_eq!(report.stop, Some(BracketStop::ObserverUnavailable));
        assert_eq!(echo.0.load(Ordering::Relaxed), 0);
        assert!(desk.screen.lock().unwrap().writes.is_empty());
    }
}

#[test]
fn bounded_picture_restores_the_exact_original_window_once() {
    let (report, desk) = picture(Screen::default(), Some(Arc::new(Echo::default())), |desk| {
        assert_eq!(desk.foreground(), Some(TARGET));
        desk.pause(10);
    });
    assert!(report.held(300), "{report:?}");
    assert_eq!(report.longest_fronted_interval_ms, 10);
    assert_eq!(report.restore, RestoreStatus::Restored);
    assert_eq!(desk.screen.lock().unwrap().writes, [TARGET, ORIGINAL]);
}

/// The proof that the target still runs the approved program comes before the
/// window that is brought to the front is even chosen.
#[test]
fn windows_unproven_program_never_comes_to_the_front_and_gets_no_input() {
    for proven in [true, false] {
        crate::fronting_clock::FakeClock::frozen().run(|| {
            let desk = Arc::new(Desk {
                screen: Mutex::default(),
                start: crate::fronting_clock::now(),
            });
            let prove = |window: &u32| {
                assert_eq!(*window, TARGET);
                proven.then_some(()).ok_or(PackageCheckError::Unreadable)
            };
            let sent = std::cell::Cell::new(0);
            let result = run(
                Arc::clone(&desk),
                || dispatch_process(Ok(TARGET), prove),
                Some(Arc::new(Echo::default())),
                BracketPlan {
                    target_pid: desk.pid(&TARGET),
                    units: 1,
                    maximum_interval_ms: 300,
                    maximum_seize_detection_latency_ms: 50,
                },
                &mut Hooks::default(),
                &|| false,
                Work::Dispatch(&mut |_, _| {
                    sent.set(sent.get() + 1);
                    Ok(UnitPosted {
                        posts_returned: 1,
                        generation_verifications: 1,
                    })
                }),
            );
            let writes = desk.screen.lock().unwrap().writes.clone();
            if proven {
                assert_eq!(result.unwrap().restore, RestoreStatus::Restored);
                assert_eq!((writes, sent.get()), (vec![TARGET, ORIGINAL], 1));
            } else {
                assert!(matches!(result, Err(DriverError::Unsupported(_))));
                assert_eq!((writes, sent.get()), (Vec::new(), 0));
            }
        });
    }
}

#[test]
fn activation_denial_never_runs_the_picture() {
    let (report, desk) = picture(
        Screen {
            deny_front: true,
            ..Screen::default()
        },
        Some(Arc::new(Echo::default())),
        |_| panic!("denied activation"),
    );
    assert_eq!(report.stop, Some(BracketStop::FrontFailed));
    assert_eq!(report.restore, RestoreStatus::NotNeeded);
    assert_eq!(desk.screen.lock().unwrap().writes, [TARGET]);
}

#[test]
fn accepted_but_unconfirmed_activation_is_not_the_definitive_denial() {
    let (report, desk) = picture(
        Screen {
            accept_without_move: true,
            ..Screen::default()
        },
        Some(Arc::new(Echo::default())),
        |_| panic!("unconfirmed activation"),
    );
    assert_eq!(report.stop, Some(BracketStop::FrontFailed));
    assert_eq!(
        report.restore,
        RestoreStatus::Failed {
            left_in_front: Some(10)
        }
    );
    assert_eq!(desk.screen.lock().unwrap().writes, [TARGET]);
}

#[test]
fn late_activation_or_stalled_picture_is_not_certified_and_restores_once() {
    for activate_after_ms in [0, 301] {
        let (report, desk) = picture(
            Screen {
                activate_after_ms,
                ..Screen::default()
            },
            Some(Arc::new(Echo::default())),
            |desk| {
                assert_eq!(
                    activate_after_ms, 0,
                    "late activation must not start the picture"
                );
                desk.pause(301);
            },
        );
        assert!(!report.held(300), "{report:?}");
        assert!(report.longest_fronted_interval_ms > 300, "{report:?}");
        assert_eq!(report.restore, RestoreStatus::Restored);
        assert_eq!(desk.screen.lock().unwrap().writes, [TARGET, ORIGINAL]);
    }
}

#[test]
fn a_third_window_is_not_restored_over_even_if_it_shares_the_targets_pid() {
    let (report, desk) = picture(Screen::default(), Some(Arc::new(Echo::default())), |desk| {
        desk.screen.lock().unwrap().front = Some(SIBLING);
    });
    assert_eq!(
        report.restore,
        RestoreStatus::SkippedPerson { now_front: None }
    );
    assert_eq!(desk.screen.lock().unwrap().writes, [TARGET]);
}

#[test]
fn a_vanished_original_or_denied_restore_fails_without_retry() {
    for deny_restore in [false, true] {
        let (report, desk) = picture(
            Screen {
                deny_restore,
                ..Screen::default()
            },
            Some(Arc::new(Echo::default())),
            |desk| {
                desk.screen.lock().unwrap().original_present = deny_restore;
            },
        );
        assert!(matches!(report.restore, RestoreStatus::Failed { .. }));
        let screen = desk.screen.lock().unwrap();
        assert_eq!(screen.front, Some(TARGET));
        assert_eq!(
            screen
                .writes
                .iter()
                .filter(|&&number| number == ORIGINAL)
                .count(),
            usize::from(deny_restore)
        );
    }
}

#[test]
fn native_read_and_dispatch_require_the_observer_and_consume_hooks_once() {
    let mut driver = WindowsPlatformDriver::default();
    let target = ProcessGrant {
        pid: 0,
        bundle_identity: "no desktop access".into(),
        process_generation_evidence: "unreadable".into(),
    };
    assert!(driver.accept_fronted_dispatch_hooks(Box::new(Hooks::default())));
    let report = driver
        .read_fronted(&target, 300, &|| false, &mut || {
            panic!("read without observer")
        })
        .unwrap();
    assert_eq!(report.stop, Some(BracketStop::ObserverUnavailable));
    let report = driver.read_fronted(&target, 300, &|| false, &mut || panic!("no hooks"));
    assert!(matches!(report, Err(DriverError::InvalidRequest(_))));
    assert!(driver.accept_fronted_dispatch_hooks(Box::new(Hooks::default())));
    let report = driver
        .dispatch_fronted(
            crate::dispatch::may_act(
                &crate::dispatch::OpenGate,
                || true,
                &cerebellum_core::dispatch_witness::DispatchWitness::armed(),
            )
            .unwrap(),
            FrontedDispatchRequest {
                synthetic: SyntheticDispatchRequest {
                    target,
                    action: SyntheticAction::TypeText {
                        text: "not posted".into(),
                    },
                },
                maximum_interval_ms: 200,
                maximum_seize_detection_latency_ms: 50,
            },
            &|| false,
        )
        .unwrap();
    assert_eq!(report.stop, Some(BracketStop::ObserverUnavailable));
    assert_eq!(report.posts_returned, 0);
}

#[test]
#[ignore = "attended: requires two owned signed fixture windows on the split-token Windows desktop and WGC"]
fn native_fronting_picture_interval_matches_win_event_clock() {
    use crate::app_state::image::WindowImageCapture;
    use crate::capture::AcquisitionFence;
    use cerebellum_windows::{
        current_process_token_elevation_type, ForegroundEvents, TokenElevationType,
    };

    const BOUND: u64 = 300;
    assert!(
        desktop_safe(),
        "requires medium integrity on the Default input desktop"
    );
    assert_eq!(
        current_process_token_elevation_type(),
        Some(TokenElevationType::Limited)
    );
    assert_eq!(cerebellum_windows::capture_support(), Some(true));
    cerebellum_windows::set_process_per_monitor_v2();
    assert!(cerebellum_windows::per_monitor_v2());
    let number = |name| {
        std::env::var(name)
            .unwrap_or_else(|_| panic!("missing fixture input {name}"))
            .parse::<u32>()
            .unwrap()
    };
    let pid = number("CK_WINDOWS_CAPTURE_FIXTURE_PID");
    let hwnd = number("CK_WINDOWS_CAPTURE_FIXTURE_HWND");
    let original = number("CK_WINDOWS_FRONTING_ORIGINAL_HWND");
    let original_pid = number("CK_WINDOWS_FRONTING_ORIGINAL_PID");
    assert_ne!(pid, original_pid);
    assert_eq!(foreground_window_number(), Some(original));
    let soon = || Instant::now() + Duration::from_secs(2);
    let original_proof =
        Binding::read(original, None, soon()).expect("retain the original fixture");
    assert_eq!(original_proof.pid(), original_pid);
    let signed = |fixture_pid| {
        let identity = super::super::super::identity::live_identity(
            fixture_pid,
            Instant::now() + Duration::from_secs(2),
        )
        .expect("verified signed fixture");
        assert!(identity.principal.to_string().starts_with("win-signed:"));
        identity.grant(fixture_pid)
    };
    let _original = signed(original_pid);
    let target = signed(pid);
    let retained = target_process(&target).expect("retained fixture process");
    let bound = Binding::read(hwnd, Some(retained), soon()).expect("the exact fixture HWND");
    let sampled =
        super::super::snapshot(&target).expect("foreground and target window observations");
    assert!(sampled
        .frontmost_application_identity
        .unwrap()
        .starts_with(&format!("{original}:{original_pid}:")));
    assert!(sampled
        .target_windows
        .iter()
        .any(|window| window.observation_window_id == hwnd.to_string()));
    let events = ForegroundEvents::start().expect("foreground event hook");
    let lane = take_foreground_lane().expect("no concurrent Windows fronting");
    let mut hooks = Hooks::default();
    let mut captured: Option<WindowImageCapture> = None;
    let report = run(
        Arc::new(NativeDesktop {
            _lane: Some(lane),
            picture: true,
            previous: Binding::read(original, None, soon()).expect("saved foreground binding"),
            check_limit: Duration::from_millis(BOUND),
            app_shortcut: None,
        }),
        || Ok(bound),
        Some(Arc::new(Echo::default())),
        BracketPlan {
            target_pid: pid,
            units: 1,
            maximum_interval_ms: BOUND,
            maximum_seize_detection_latency_ms: 50,
        },
        &mut hooks,
        &|| false,
        Work::Read(&mut |binding: &Binding| {
            let binding_for_fence = binding.clone();
            let fence: AcquisitionFence = Arc::new(move || {
                binding_for_fence.is_foreground(Instant::now() + Duration::from_millis(BOUND))
            });
            super::super::super::picture::with_fronted_window(binding, &mut || {
                captured = super::super::super::picture::capture(
                    &target,
                    Instant::now() + Duration::from_millis(150),
                    &fence,
                )
                .ok();
            });
        }),
    )
    .unwrap();
    assert_eq!(foreground_window_number(), Some(original), "{report:?}");
    assert!(
        report.held(BOUND),
        "the fixture must be able to take foreground without injected input: {report:?}"
    );
    assert_eq!(captured.unwrap().window_id, hwnd.to_string());
    let front = events
        .next(Duration::from_secs(1))
        .expect("target foreground event");
    let back = events
        .next(Duration::from_secs(1))
        .expect("original foreground event");
    assert_eq!((front.number, back.number), (hwnd, original));
    let native_interval = u64::from(back.event_tick.wrapping_sub(front.event_tick));
    assert!(
        native_interval <= BOUND,
        "WinEvent measured {native_interval} ms"
    );
    // WinEvent supplies millisecond ticks on a coarse Windows event clock.
    assert!(
        native_interval.abs_diff(report.longest_fronted_interval_ms) <= 32,
        "WinEvent measured {native_interval} ms; bracket: {report:?}"
    );
}
