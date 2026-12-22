use super::*;
use cerebellum_computer::platform::linux::input::PointerPress;
use cerebellum_linux::x11::fixture::button::{self, Tooltip};
use cerebellum_linux::x11::fixture::keyboard::{Desk, PeerWindow, ReleaseCatcher};

fn private_display() -> (String, String) {
    (
        std::env::var("CK_X11_POINTER_DISPLAY").unwrap(),
        std::env::var("XAUTHORITY").unwrap(),
    )
}

fn measurement_seat(display: &str, authority: &str) -> Arc<Seat> {
    let server =
        x11::ProvenX11Server::for_fixture(display, Some(std::path::Path::new(authority))).unwrap();
    Arc::new(Seat::open_proven(&server).unwrap())
}

fn press_record(seat: &Arc<Seat>, target: u32, leaf: u32) -> PointerPress {
    let target_window = Arc::new(seat.record(target).unwrap());
    let leaf_window = if leaf == target {
        target_window.clone()
    } else {
        Arc::new(seat.record(leaf).unwrap())
    };
    PointerPress::new(target_window, leaf_window).unwrap()
}

fn post_down(x: &x11::Connection, button: u8) -> x11::PointerRelease<'_> {
    let mut debt = None;
    x.post_pointer_press(x.prepare_pointer_press(button), &mut debt)
        .unwrap();
    debt.unwrap()
}

fn all_up(masters: &[(u16, Vec<u32>)]) -> bool {
    !masters.is_empty()
        && masters
            .iter()
            .all(|(_, mask)| mask.iter().all(|&word| word == 0))
}

