use super::*;
use cerebellum_core::consent::{OnceDispatchToken, TakeoverAction};
use std::sync::atomic::AtomicUsize;

const START: Pixel = (100, 200);
const END: Pixel = (105, 215);

fn point((x, y): Pixel) -> SyntheticPoint {
    SyntheticPoint {
        x: f64::from(x),
        y: f64::from(y),
    }
}

fn request(action: SyntheticAction, scope: TakeoverAction) -> GlobalDispatchRequest {
    GlobalDispatchRequest {
        synthetic: SyntheticDispatchRequest {
            action,
            target: ProcessGrant {
                pid: 42,
                bundle_identity: "fixture.exe".into(),
                process_generation_evidence: "1".into(),
            },
        },
        once_dispatch_token: OnceDispatchToken::admitted_by_takeover_grant(scope),
        maximum_seize_detection_latency_ms: 50,
        minimum_inter_post_interval_ms: 50,
    }
}

#[test]
fn wrong_action_token_stops_before_any_windows_placement_or_posts() {
    let mut driver = WindowsPlatformDriver::default();
    assert_eq!(
        driver.dispatch_global(
            crate::dispatch::may_act(
                &crate::dispatch::OpenGate,
                || true,
                &cerebellum_core::dispatch_witness::DispatchWitness::armed()
            )
            .unwrap(),
            request(
                SyntheticAction::move_pointer(point(START)),
                TakeoverAction::Scroll
            ),
            &|| panic!("a mismatched token must not reach the post path")
        ),
        Err(DriverError::InvalidRequest(
            "takeover token does not admit this action"
        ))
    );
}

#[test]
fn click_and_drag_are_withheld_before_desktop_or_observer_work() {
    for (action, scope) in [
        (
            SyntheticAction::ClickPointer {
                point: point(START),
            },
            TakeoverAction::Click,
        ),
        (
            SyntheticAction::drag_pointer(point(START), point(END)),
            TakeoverAction::Drag,
        ),
    ] {
        assert_eq!(
            WindowsPlatformDriver::default().dispatch_global(
                crate::dispatch::may_act(
                    &crate::dispatch::OpenGate,
                    || true,
                    &cerebellum_core::dispatch_witness::DispatchWitness::armed()
                )
                .unwrap(),
                request(action, scope),
                &|| panic!("a withheld gesture must not reach the post path")
            ),
            Err(DriverError::StartupRefused(
                "Windows button recovery measurement is not recorded"
            ))
        );
    }
}

#[test]
fn absolute_coordinates_round_trip_on_a_negative_origin_virtual_desktop() {
    let screen = [-1920, -300, 4480, 1740];
    for point in [(-1920, -300), (-1, -1), (0, 0), (2559, 1439)] {
        let (x, y) = normalize(point, screen).unwrap();
        assert_eq!(
            (
                i32::from(x) * screen[2] / 65_536 + screen[0],
                i32::from(y) * screen[3] / 65_536 + screen[1]
            ),
            point
        );
    }
    assert_eq!(normalize((2560, -300), screen), None);
    assert_eq!(physical_pointer_pixel((-0.1, f64::NAN)), None);
    assert_eq!(physical_pointer_pixel((-0.1, 5.9)), Some((-1, 5)));
}

const WHEEL: Step = Step::Wheel {
    delta: 120,
    horizontal: false,
};
/// A frame whose content comes from a second process, as for packaged apps.
const ADDRESSED: Addressed = Addressed {
    window: 5,
    processes: [42, 43],
};

fn wheel(window: u32, root: u32, pid: u32) -> Option<WheelRecipient> {
    Some(WheelRecipient {
        window,
        root: Some(root),
        pid,
    })
}

#[test]
fn capture_and_wheel_routes_name_the_exact_hwnd_not_just_the_root() {
    let mut route = Route {
        root: 5,
        capture: None,
        wheel: wheel(5, 5, 42),
    };
    assert_eq!(route.recipient(WHEEL, false), Some(5));
    route.wheel = wheel(6, 5, 42);
    assert_eq!(route.recipient(WHEEL, false), Some(6));
    route.capture = Some(6);
    assert_eq!(route.recipient(Step::Move(START), false), None);
    assert_eq!(route.recipient(Step::Move(START), true), Some(6));
    assert_eq!(route.recipient(Step::Up, true), Some(6));
    assert_eq!(route.recipient(Step::Down(START), false), None);
}

