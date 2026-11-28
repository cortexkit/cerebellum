use super::*;
use cerebellum_linux::x11::fixture::keyboard::{Desk, PeerWindow, ReleaseCatcher};

fn private_display() -> (String, String) {
    (
        std::env::var("CK_X11_POINTER_DISPLAY").unwrap(),
        std::env::var("XAUTHORITY").unwrap(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a private Xvfb display"]
async fn native_x11_takeover_wire_matrix() {
    let (display, authority) = private_display();
    let desk = Arc::new(Desk::open(&display));
    desk.expand_frame();
    desk.place_window(desk.third, 300, 10);
    desk.place_window(desk.previous, 300, 180);
    let x = x11::Connection::open(&display, Some(std::path::Path::new(&authority))).unwrap();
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

        // No coordinate image exists when the named wheel action is served.
        let scroll = wire_with_decision(
            &planes,
            "takeover_scroll",
            json!({"target":"Pointer Fixture", "axis":"vertical", "amount_lines":1}),
            "computer_30m",
            || {},
        )
        .await;
        assert_eq!(scroll["outcome"], "completed", "{scroll}");
        assert_eq!(
            desk.button_events(),
            [(desk.target, 5, true), (desk.target, 5, false)]
        );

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
                assert_eq!(reply["reason"], pointer::UNVERIFIABLE, "{reply}");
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
        let seat = epoch.x11.as_ref().unwrap().seat.as_ref().unwrap();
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
    let x = x11::Connection::open(&display, Some(std::path::Path::new(&authority))).unwrap();
    let master = x.begin_input_observation().unwrap().pointer_master;
    let (left, top) = x.translate(desk.target, x.root()).unwrap();
    let press = || {
        x.post_pointer_motion((left as i16 + 20, top as i16 + 20))
            .unwrap();
        x.post_pointer_button(1, true).unwrap();
        assert_eq!(desk.button_events(), [(desk.target, 1, true)]);
        assert!(x
            .pointer_buttons(master)
            .unwrap()
            .iter()
            .any(|&word| word != 0));
    };
    let release = |name| {
        x.post_pointer_button(1, false).unwrap();
        let buttons = x.pointer_buttons(master).unwrap();
        let owner_events = desk.button_events();
        println!("{name}: release post returned; XIQueryPointer buttons={buttons:?}; press-owner events={owner_events:?}");
        assert!(buttons.iter().all(|&word| word == 0));
        owner_events == [(desk.target, 1, false)]
    };

    press();
    desk.place_window(desk.target, 300, 10);
    assert!(release("moved"));
    desk.place_window(desk.target, 10, 10);

    press();
    desk.focus(Some(desk.previous));
    x.post_pointer_motion((500, 400)).unwrap();
    assert!(release("focus lost"));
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
    let x = x11::Connection::open(&display, Some(std::path::Path::new(&authority))).unwrap();
    let mut passes = true;
    for (code, wm, mid_drag) in codes.iter().copied().flat_map(|code| {
        [(true, false), (false, false), (true, true), (false, true)]
            .into_iter()
            .filter(move |&(_, mid_drag)| code == 1 || !mid_drag)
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
        let (left, top) = x.translate(target, x.root()).unwrap();
        x.post_pointer_motion((left as i16 + 20, top as i16 + 20))
            .unwrap();
        x.post_pointer_button(code, true).unwrap();
        assert_eq!(owner_events(), [(target, code, true)]);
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
        x.post_pointer_button(code, false).unwrap();
        let buttons = x.all_master_pointer_buttons().unwrap();
        let releases = catcher.releases();
        let owner = owner_events();
        println!("button={code}, wm={wm}, mid_drag={mid_drag}: target={target}, frame={frame:?}, root={}; release post returned, XIQueryPointer={buttons:?}, owner={owner:?}, catcher={releases:?}", x.root());
        passes &= buttons
            .iter()
            .all(|(_, mask)| mask.iter().all(|&word| word == 0))
            && owner.is_empty()
            && releases.is_empty();
    }
    passes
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
    let x = x11::Connection::open(&display, None).unwrap();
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
        "GTK reports the outer Openbox frame"
    );
    assert_ne!(
        reported,
        extents(window),
        "the client-only match must not work in this fixture"
    );
    assert_eq!(events(), "0 0\n");
    tokio::time::sleep(Duration::from_millis(1100)).await;

    let click = wire_with_decision(
        &planes,
        "takeover_click",
        json!({"image_id":image,"x":35,"y":35}),
        "computer_30m",
        || {},
    )
    .await;
    assert_eq!(click["outcome"], "completed", "{click}");
    let drag = wire(
        &planes,
        "takeover_drag",
        json!({"image_id":image,"from":{"x":35,"y":35},"to":{"x":65,"y":55}}),
    )
    .await;
    assert_eq!(drag["outcome"], "completed", "{drag}");
    tokio::time::timeout(Duration::from_secs(2), async {
        while events() != "2 2\n" {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "GTK delivered {:?}, expected two presses and releases",
            events()
        )
    });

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