fn window_releases(trace: &[(&'static str, u32, u32)]) -> Vec<(&'static str, u32, u32)> {
    trace
        .iter()
        .copied()
        .filter(|(kind, ..)| matches!(*kind, "core" | "XI2"))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a private Xvfb display"]
async fn native_x11_takeover_wire_matrix() {
    // This matrix checks which window receives the button events. On hosted
    // runners, AT-SPI checks of the target and sensitive controls can take
    // more than 300 ms. The cutoff gate has separate tests for late posts.
    takeover_wire_matrix(true, None, Some(3_000)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg(debug_assertions)]
#[ignore = "requires private Xvfb with XTEST enabled"]
async fn native_x11_without_record_does_not_complete_a_release() {
    takeover_wire_matrix(false, None, None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a private Xvfb display"]
async fn native_x11_foreign_grab_does_not_complete_a_release() {
    takeover_wire_matrix(true, Some("foreign"), None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a private Xvfb display"]
async fn native_x11_catcher_failure_still_releases_button() {
    takeover_wire_matrix(true, Some("catcher_failure"), None).await;
}

fn assert_pointer_refusal(reply: &Value) {
    assert_eq!(reply["outcome"], "dispatch_failed", "{reply}");
    assert_eq!(reply["reason"], pointer::UNVERIFIABLE, "{reply}");
    assert!(
        reply["remedy"].as_str().unwrap().contains("read_state"),
        "{reply}"
    );
}

fn assert_unknown_release(reply: &Value, action: &str) {
    assert_eq!(reply["outcome"], "dispatch_outcome_unknown", "{reply}");
    assert_eq!(reply["effect_status"], "effect_indeterminate", "{reply}");
    assert_eq!(reply["detail"]["step"], "release", "{reply}");
    assert_eq!(reply["detail"]["reason"], pointer::UNVERIFIABLE, "{reply}");
    assert_eq!(reply["remedy"], "It isn't known whether the action ran. Don't repeat it yet. Call read_state to see the result first.", "{reply}");
    cerebellum_computer::platform::vocabulary::validate_capability_result(action, reply)
        .unwrap_or_else(|error| panic!("{reply}: {error:?}"));
}

async fn current_seat(planes: &crate::Planes) -> Arc<Seat> {
    let epoch = planes
        .computer
        .as_ref()
        .unwrap()
        .linux_session
        .as_ref()
        .unwrap()
        .refresh()
        .await
        .unwrap()
        .0;
    epoch.x11.as_ref().unwrap().seat.as_ref().unwrap().clone()
}

async fn takeover_wire_matrix(
    record_available: bool,
    only_release_case: Option<&str>,
    pointer_fronting_interval_ms: Option<u64>,
) {
    let (display, authority) = private_display();
    let desk = Arc::new(Desk::open(&display));
    desk.expand_frame();
    desk.place_window(desk.third, 300, 10);
    desk.place_window(desk.previous, 300, 180);
    let server =
        x11::ProvenX11Server::for_fixture(&display, Some(std::path::Path::new(&authority)))
            .unwrap();
    let x = x11::Connection::open_proven(&server).unwrap();
    let (left, top) = x.translate(desk.target, x.root()).unwrap();
    let rect = x.facts(desk.target).unwrap().rect;
    let point = |dx: i16, dy: i16| (left as i16 + dx, top as i16 + dy);
    x.post_pointer_motion(point(20, 20)).unwrap();
    let bus = TestAtspiBus::start().await;
    let app = bus.app("Pointer Fixture").await;
    *app.effects.pointer_window.lock().unwrap() =
        Some((left, top, rect.width.into(), rect.height.into()));

    for front in [false, true] {
        let (planes, _) = rig_with(
            SessionKind::X11,
            bus.selected.clone(),
            false,
            Environment::from([
                ("DISPLAY".into(), display.clone()),
                ("XAUTHORITY".into(), authority.clone()),
            ]),
            front,
            |session| {
                session.connect_x11 = true;
                session.capture_reviewed = true;
                session.fronting_reviewed = front;
                session.takeover_reviewed = true;
                session.pointer_fronting_interval_ms_for_test = pointer_fronting_interval_ms;
                let admitted = Arc::make_mut(&mut session.admitted);
                admitted.extend(
                    [
                        "computer.takeover_move",
                        "computer.takeover_drag",
                        "computer.takeover_scroll",
                    ]
                    .map(str::to_owned),
                );
                if front {
                    admitted.insert("computer.takeover_click".into());
                }
            },
        );
        desk.focus(Some(desk.target));
        let grant = wire_observing_consent(
            &planes,
            "read_state",
            json!({"target":"Pointer Fixture"}),
            || {},
        )
        .await;
        assert_eq!(grant["outcome"], "completed", "{grant}");
        tokio::time::sleep(Duration::from_millis(1100)).await;

        // Xvfb's -extension RECORD also turns off XTEST. Exercise the wire
        // fallback with just RECORD unavailable and actual XTEST delivery.
        #[cfg(debug_assertions)]
        if !record_available {
            let seat = current_seat(&planes).await;
            button::omit_record_extension(&seat.connection);
        }
        // No coordinate image exists when the named wheel action is served.
        let seat = current_seat(&planes).await;
        button::start_recording(&seat.connection);
        let scroll = wire_with_decision(
            &planes,
            "takeover_scroll",
            json!({"target":"Pointer Fixture", "axis":"vertical", "amount_lines":1}),
            "computer_30m",
            || {},
        )
        .await;
        let trace = button::finish_recording(&seat.connection);
        let approved_events = desk.button_events();
        let buttons_up = all_up(&x.all_master_pointer_buttons().unwrap());
        println!(
            "x11 wire scroll: record_available={record_available} front={front} outcome={} \
             routing: approved_events(window,button,down)={approved_events:?} catcher_releases={:?} \
             all_buttons_up={buttons_up} grab_hold={:?}",
            scroll["outcome"], trace.releases, trace.grabs,
        );
        assert_eq!(
            approved_events,
            [(desk.target, 5, true), (desk.target, 5, false)]
        );
        if !record_available {
            assert_unknown_release(&scroll, "computer.takeover_scroll");
            assert!(buttons_up);
            break;
        }
        assert_eq!(scroll["outcome"], "completed", "{scroll}");

        let read = wire(
            &planes,
            "read_state",
            json!({"target":"Pointer Fixture", "include_image":true}),
        )
        .await;
        let image = read["image"]["image_id"]
            .as_str()
            .unwrap_or_else(|| panic!("no window image: {read}"));
        let to = |dx, dy| json!({"image_id": image, "to":{"x":dx,"y":dy}});
        let drag_args = json!({"image_id":image,"from":{"x":20,"y":20},"to":{"x":60,"y":30}});
        let click = |dx| json!({"image_id":image, "x":dx,"y":20});

        let moved = wire(&planes, "takeover_move", to(30, 20)).await;
        assert_eq!(moved["outcome"], "completed", "{moved}");
        assert_eq!(x.pointer_position().unwrap(), point(30, 20));
        let drag = wire(&planes, "takeover_drag", drag_args.clone()).await;
        assert_eq!(drag["outcome"], "completed", "{drag}");
        assert_eq!(x.pointer_position().unwrap(), point(60, 30));
        assert_eq!(
            desk.button_events(),
            [(desk.target, 1, true), (desk.target, 1, false)]
        );

        desk.focus(Some(desk.previous));
        if front {
            let clicked = wire(&planes, "takeover_click", click(40)).await;
            assert_eq!(clicked["outcome"], "completed", "{clicked}");
            assert_eq!(
                desk.button_events(),
                [(desk.target, 1, true), (desk.target, 1, false)]
            );
            assert_eq!(desk.active(), Some(desk.previous));
            assert!(desk.requests().ends_with(&[desk.target, desk.previous]));
            for forbidden in [85, 100] {
                let reply = wire(&planes, "takeover_click", click(forbidden)).await;
                assert_pointer_refusal(&reply);
                assert_eq!(reply["posts_returned"], 0);
                assert!(desk.button_events().is_empty());
            }
        } else {
            desk.focus(None);
            let reply = wire(&planes, "takeover_move", to(40, 20)).await;
            assert_eq!(reply["reason"], pointer::NOT_FRONTMOST, "{reply}");
            assert_eq!(x.pointer_position().unwrap(), point(60, 30));
            let reply = wire(&planes, "takeover_click", click(40)).await;
            assert_eq!(reply["reason"], "route_not_reviewed", "{reply}");
        }
        desk.focus(Some(desk.target));
        let before = x.pointer_position().unwrap();
        desk.active_pointer_grab(true);
        let grabbed = wire(&planes, "takeover_move", to(35, 20)).await;
        desk.active_pointer_grab(false);
        assert_eq!(grabbed["reason"], pointer::UNVERIFIABLE, "{grabbed}");
        assert_eq!(x.pointer_position().unwrap(), before);

        app.effects
            .ambiguous_pointer_window
            .store(true, Ordering::SeqCst);
        let ambiguous = wire(&planes, "takeover_move", to(35, 20)).await;
        app.effects
            .ambiguous_pointer_window
            .store(false, Ordering::SeqCst);
        assert_eq!(ambiguous["reason"], pointer::UNVERIFIABLE, "{ambiguous}");
        assert_eq!(x.pointer_position().unwrap(), before);

        let (frame_x, frame_y) = x.translate(desk.frame, x.root()).unwrap();
        let frame = x.facts(desk.frame).unwrap().rect;
        *app.effects.pointer_window.lock().unwrap() =
            Some((frame_x, frame_y, frame.width.into(), frame.height.into()));
        let shared_frame = wire(&planes, "takeover_move", to(35, 20)).await;
        *app.effects.pointer_window.lock().unwrap() =
            Some((left, top, rect.width.into(), rect.height.into()));
        assert_eq!(
            shared_frame["reason"],
            pointer::UNVERIFIABLE,
            "{shared_frame}"
        );
        assert_eq!(shared_frame["posts_returned"], 0);
        assert_eq!(x.pointer_position().unwrap(), before);

        // The sibling covers the end, but belongs to the same process. PID
        // equality is not enough to post into a different client window.
        desk.cover_target(60, 10);
        let across = wire(&planes, "takeover_drag", drag_args).await;
        assert_eq!(across["reason"], pointer::UNVERIFIABLE, "{across}");
        assert_eq!(across["posts_returned"], 0);
        assert!(desk.button_events().is_empty());
        desk.place_window(desk.previous, 300, 180);

        let seat = current_seat(&planes).await;
        let change_focus = Arc::clone(&desk);
        cerebellum_linux::x11::fixture::keyboard::after_next_button_press(
            &seat.connection,
            move || {
                change_focus.focus(Some(change_focus.previous));
            },
        );
        desk.focus(Some(desk.target));
        let interrupted = wire(
            &planes,
            "takeover_drag",
            json!({"image_id":image,"from":{"x":20,"y":20},"to":{"x":60,"y":30}}),
        )
        .await;
        assert_eq!(
            interrupted["reason"],
            pointer::UNVERIFIABLE,
            "{interrupted}"
        );
        assert_eq!(
            interrupted["detail"]["held_state"], "released",
            "{interrupted}"
        );
        assert_eq!(
            desk.button_events(),
            [(desk.target, 1, true), (desk.target, 1, false)]
        );
        assert!(x
            .all_master_pointer_buttons()
            .unwrap()
            .iter()
            .all(|(_, mask)| mask.iter().all(|&word| word == 0)));
        if front {
            desk.focus(Some(desk.target));
            let foreign = Arc::new(Tooltip::open(&display, (450, 300)));
            foreign.queue_map();
            assert!(foreign.buttons().is_empty());
            for case in [
                "ordinary",
                "foreign",
                "catcher",
                "catcher_failure",
                "catcher_failure_foreign",
                "approved_ancestor",
                "ancestor",
            ] {
                if only_release_case.is_some_and(|selected| selected != case) {
                    continue;
                }
                button::start_recording(&seat.connection);
                let fallback_window = (case == "catcher_failure_foreign")
                    .then(|| Tooltip::open(&display, point(40, 20)));
                match case {
                    "foreign" | "catcher" | "catcher_failure_foreign" => {
                        let desk = desk.clone();
                        let foreign = (case == "foreign").then(|| foreign.clone());
                        cerebellum_linux::x11::fixture::keyboard::after_next_button_press(
                            &seat.connection,
                            move || {
                                desk.active_pointer_grab(false);
                                if let Some(foreign) = foreign {
                                    foreign.grab_pointer();
                                }
                            },
                        );
                        if let Some(window) = &fallback_window {
                            button::fail_next_catcher(&seat.connection);
                            window.map_during_next_release(&seat.connection);
                        }
                    }
                    "catcher_failure" => button::fail_next_catcher(&seat.connection),
                    "approved_ancestor" => desk.grab_ancestor_button(x.root(), true),
                    "ancestor" => foreign.grab_ancestor_button(x.root()),
                    _ => {}
                }
                let reply = wire(&planes, "takeover_click", click(40)).await;
                x.reopen_proven().unwrap().check().unwrap();
                let trace = button::finish_recording(&seat.connection);
                let buttons_up = all_up(&x.all_master_pointer_buttons().unwrap());
                let app = desk.button_events();
                let other = foreign.buttons();
                let fallback = fallback_window.as_ref().map(Tooltip::buttons);
                println!(
                    "x11 wire {case}: outcome={} held_state={} all_buttons_up={buttons_up} \
                     grab_hold={:?} routing: approved_events(window,button,down)={app:?} \
                     foreign_events={other:?} fallback_foreign_events={fallback:?} \
                     catcher_releases={:?}",
                    reply["outcome"], reply["detail"]["held_state"], trace.grabs, trace.releases,
                );
                assert_eq!(trace.grabs.len(), 1, "{case}: {reply}");
                assert!(
                    trace.grabs[0] < Duration::from_millis(5),
                    "{case}: release server grab took {:?}",
                    trace.grabs[0]
                );
                assert!(buttons_up, "{case}: {reply}");
                match case {
                    "ordinary" => {
                        assert_eq!(reply["outcome"], "completed", "{reply}");
                        assert_eq!(app, [(desk.target, 1, true), (desk.target, 1, false)]);
                    }
                    "foreign" => {
                        foreign.ungrab_pointer();
                        assert_eq!(app, [(desk.target, 1, true)]);
                        assert_eq!(other, [("core", foreign.window, 1)]);
                        assert_unknown_release(&reply, "computer.takeover_click");
                    }
                    "catcher" => {
                        assert_eq!(app, [(desk.target, 1, true)]);
                        assert!(matches!(trace.releases.as_slice(), [(_, _, 1)]));
                        assert_pointer_refusal(&reply);
                    }
                    "catcher_failure" => {
                        assert_eq!(app, [(desk.target, 1, true), (desk.target, 1, false)]);
                        assert!(trace.releases.is_empty());
                        assert_unknown_release(&reply, "computer.takeover_click");
                    }
                    "catcher_failure_foreign" => {
                        let window = fallback_window.unwrap();
                        assert_eq!(app, [(desk.target, 1, true)]);
                        assert_eq!(fallback.unwrap(), [("XI2", window.window, 1)]);
                        assert!(trace.releases.is_empty());
                        assert_unknown_release(&reply, "computer.takeover_click");
                    }
                    "approved_ancestor" => {
                        desk.grab_ancestor_button(x.root(), false);
                        assert_eq!(app, [(x.root(), 1, true), (x.root(), 1, false)]);
                        assert!(other.is_empty());
                        assert_eq!(reply["outcome"], "completed", "{reply}");
                    }
                    "ancestor" => {
                        assert!(app.is_empty());
                        assert_eq!(other, [("core press", x.root(), 1), ("core", x.root(), 1)]);
                        assert_unknown_release(&reply, "computer.takeover_click");
                    }
                    _ => unreachable!(),
                }
            }
        }
        x.post_pointer_motion(point(20, 20)).unwrap();
    }
    app.close().await;
}

#[test]
#[ignore = "requires a private Xvfb display; measures the Linux down-gesture release gate"]
fn native_x11_down_gesture_recovery_measurement() {
    let (display, authority) = private_display();
    let desk = Desk::open(&display);
    desk.expand_frame();
    let seat = measurement_seat(&display, &authority);
    let x = &seat.connection;
    let record = press_record(&seat, desk.target, desk.target);
    let (left, top) = x.translate(desk.target, x.root()).unwrap();
    let press = || {
        x.post_pointer_motion((left as i16 + 20, top as i16 + 20))
            .unwrap();
        let debt = post_down(x, 1);
        assert_eq!(desk.button_events(), [(desk.target, 1, true)]);
        assert!(!all_up(&x.all_master_pointer_buttons().unwrap()));
        debt
    };
    let release = |name, mut debt| {
        record.release(&mut debt).unwrap();
        let buttons = x.all_master_pointer_buttons().unwrap();
        let owner_events = desk.button_events();
        println!("{name}: release post returned; XIQueryPointer buttons={buttons:?}; press-owner events={owner_events:?}");
        assert!(all_up(&buttons));
        owner_events == [(desk.target, 1, false)]
    };

    let debt = press();
    desk.place_window(desk.target, 300, 10);
    assert!(release("moved", debt));
    desk.place_window(desk.target, 10, 10);

    let debt = press();
    desk.focus(Some(desk.previous));
    x.post_pointer_motion((500, 400)).unwrap();
    assert!(release("focus lost", debt));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a private two-screen Xvfb display"]
async fn native_x11_two_root_server_refuses_button_down() {
    let (display, authority) = private_display();
    let desk = Desk::open(&display);
    desk.expand_frame();
    let seat = measurement_seat(&display, &authority);
    let x = &seat.connection;
    assert_eq!(x.root_screen_count(), 2);
    let (left, top) = x.translate(desk.target, x.root()).unwrap();
    let rect = x.facts(desk.target).unwrap().rect;
    let point = (left as i16 + 20, top as i16 + 20);
    x.post_pointer_motion(point).unwrap();
    let bus = TestAtspiBus::start().await;
    let app = bus.app("Pointer Fixture").await;
    *app.effects.pointer_window.lock().unwrap() =
        Some((left, top, rect.width.into(), rect.height.into()));
    let (planes, _) = rig_with(
        SessionKind::X11,
        bus.selected.clone(),
        false,
        Environment::from([
            ("DISPLAY".into(), display),
            ("XAUTHORITY".into(), authority),
        ]),
        false,
        |session| {
            session.connect_x11 = true;
            session.takeover_reviewed = true;
            Arc::make_mut(&mut session.admitted).insert("computer.takeover_scroll".into());
        },
    );
    let grant = wire_observing_consent(
        &planes,
        "read_state",
        json!({"target":"Pointer Fixture"}),
        || {},
    )
    .await;
    assert_eq!(grant["outcome"], "completed", "{grant}");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let scroll = wire_with_decision(
        &planes,
        "takeover_scroll",
        json!({"target":"Pointer Fixture", "axis":"vertical", "amount_lines":1}),
        "computer_30m",
        || {},
    )
    .await;
    assert_eq!(scroll["reason"], pointer::UNVERIFIABLE, "{scroll}");
    assert_eq!(scroll["posts_returned"], 0, "{scroll}");
    assert!(desk.button_events().is_empty());
    assert!(all_up(&x.all_master_pointer_buttons().unwrap()));
    assert_eq!(x.pointer_position().unwrap(), point);
    app.close().await;
}

#[test]
#[ignore = "requires a private Xvfb display; measures closed-window release delivery"]
fn native_x11_closed_window_release_measurement() {
    assert!(
        measure_closed_window_releases(&[1]),
        "closed-window release reached a window or left a master button held; M must stay false"
    );
}

#[test]
#[ignore = "requires a private Xvfb display; measures wheel-button teardown separately from M"]
fn native_x11_closed_window_wheel_measurement() {
    assert!(
        measure_closed_window_releases(&[4, 5, 6, 7]),
        "wheel release reached a window or left a master button held after the press window closed"
    );
}

fn measure_closed_window_releases(codes: &[u8]) -> bool {
    let (display, authority) = private_display();
    let seat = measurement_seat(&display, &authority);
    let x = &seat.connection;
    let mut passes = true;
    for (code, wm, mid_drag) in codes.iter().copied().flat_map(|code| {
        [(true, false), (false, false), (true, true), (false, true)]
            .into_iter()
            .map(move |(wm, mid_drag)| (code, wm, mid_drag))
    }) {
        let desk = wm.then(|| Desk::open(&display));
        if let Some(desk) = &desk {
            desk.expand_frame();
            desk.place_window(desk.previous, 300, 10);
            desk.place_window(desk.third, 300, 180);
        }
        let owner = (!wm).then(|| PeerWindow::open(&display, Some(x.root())));
        let target = desk
            .as_ref()
            .map(|d| d.target)
            .unwrap_or_else(|| owner.as_ref().unwrap().window);
        let owner_events = || {
            desk.as_ref()
                .map(|d| d.button_events())
                .unwrap_or_else(|| owner.as_ref().unwrap().button_events())
        };
        let frame = desk.as_ref().map(|d| d.frame);
        let catcher = ReleaseCatcher::open(&display, frame);
        let press = press_record(&seat, target, target);
        let (left, top) = x.translate(target, x.root()).unwrap();
        x.post_pointer_motion((left as i16 + 20, top as i16 + 20))
            .unwrap();
        let mut debt = post_down(x, code);
        assert_eq!(owner_events(), [(target, code, true)]);
        assert!(!all_up(&x.all_master_pointer_buttons().unwrap()));
        if mid_drag {
            x.post_pointer_motion((left as i16 + 50, top as i16 + 40))
                .unwrap();
        }
        if let Some(desk) = &desk {
            desk.destroy_target();
        } else {
            owner.as_ref().unwrap().destroy();
        }
        assert_eq!(
            x.window_at(x.pointer_position().unwrap()).unwrap(),
            frame.unwrap_or(x.root())
        );
        button::start_recording(x);
        press.release(&mut debt).unwrap();
        let buttons = x.all_master_pointer_buttons().unwrap();
        let trace = catcher.trace();
        let releases = window_releases(&trace);
        let own = button::finish_recording(x);
        let owner = owner_events();
        println!("button={code}, wm={wm}, mid_drag={mid_drag}: target={target}, frame={frame:?}, root={}; XIQueryPointer={buttons:?}, owner={owner:?}, independent={trace:?}, ours={:?}", x.root(), own.releases);
        let caught =
            matches!(own.releases.as_slice(), [(_, _, detail)] if *detail == u32::from(code));
        passes &= all_up(&buttons) && owner.is_empty() && releases.is_empty() && caught;
    }
    passes
}

#[test]
#[ignore = "requires a private Xvfb display; measures the release after a press child is destroyed"]
fn native_x11_destroyed_press_child_release_measurement() {
    let (display, authority) = private_display();
    let seat = measurement_seat(&display, &authority);
    let x = &seat.connection;
    let catcher = ReleaseCatcher::open(&display, None);
    let owner = PeerWindow::open(&display, Some(x.root()));
    let foreign_point = (450, 300);
    let foreign = Tooltip::open(&display, foreign_point);
    foreign.queue_map();
    assert!(foreign.buttons().is_empty());
    let (left, top) = x.translate(owner.window, x.root()).unwrap();
    for over_foreign in [true, false] {
        let child = owner.child();
        let press = press_record(&seat, owner.window, child);
        x.post_pointer_motion((left as i16 + 40, top as i16 + 40))
            .unwrap();
        let mut debt = post_down(x, 1);
        assert_eq!(owner.button_events(), [(child, 1, true)]);
        let (end, recipient) = if over_foreign {
            (foreign_point, foreign.window)
        } else {
            ((left as i16 + 10, top as i16 + 10), owner.window)
        };
        x.post_pointer_motion(end).unwrap();
        owner.destroy_child(child);
        assert_eq!(x.window_at(end).unwrap(), recipient);
        assert!(x.window_attributes(owner.window).is_ok());
        let _ = catcher.trace();
        button::start_recording(x);
        press.release(&mut debt).unwrap();
        let buttons = x.all_master_pointer_buttons().unwrap();
        let ours = button::finish_recording(x).releases;
        let original = owner.button_events();
        let foreign_events = foreign.buttons();
        let trace = catcher.trace();
        println!("child={child}, target={}, under_pointer={recipient}, over_foreign={over_foreign}: XIQueryPointer={buttons:?}, owner={original:?}, foreign={foreign_events:?}, independent={trace:?}, ours={ours:?}", owner.window);
        assert!(all_up(&buttons));
        assert!(foreign_events.is_empty());
        assert!(window_releases(&trace).is_empty(), "{trace:?}");
        // Even over the original client's parent, physical motion can race
        // a pointer check. Once the implicit grab is gone, contain the up.
        assert!(original.is_empty());
        assert!(matches!(ours.as_slice(), [(_, _, 1)]));
    }
}

#[test]
#[ignore = "requires a private Xvfb display; measures release after unmap and withdrawal"]
fn native_x11_unmapped_press_release_containment() {
    let (display, authority) = private_display();
    let seat = measurement_seat(&display, &authority);
    let x = &seat.connection;
    let foreign_point = (450, 300);

    for (wm, withdraw, code) in [false, true].into_iter().flat_map(|wm| {
        [false, true].into_iter().flat_map(move |withdraw| {
            [1, 4, 5, 6, 7]
                .into_iter()
                .map(move |code| (wm, withdraw, code))
        })
    }) {
        let desk = wm.then(|| Desk::open(&display));
        let owner = (!wm).then(|| PeerWindow::open(&display, Some(x.root())));
        let target = desk
            .as_ref()
            .map(|d| d.target)
            .unwrap_or_else(|| owner.as_ref().unwrap().window);
        let catcher = ReleaseCatcher::open(&display, desk.as_ref().map(|d| d.frame));
        let foreign = Tooltip::open(&display, foreign_point);
        foreign.queue_map();
        assert!(foreign.buttons().is_empty());
        let owner_events = || {
            desk.as_ref()
                .map(|d| d.button_events())
                .unwrap_or_else(|| owner.as_ref().unwrap().button_events())
        };
        let leaf = desk
            .as_ref()
            .map(Desk::target_child)
            .unwrap_or_else(|| owner.as_ref().unwrap().child());
        let press = press_record(&seat, target, leaf);
        let (left, top) = x.translate(leaf, x.root()).unwrap();
        x.post_pointer_motion((left as i16 + 10, top as i16 + 10))
            .unwrap();
        let mut debt = post_down(x, code);
        let owner_press = owner_events();
        assert_eq!(owner_press, [(leaf, code, true)]);
        assert!(!all_up(&x.all_master_pointer_buttons().unwrap()));
        match (&desk, &owner, withdraw) {
            (Some(d), _, true) => d.withdraw_target(),
            (Some(d), _, false) => d.hide_target_child(leaf),
            (_, Some(o), true) => o.withdraw(x.root()),
            (_, Some(o), false) => o.hide(leaf),
            _ => unreachable!(),
        }
        assert_eq!(x.facts(target).unwrap().viewable, !withdraw);
        assert!(!x.facts(leaf).unwrap().viewable);
        x.post_pointer_motion(foreign_point).unwrap();
        assert_eq!(x.window_at(foreign_point).unwrap(), foreign.window);
        let _ = catcher.trace();
        button::start_recording(x);
        press.release(&mut debt).unwrap();
        let trace = button::finish_recording(x);
        let foreign_events = foreign.buttons();
        let owner_release = owner_events();
        let root_frame_releases = window_releases(&catcher.trace());
        let buttons_up = all_up(&x.all_master_pointer_buttons().unwrap());
        let row = format!("button={code}, wm={wm}, withdrawn={withdraw}");
        println!(
            "x11 containment {row}: all_buttons_up={buttons_up} grab_hold={:?} \
             routing: owner_press={owner_press:?} owner_release={owner_release:?} \
             foreign_events={foreign_events:?} root_frame_releases={root_frame_releases:?} \
             catcher_releases={:?}",
            trace.grabs, trace.releases,
        );
        assert_eq!(foreign_events, [], "{row}: foreign release");
        assert_eq!(owner_release, [], "{row}: owner release");
        assert!(root_frame_releases.is_empty(), "{row}: root/frame release");
        assert!(
            matches!(trace.releases.as_slice(), [(_, _, detail)] if *detail == u32::from(code)),
            "{row}: {:?}",
            trace.releases,
        );
        assert!(buttons_up, "{row}: button still held");
    }
}

#[test]
#[ignore = "requires a private Xvfb display; races a foreign override-redirect map with release"]
fn native_x11_release_tooltip_order() {
    let (display, authority) = private_display();
    let seat = measurement_seat(&display, &authority);
    let x = &seat.connection;
    let owner = PeerWindow::open(&display, Some(x.root()));
    let press = press_record(&seat, owner.window, owner.window);
    let point = (45, 45);
    let tooltip = Arc::new(Tooltip::open(&display, point));
    let catcher = ReleaseCatcher::open(&display, None);
    x.post_pointer_motion(point).unwrap();
    let mut debt = post_down(x, 1);
    assert_eq!(owner.button_events(), [(owner.window, 1, true)]);
    owner.destroy();
    let racing_client = tooltip.clone();
    button::after_next_server_grab(x, move || racing_client.queue_map());
    button::start_recording(x);
    press.release(&mut debt).unwrap();
    let tooltip_events = tooltip.buttons();
    let trace = catcher.trace();
    let ours = button::finish_recording(x).releases;
    let buttons = x.all_master_pointer_buttons().unwrap();
    println!("tooltip={}: XIQueryPointer={buttons:?}, tooltip_buttons={tooltip_events:?}, independent={trace:?}, ours={ours:?}", tooltip.window);
    let [(_, release_window, 1)] = ours.as_slice() else {
        panic!("no release into our catcher: {ours:?}");
    };
    assert_eq!(
        trace,
        [
            ("map", *release_window, 0),
            ("raw", 0, 1),
            ("map", tooltip.window, 0)
        ]
    );
    assert!(tooltip_events.is_empty());
    assert!(owner.button_events().is_empty());
    assert_eq!(x.root_pointer().unwrap().1, tooltip.window);
    assert!(all_up(&buttons));
}

#[test]
#[ignore = "requires a private Xvfb display; measures live and orphaned server-grab durations"]
fn native_x11_release_grab_timings() {
    let (display, authority) = private_display();
    let seat = measurement_seat(&display, &authority);
    let x = &seat.connection;
    let catcher = ReleaseCatcher::open(&display, None);
    for orphaned in [false, true] {
        let runs = 128;
        button::start_recording(x);
        for i in 0..runs {
            let code = [1, 2, 3, 4, 5, 6, 7][i % 7];
            let owner = PeerWindow::open(&display, Some(x.root()));
            let press = press_record(&seat, owner.window, owner.window);
            x.post_pointer_motion((45, 45)).unwrap();
            let mut debt = post_down(x, code);
            assert_eq!(owner.button_events(), [(owner.window, code, true)]);
            if orphaned {
                owner.destroy();
            }
            press.release(&mut debt).unwrap();
            if orphaned {
                assert!(owner.button_events().is_empty());
            } else {
                assert_eq!(owner.button_events(), [(owner.window, code, false)]);
            }
            assert!(all_up(&x.all_master_pointer_buttons().unwrap()));
            let trace = catcher.trace();
            assert!(window_releases(&trace).is_empty(), "{trace:?}");
        }
        let button::Sample {
            mut grabs,
            releases,
            ..
        } = button::finish_recording(x);
        assert_eq!(grabs.len(), runs);
        assert_eq!(releases.len(), if orphaned { runs } else { 0 });
        grabs.sort_unstable();
        let us = |d: Duration| d.as_secs_f64() * 1_000_000.0;
        println!("orphaned={orphaned}, n={runs}: min={:.1} us, median={:.1} us, p95={:.1} us, max={:.1} us", us(grabs[0]), us((grabs[runs / 2 - 1] + grabs[runs / 2]) / 2), us(grabs[(runs * 95).div_ceil(100) - 1]), us(grabs[runs - 1]));
    }
}

#[test]
#[ignore = "requires a private Xvfb display; races pointer motion and tests grab unwinding"]
fn native_x11_release_contains_pointer_motion_and_unwinds() {
    let (display, authority) = private_display();
    let seat = measurement_seat(&display, &authority);
    let x = &seat.connection;
    let owner = PeerWindow::open(&display, Some(x.root()));
    let press = press_record(&seat, owner.window, owner.window);
    let catcher = ReleaseCatcher::open(&display, None);
    let end = (450, 300);
    let foreign = Tooltip::open(&display, end);
    foreign.queue_map();
    assert!(foreign.buttons().is_empty());
    x.post_pointer_motion((45, 45)).unwrap();
    let mut debt = post_down(x, 1);
    assert_eq!(owner.button_events(), [(owner.window, 1, true)]);
    owner.destroy();

    let _ = catcher.trace();
    // Move after the catcher was checked but before FakeInput sends the up.
    button::move_during_next_release(x, end);
    button::start_recording(x);
    press.release(&mut debt).unwrap();
    let trace = catcher.trace();
    let ours = button::finish_recording(x).releases;
    assert!(matches!(ours.as_slice(), [(_, _, 1)]));
    assert!(window_releases(&trace).is_empty(), "{trace:?}");
    assert!(foreign.buttons().is_empty());
    assert!(all_up(&x.all_master_pointer_buttons().unwrap()));
    assert_eq!(x.root_pointer().unwrap(), (end, foreign.window));

    button::after_next_release_window_map(x, |_| panic!("fixture unwinds inside the grab"));
    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let grab = x.grab_server().unwrap();
        let _ = grab.release_window();
    }));
    assert!(unwind.is_err());
    assert!(matches!(catcher.trace().as_slice(), [("map", _, 0)]));
    assert_eq!(x.root_pointer().unwrap(), (end, foreign.window));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the hosted GTK 3 fixture, private AT-SPI bus and Xvfb/Openbox"]
async fn native_x11_openbox_gtk_takeover() {
    let required = |key| std::env::var(key).unwrap_or_else(|_| panic!("fixture requires {key}"));
    let display = required("DISPLAY");
    let selected = atspi::Bus::identify(&required("AT_SPI_BUS_ADDRESS"))
        .await
        .unwrap();
    let bus = atspi::Bus::connect(&selected).await.unwrap();
    let app = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            for root in bus.applications().await.unwrap() {
                if bus.name(&root).await.as_deref() == Ok("Native Pointer Fixture") {
                    return root;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("GTK pointer application did not register with AT-SPI");
    let (planes, _) = rig_with(
        SessionKind::X11,
        selected,
        true,
        Environment::from([("DISPLAY".into(), display.clone())]),
        true,
        |session| {
            session.connect_x11 = true;
            session.capture_reviewed = true;
            session.fronting_reviewed = true;
            session.takeover_reviewed = true;
            Arc::make_mut(&mut session.admitted)
                .extend(["computer.takeover_click", "computer.takeover_drag"].map(str::to_owned));
        },
    );
    let state = required("CK_GTK_POINTER_STATE");
    let events = || std::fs::read_to_string(&state).unwrap();
    let reply = wire_observing_consent(
        &planes,
        "read_state",
        json!({"target":"Native Pointer Fixture", "include_image":true}),
        || {},
    )
    .await;
    let image = reply["image"]["image_id"]
        .as_str()
        .unwrap_or_else(|| panic!("no GTK client image: {reply}"));
    let server = x11::ProvenX11Server::for_fixture(&display, None).unwrap();
    let x = x11::Connection::open_proven(&server).unwrap();
    let window = x.active_window().unwrap().unwrap();
    assert_eq!(
        x.owner_pid(window).unwrap(),
        Some(bus.pid(&app).await.unwrap())
    );
    let frame = x.tree(window).unwrap().parent;
    assert_ne!(frame, x.root(), "fixture requires a reparenting WM");
    let extents = |id| {
        let (left, top) = x.translate(id, x.root()).unwrap();
        let rect = x.facts(id).unwrap().rect;
        (left, top, i32::from(rect.width), i32::from(rect.height))
    };
    let [top]: [Option<atspi::Object>; 1] = bus
        .children(&app)
        .await
        .unwrap()
        .try_into()
        .expect("one GTK window");
    let reported = bus.screen_extents(&top.unwrap()).await.unwrap();
    assert_eq!(
        reported,
        extents(frame),
        "GTK 3 reports the outer Openbox frame"
    );
    assert_ne!(
        reported,
        extents(window),
        "the client-only match must not work in this fixture"
    );
    assert_eq!(events(), "0 0\n");
    tokio::time::sleep(Duration::from_millis(1100)).await;

    let seat = current_seat(&planes).await;
    for (gesture, expected_events) in [("click", "1 1\n"), ("drag", "2 2\n")] {
        let before = events();
        button::start_recording(&seat.connection);
        let reply = if gesture == "click" {
            wire_with_decision(
                &planes,
                "takeover_click",
                json!({"image_id":image,"x":35,"y":35}),
                "computer_30m",
                || {},
            )
            .await
        } else {
            wire(
                &planes,
                "takeover_drag",
                json!({"image_id":image,"from":{"x":35,"y":35},"to":{"x":65,"y":55}}),
            )
            .await
        };
        let trace = button::finish_recording(&seat.connection);
        let buttons_up = all_up(&x.all_master_pointer_buttons().unwrap());
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while events() != expected_events {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        let received = events();
        let detail = &reply["detail"];
        println!(
            "gtk3 {gesture}: wire outcome={} step={} reason={} held_state={} \
             all_buttons_up={buttons_up} grab_hold={:?} routing: gtk3_window={window:#x} \
             gtk3_press_release_totals={:?}->{:?} catcher_releases={:?}",
            reply["outcome"],
            detail["step"],
            detail["reason"],
            detail["held_state"],
            trace.grabs,
            before.trim(),
            received.trim(),
            trace.releases,
        );
        if reply["outcome"] != "completed" {
            assert_unknown_release(&reply, &format!("computer.takeover_{gesture}"));
            assert!(reply["posts_returned"].as_u64().unwrap() >= 2, "{reply}");
        }
        assert_eq!(received, expected_events, "GTK 3 {gesture} deliveries");
    }

    let password = wire(
        &planes,
        "takeover_click",
        json!({"image_id":image,"x":170,"y":35}),
    )
    .await;
    assert_eq!(password["reason"], pointer::UNVERIFIABLE, "{password}");
    assert_eq!(password["posts_returned"], 0);
    assert_eq!(events(), "2 2\n");
}