#[test]
fn a_wheel_turn_reaches_a_control_of_the_addressed_window_and_no_other() {
    // `root` is the window under the pointer. The recipient is that window's
    // control, or with the focus setting the control that has the focus.
    let accepted = |root, wheel, capture| {
        Route {
            root,
            capture,
            wheel,
        }
        .accepted(WHEEL, false, ADDRESSED)
    };
    assert_eq!(accepted(5, wheel(5, 5, 42), None), Ok(5));
    assert_eq!(accepted(5, wheel(6, 5, 42), None), Ok(6), "a child control");
    assert_eq!(accepted(5, wheel(6, 5, 43), None), Ok(6), "hosted content");
    assert_eq!(
        accepted(7, wheel(8, 7, 42), None),
        Err(Stop::Route),
        "a control of the app's second window"
    );
    assert_eq!(
        accepted(5, wheel(6, 5, 99), None),
        Err(Stop::ForeignRecipient),
        "another program's control inside the window"
    );
    assert_eq!(
        accepted(5, wheel(8, 7, 99), None),
        Err(Stop::Route),
        "the focus is in another app"
    );
    assert_eq!(accepted(5, None, None), Err(Stop::Route));
    assert_eq!(accepted(5, wheel(6, 5, 42), Some(6)), Ok(6));
    assert_eq!(
        accepted(5, wheel(6, 5, 42), Some(5)),
        Err(Stop::Route),
        "a capture elsewhere, even in the same window"
    );
}

#[test]
fn mouse_events_still_need_the_addressed_window_itself() {
    let route = |capture| Route {
        root: 5,
        capture,
        wheel: None,
    };
    for (step, held) in [
        (Step::Move(START), false),
        (Step::Down(START), false),
        (Step::Move(END), true),
        (Step::Up, true),
    ] {
        assert_eq!(route(None).accepted(step, held, ADDRESSED), Ok(5));
        assert_eq!(
            route(Some(6)).accepted(step, held, ADDRESSED),
            Err(Stop::Route)
        );
    }
}

#[test]
fn a_recipient_that_changes_during_the_checks_is_refused() {
    let read = |answers: Vec<Result<u32, Stop>>| {
        let mut answers = answers.into_iter();
        same_recipient_around(move || answers.next().unwrap(), || Ok(()))
    };
    assert_eq!(read(vec![Ok(6), Ok(6)]), Ok(()));
    assert_eq!(read(vec![Ok(6), Ok(7)]), Err(Stop::Route));
    assert_eq!(
        read(vec![Ok(6), Err(Stop::ForeignRecipient)]),
        Err(Stop::ForeignRecipient)
    );
    assert_eq!(
        same_recipient_around(|| Ok(6), || Err(Stop::Route)),
        Err(Stop::Route)
    );
}

struct Covered {
    posted: Vec<Step>,
    checks: Vec<Step>,
    allow_release: bool,
}

impl Transport for Covered {
    fn pause(&self, _: Duration, _: bool) {}
    fn stopped(&self) -> Result<(), Stop> {
        Ok(())
    }
    fn post(&mut self, step: Step, held: bool, release: bool) -> Post {
        self.checks.push(step);
        if (step == Step::Move(END) && held) || (release && !self.allow_release) {
            return Post {
                submitted: false,
                passed_hook: false,
                result: Err(Stop::Route),
            };
        }
        self.posted.push(step);
        Post {
            submitted: true,
            passed_hook: true,
            result: Ok(()),
        }
    }
}

#[test]
fn a_cover_stops_the_drag_and_only_the_paired_release_is_considered() {
    let steps = plan(
        &SyntheticAction::drag_pointer(point(START), point(END)),
        true,
    )
    .unwrap();
    for allow_release in [true, false] {
        let mut transport = Covered {
            posted: Vec::new(),
            checks: Vec::new(),
            allow_release,
        };
        let refusal = run_steps(&mut transport, &steps, Duration::ZERO).unwrap_err();
        assert_eq!(transport.checks, steps);
        assert_eq!(refusal.posts_returned, 2);
        let mut expected = steps[..2].to_vec();
        if allow_release {
            expected.push(Step::Up);
        }
        assert_eq!(transport.posted, expected);
        assert_eq!(
            refusal.held_state,
            if allow_release {
                HeldStateDisposition::Released { posts_returned: 1 }
            } else {
                HeldStateDisposition::Unknown
            }
        );
    }
}

/// A drag during which someone touches the screen after `before_touch` posts.
struct Touched {
    before_touch: usize,
    posted: Vec<Step>,
    alone: Arc<NativeObserver>,
    touched: Arc<NativeObserver>,
}

impl Transport for Touched {
    fn pause(&self, _: Duration, _: bool) {}
    fn stopped(&self) -> Result<(), Stop> {
        left_alone(if self.posted.len() < self.before_touch {
            &self.alone
        } else {
            &self.touched
        })
    }
    fn post(&mut self, step: Step, _: bool, _: bool) -> Post {
        self.posted.push(step);
        Post {
            submitted: true,
            passed_hook: true,
            result: Ok(()),
        }
    }
}

#[test]
fn windows_touch_stops_a_drag_at_its_next_step_and_lets_the_button_go() {
    let steps = plan(
        &SyntheticAction::drag_pointer(point(START), point(END)),
        true,
    )
    .unwrap();
    for (before_touch, posted, held) in [
        (0, vec![], HeldStateDisposition::NoneHeld),
        (1, steps[..1].to_vec(), HeldStateDisposition::NoneHeld),
        (
            2,
            vec![steps[0], steps[1], Step::Up],
            HeldStateDisposition::Released { posts_returned: 1 },
        ),
    ] {
        let mut drag = Touched {
            before_touch,
            posted: Vec::new(),
            alone: NativeObserver::keyboard_only_probe_for_test(Arc::default()),
            touched: NativeObserver::touched_for_test(),
        };
        let stopped = run_steps(&mut drag, &steps, Duration::ZERO).unwrap_err();
        assert_eq!(drag.posted, posted);
        assert_eq!(stopped.posts_returned, before_touch as u64);
        assert_eq!(stopped.refusal, Stop::Person.refusal());
        assert_eq!(stopped.held_state, held);
    }
}

#[test]
fn windows_takeover_names_the_person_before_a_missed_echo() {
    crate::fronting_clock::FakeClock::frozen().run(|| {
        let observer = NativeObserver::keyboard_only_probe_for_test(Arc::default());
        observer.probe();
        assert_eq!(left_alone(&observer), Err(Stop::Observer));
        observer.person_types_for_test();
        assert_eq!(left_alone(&observer), Err(Stop::Person));
    });
}

#[test]
fn takeover_refuses_the_keyboard_only_probe_before_any_payload() {
    let posted = Arc::new(AtomicUsize::new(0));
    let observer = NativeObserver::keyboard_only_probe_for_test(Arc::clone(&posted));
    let mut watcher = SeizeWatcher::new(50);
    let mut transport = Covered {
        posted: Vec::new(),
        checks: Vec::new(),
        allow_release: false,
    };
    let Err(DriverError::ObservedDispatchAborted(abort)) = run_observed(
        &observer,
        &mut watcher,
        &mut transport,
        &[Step::Move(START)],
        Duration::from_millis(50),
    ) else {
        panic!("takeover must fail closed when the probe has no mouse echo");
    };
    assert_eq!(abort.reason, AbortReason::ObserverUnavailable);
    assert_eq!(abort.queued_posts_cancelled, 1);
    assert!(transport.checks.is_empty());
    assert!(transport.posted.is_empty());
    assert_eq!(
        posted.load(Ordering::Relaxed),
        2,
        "only the two harmless liveness probes were attempted"
    );
}

#[test]
fn takeover_refuses_a_held_button_as_soon_as_the_observer_runs() {
    let posted = Arc::new(AtomicUsize::new(0));
    let mut watcher = SeizeWatcher::new(50);
    let refused = start_observer(&mut watcher, || {
        Some(NativeObserver::held_button_for_test(Arc::clone(&posted)))
    });
    let Err(DriverError::ObservedDispatchAborted(abort)) = refused else {
        panic!("a button the person holds must stop the takeover before it reads the target");
    };
    assert_eq!(abort.reason, AbortReason::UserSeizedControl);
    assert_eq!(posted.load(Ordering::Relaxed), 0);

    let mut watcher = SeizeWatcher::new(50);
    let Err(DriverError::ObservedDispatchAborted(abort)) = start_observer(&mut watcher, || None)
    else {
        panic!("a takeover needs its observer");
    };
    assert_eq!(abort.reason, AbortReason::ObserverUnavailable);

    let mut watcher = SeizeWatcher::new(50);
    assert!(start_observer(&mut watcher, || {
        Some(NativeObserver::keyboard_only_probe_for_test(posted))
    })
    .is_ok());
}

#[test]
fn windows_a_check_that_ran_out_of_time_does_not_say_that_the_window_changed() {
    assert_eq!(Stop::Route.unless_late(false), Stop::Route);
    assert_eq!(Stop::Route.unless_late(true), Stop::Late);
    assert_eq!(Stop::Person.unless_late(true), Stop::Person);
    assert!(matches!(
        Stop::Late.refusal(),
        ProcessEventRefusal::PostCallFailed(ref failure)
            if format!("{failure:?}").contains("took too long")
    ));
}
