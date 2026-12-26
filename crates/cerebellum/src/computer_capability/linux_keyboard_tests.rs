use std::sync::atomic::AtomicBool;
use std::time::Instant;

use super::*;
use cerebellum_computer::platform::linux::input::restore_fixture::{self, Checkpoint};
use cerebellum_computer::platform::process_event::ProcessEventRefusal;
use cerebellum_linux::atspi::fixture::{
    EditorContainer, KeyboardEditorView, KeyboardEvent, KeyboardFocus, KeyboardWalkChange,
};
use cerebellum_linux::x11::fixture::keyboard::{Desk, PeerWindow};

fn client_extents(x: &x11::Connection, xid: u32) -> (i32, i32, i32, i32) {
    let (left, top) = x.translate(xid, x.root()).unwrap();
    let rect = x.facts(xid).unwrap().rect;
    (left, top, rect.width.into(), rect.height.into())
}

/// The late-restore remedy, written out here so a change to the product
/// wording fails these tests.
const HANDED_OFF: &str = "The previous app wasn't confirmed back in front during the action. Browser and Computer Use may keep trying to bring it back for a few seconds while the person isn't using the computer, and may already have done so. Check which app is in front before sending more input.";
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_keyboard_matrix() {
    let display = std::env::var("CK_X11_KEYBOARD_DISPLAY").unwrap();
    let authority = std::env::var("XAUTHORITY").unwrap();
    let desk = Desk::open(&display);
    let bus = TestAtspiBus::start().await;
    bus.enable_keyboard_focus_events();
    let app = bus.app("Keyboard Fixture").await;
    let environment = Environment::from([
        ("DISPLAY".into(), display.clone()),
        ("XAUTHORITY".into(), authority.clone()),
        ("XDG_CURRENT_DESKTOP".into(), "KDE".into()),
        ("HOME".into(), "/nonexistent/ck-x11-keyboard-fixture".into()),
    ]);
    let (planes, control) = rig_with(
        SessionKind::X11,
        bus.selected.clone(),
        false,
        environment,
        true,
        |session| {
            session.connect_x11 = true;
            session.fronting_reviewed = true;
            Arc::make_mut(&mut session.admitted)
                .extend(["computer.type".into(), "computer.keys".into()]);
        },
    );
    let call = |text: &'static str| {
        wire(
            &planes,
            "type",
            json!({"target":"Keyboard Fixture", "text":text}),
        )
    };
    let read = || async {
        wire_observing_consent(
            &planes,
            "read_state",
            json!({"target":"Keyboard Fixture"}),
            || {},
        )
        .await
    };
    assert!(state_text(&read().await).contains("button Apply"));
    tokio::time::sleep(Duration::from_millis(1100)).await;

    let server =
        x11::ProvenX11Server::for_fixture(&display, Some(std::path::Path::new(&authority)))
            .unwrap();
    let x = x11::Connection::open_proven(&server).unwrap();
    *app.effects.keyboard_entry_extents.lock().unwrap() = Some(client_extents(&x, desk.target));
    let devices = x.begin_input_observation().unwrap();
    let xtest_map = x.keyboard_map_for(devices.keyboard).unwrap();
    let code_for = |symbol| {
        xtest_map
            .codes()
            .find(|&code| {
                xtest_map
                    .level(code, 0, 0)
                    .is_some_and(|level| level.keysym == symbol)
            })
            .unwrap()
    };
    let shift = code_for(0xffe1);
    let a = code_for(u32::from(b'a'));
    let b = code_for(u32::from(b'b'));

    for pivot_back in [false, true] {
        if pivot_back {
            let physical = desk.physical_keyboard_tap(b);
            assert_ne!(physical, devices.keyboard);
            let seen = x.drain_input().unwrap();
            assert!(seen.iter().any(|event| matches!(event, x11::InputReading::NewKeyboard { destination, .. } if *destination == devices.keyboard_master)), "{seen:?}");
            assert!(
                seen.iter().any(|event| matches!(event,
                    x11::InputReading::Raw(source, x11::RawInput::Key(code, true), _)
                    if *source == physical && *code == u32::from(b)
                )),
                "{seen:?}"
            );
            assert_eq!(desk.key_events().len(), 2);
            let _ = read().await;
            let idle = call("a").await;
            assert_eq!(idle["outcome"], "not_idle", "{idle}");
            assert!(desk.key_events().is_empty());
            tokio::time::sleep(Duration::from_millis(1100)).await;
        }
        let reply = call("Ab").await;
        assert_eq!(reply["outcome"], "delivery_unconfirmed", "{reply}");
        assert!(desk.requests().is_empty());
        let seen = x.drain_input().unwrap();
        assert!(seen.iter().any(|event| matches!(event, x11::InputReading::NewKeyboard { destination, .. } if *destination == devices.keyboard_master)), "{seen:?}");
        let events = desk.key_events();
        assert_eq!(
            events,
            [
                (desk.target, shift, true, 0),
                (desk.target, a, true, 1),
                (desk.target, a, false, 1),
                (desk.target, shift, false, 1),
                (desk.target, b, true, 0),
                (desk.target, b, false, 0),
            ]
        );
        assert_eq!(reply["containment_rung"], "global_none");
    }

    let reply = call("abc🛰").await;
    assert_eq!(reply["reason"], "character_not_typable", "{reply}");
    assert_eq!(reply["posts_returned"], 0);
    assert!(desk.key_events().is_empty());

    for (key, symbol) in [("l", b'l'), ("t", b't')] {
        let map = x.keyboard_map().unwrap();
        let code = map
            .codes()
            .find(|&code| {
                map.level(code, 0, 0)
                    .is_some_and(|l| l.keysym == u32::from(symbol))
            })
            .unwrap();
        if key == "l" {
            let keys = wire(
                &planes,
                "keys",
                json!({"target":"Keyboard Fixture","keys":["control","option",key]}),
            )
            .await;
            assert_eq!(keys["outcome"], "chord_blocked", "{keys}");
            assert_eq!(keys["reason"], keyboard::LOCK_REASON);
            assert_eq!(keys["posts_returned"], 0);
            assert!(desk.key_events().is_empty());

            // The same floor must see modifiers not named in the request.
            let modifier = |keysym| {
                map.codes()
                    .find(|&code| map.level(code, 0, 0).is_some_and(|l| l.keysym == keysym))
                    .unwrap()
            };
            let ctrl = modifier(0xffe3);
            let alt = modifier(0xffe9);
            x.post_key(ctrl, true).unwrap();
            x.post_key(alt, true).unwrap();
            let _ = desk.key_events();
            let _ = read().await;
            let typed = call("l").await;
            assert_eq!(typed["outcome"], "dispatch_failed", "{typed}");
            assert_eq!(typed["reason"], keyboard::LOCK_REASON);
            assert_eq!(typed["posts_returned"], 0);
            assert!(desk.key_events().is_empty());
            x.post_key(alt, false).unwrap();
            x.post_key(ctrl, false).unwrap();
            let _ = desk.key_events();
            let _ = read().await;
            let idle = call("a").await;
            assert_eq!(idle["outcome"], "not_idle", "{idle}");
            tokio::time::sleep(Duration::from_millis(1100)).await;
        } else {
            for where_ in [x.root(), desk.frame] {
                desk.core_grab(where_, code, 12, true);
                let reply = wire(
                    &planes,
                    "keys",
                    json!({"target":"Keyboard Fixture","keys":["control","option",key]}),
                )
                .await;
                assert_eq!(reply["reason"], "key_grabbed_elsewhere", "{reply}");
                desk.core_grab(where_, code, 12, false);
            }
            desk.xi_grab(code, 12, true);
            let reply = wire(
                &planes,
                "keys",
                json!({"target":"Keyboard Fixture","keys":["control","option",key]}),
            )
            .await;
            assert_eq!(reply["reason"], "key_grabbed_elsewhere", "{reply}");
            desk.xi_grab(code, 12, false);
            desk.active_grab(true);
            let reply = call("a").await;
            assert_eq!(reply["reason"], "key_grabbed_elsewhere", "{reply}");
            desk.active_grab(false);
            assert!(desk.requests().is_empty());
            assert!(desk.key_events().is_empty());
        }
    }

    control
        .lock()
        .await
        .as_mut()
        .unwrap()
        .environment
        .insert("XDG_CURRENT_DESKTOP".into(), "XFCE".into());
    let keys = wire(
        &planes,
        "keys",
        json!({"target":"Keyboard Fixture","keys":["control","s"]}),
    )
    .await;
    assert_eq!(keys["reason"], "shortcut_bindings_unreadable", "{keys}");
    assert_eq!(keys["posts_returned"], 0);

    desk.focus(Some(desk.previous));
    let _ = read().await;
    let initial = desk.stack();
    let reply = call("a").await;
    assert_eq!(reply["outcome"], "delivery_unconfirmed", "{reply}");
    assert_eq!(desk.requests(), [desk.target, desk.previous]);
    assert_eq!(desk.active(), Some(desk.previous));
    assert_eq!(desk.stack(), initial);
    assert_eq!(desk.key_events().len(), 2);

    desk.focus(None);
    let _ = read().await;
    let reply = call("a").await;
    assert_eq!(reply["outcome"], "delivery_unconfirmed", "{reply}");
    assert_eq!(reply["fronting"]["restore"], "not_needed", "{reply}");
    assert_eq!(desk.requests(), [desk.target, desk.previous, desk.target]);
    assert_eq!(desk.key_events().len(), 2);

    desk.focus(Some(desk.previous));
    let _ = read().await;
    desk.delay(230);
    let reply = call("a").await;
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert_eq!(reply["fronting"]["restore"], "restored", "{reply}");
    assert_eq!(desk.active(), Some(desk.previous));
    assert_eq!(desk.stack(), initial);
    assert!(desk.key_events().is_empty());
    assert!(desk.requests().ends_with(&[desk.target, desk.previous]));

    // Ninety taps fit with a cold transition estimate but not after the slow
    // front. The seat uses the measured time even when the window manager is fast again.
    desk.delay(0);
    let before = desk.requests();
    let reply = call(concat!(
        "abcdefghijklmnopqrstuvwxyz",
        "abcdefghijklmnopqrstuvwxyz",
        "abcdefghijklmnopqrstuvwxyz",
        "abcdefghijkl",
    ))
    .await;
    assert_eq!(reply["outcome"], "fronting_bound_exceeded", "{reply}");
    assert_eq!(reply["effect_status"], "not_dispatched", "{reply}");
    assert_eq!(reply["fronting"]["fronted"], false, "{reply}");
    assert_eq!(reply["fronting"]["restore"], "not_needed", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert_eq!(desk.active(), Some(desk.previous));
    assert_eq!(desk.stack(), initial);
    assert_eq!(desk.requests(), before);
    assert!(desk.key_events().is_empty());
    app.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_keyboard_matrix_late_front_misses_restore() {
    let rig = KeyboardRig::start().await;
    let stack = rig.desk.stack();
    let (release, reply) = blocked_activation(&rig).await;
    release.send(()).unwrap();
    rig.late_cleanup("restored").await;
    assert_eq!(rig.desk.requests(), [rig.desk.target, rig.desk.previous]);
    assert_eq!(rig.desk.active(), Some(rig.desk.previous));
    assert_eq!(rig.listener.input_focus().unwrap(), Some(rig.desk.previous));
    assert_eq!(rig.desk.stack(), stack);
    assert!(rig.desk.key_events().is_empty());
    let remedy = reply["remedy"].as_str().unwrap();
    assert!(
        remedy.contains("Editor window") && remedy.contains("may come forward late"),
        "{reply}"
    );
    assert!(!remedy.contains("was left in front"), "{reply}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_front_restores_after_none_before_cutoff() {
    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    let (settle_read, read) = std::sync::mpsc::channel();
    restore_fixture::at(&seat, Checkpoint::SettleReadNone, move |_| {
        settle_read.send(()).unwrap();
    });
    let (start_watch, wait_to_watch) = std::sync::mpsc::channel();
    restore_fixture::at(&seat, Checkpoint::WatchStart, move |_| {
        wait_to_watch.recv_timeout(Duration::from_secs(2)).unwrap();
    });
    let release = block_target_after_none(&rig, true, false).await;
    assert_blocked_at_none(&rig, rig.type_text("a").await);
    read.try_recv()
        .expect("the synchronous settle poll read None");
    release.send(()).unwrap();
    wait_for_active_target(&rig).await;
    start_watch.send(()).unwrap();
    rig.late_cleanup("restored").await;
    assert_eq!(rig.desk.requests(), [rig.desk.target, rig.desk.previous]);
    assert_eq!(rig.desk.active(), Some(rig.desk.previous));
    assert!(rig.desk.key_events().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_settle_rejects_a_second_none_before_target() {
    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    let (read_target, target_read) = std::sync::mpsc::channel();
    restore_fixture::at(&seat, Checkpoint::SettleReadTarget, move |_| {
        assert!(Instant::now() < x11::current_deadline().unwrap());
        read_target.send(()).unwrap();
    });
    let reply = activate_after_none_read(&rig, Checkpoint::SettleReadNone, true).await;
    target_read
        .try_recv()
        .expect("settle must read the target before its cutoff");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["fronting"]["fronted"], false, "{reply}");
    rig.late_cleanup("skipped_stale").await;
    assert_eq!(rig.desk.requests(), [rig.desk.target]);
    assert_eq!(rig.desk.active(), Some(rig.desk.target));
    assert!(rig.desk.key_events().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_settle_hands_a_clean_none_landing_to_the_watcher() {
    let rig = KeyboardRig::start().await;
    let reply = activate_after_none_read(&rig, Checkpoint::SettleReadNone, false).await;
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["fronting"]["fronted"], false, "{reply}");
    rig.late_cleanup("restored").await;
    assert_eq!(rig.desk.requests(), [rig.desk.target, rig.desk.previous]);
    assert_eq!(rig.desk.active(), Some(rig.desk.previous));
    assert!(rig.desk.key_events().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_confirmed_front_after_none_hands_restore_to_the_watcher() {
    let rig = KeyboardRig::start().await;
    let reply = activate_after_none_read(&rig, Checkpoint::FrontReadNone, false).await;
    validate_capability_result("computer.type", &reply).unwrap();
    assert_eq!(reply["outcome"], "restore_failed", "{reply}");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["fronting"]["fronted"], true, "{reply}");
    assert_eq!(reply["target_fronted"], false, "{reply}");
    assert_eq!(reply["posts_returned"], 2, "{reply}");
    assert_eq!(reply["effect_status"], "no_effect_observed", "{reply}");
    assert_eq!(reply["remedy"], HANDED_OFF, "{reply}");
    rig.late_cleanup("restored").await;
    assert_eq!(rig.desk.requests(), [rig.desk.target, rig.desk.previous]);
    assert_eq!(rig.desk.active(), Some(rig.desk.previous));
    assert_eq!(rig.desk.key_events().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_keyboard_clear_before_grab_never_restores_synchronously() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let (_, seat) = rig.live_seat().await;
    let desk = rig.desk.clone();
    let (cleared, clear_processed) = std::sync::mpsc::channel();
    cerebellum_linux::x11::fixture::keyboard::before_next_server_grab(
        &seat.connection,
        move || {
            assert_eq!(desk.active(), Some(desk.target));
            desk.publish_active_only(0);
            cleared.send(()).unwrap();
        },
    );
    let desk = rig.desk.clone();
    restore_fixture::at(&seat, Checkpoint::RestoreStart, move |_| {
        clear_processed
            .try_recv()
            .expect("the keyboard body reached its grab");
        assert_eq!(desk.active(), None);
        desk.publish_active_only(desk.target);
    });
    let reply = rig.type_text("a").await;
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["fronting"]["fronted"], true, "{reply}");
    assert_eq!(reply["target_fronted"], false, "{reply}");
    assert_eq!(reply["remedy"], HANDED_OFF, "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert_eq!(reply["effect_status"], "not_dispatched", "{reply}");
    rig.late_cleanup("skipped_stale").await;
    assert_eq!(rig.desk.requests(), [rig.desk.target]);
    assert_eq!(rig.desk.active(), Some(rig.desk.target));
    assert!(rig.desk.key_events().is_empty());
}

async fn activate_after_none_read(
    rig: &KeyboardRig,
    point: Checkpoint,
    second_none: bool,
) -> Value {
    let (_, seat) = rig.live_seat().await;
    let release =
        block_target_after_none(rig, point == Checkpoint::SettleReadNone, second_none).await;
    let desk = rig.desk.clone();
    let (read_none, read) = std::sync::mpsc::channel();
    restore_fixture::at(&seat, point, move |_| {
        release.send(()).unwrap();
        await_active_in_poll(&desk, Some(desk.target));
        read_none.send(()).unwrap();
    });
    let reply = rig.type_text("a").await;
    read.try_recv()
        .expect("the chosen poll read None and released the WM");
    reply
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_sync_restore_refuses_unmapped_previous_window() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let desk = rig.desk.clone();
    rig.desk.on_next_target_front(move || desk.unmap_previous());
    let reply = rig.type_text("a").await;
    assert_eq!(reply["fronting"]["fronted"], true, "{reply}");
    assert_eq!(reply["fronting"]["restore"], "not_needed", "{reply}");
    assert_eq!(rig.desk.requests(), [rig.desk.target]);
    assert_eq!(rig.desk.active(), Some(rig.desk.target));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_sync_restore_discloses_unreadable_previous_window() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let (_, seat) = rig.live_seat().await;
    let desk = rig.desk.clone();
    restore_fixture::at(&seat, Checkpoint::RestoreStart, move |_| {
        desk.destroy_previous();
    });
    let reply = rig.type_text("a").await;
    assert_eq!(reply["fronting"]["fronted"], true, "{reply}");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["outcome"], "restore_failed", "{reply}");
    assert_eq!(rig.desk.requests(), [rig.desk.target]);
    assert_eq!(rig.desk.active(), Some(rig.desk.target));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_sync_restore_requires_keyboard_focus_on_the_previous_window() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let desk = &rig.desk;
    desk.hold_focus_on_next_front(desk.previous);
    let reply = rig.type_text("a").await;
    assert_eq!(reply["fronting"]["fronted"], true, "{reply}");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["outcome"], "restore_failed", "{reply}");
    assert_eq!(reply["target_fronted"], false, "{reply}");
    assert_eq!(reply["remedy"], HANDED_OFF, "{reply}");
    // The previous window is published, but keys would still go to the
    // target.
    assert_eq!(desk.active(), Some(desk.previous));
    assert_eq!(rig.listener.input_focus().unwrap(), Some(desk.target));
    // The late watch confirms the same request once focus actually moves.
    desk.focus_core_only(desk.previous);
    rig.late_cleanup("restored").await;
    assert_eq!(desk.requests(), [desk.target, desk.previous]);
    assert_eq!(rig.listener.input_focus().unwrap(), Some(desk.previous));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_settle_target_read_requires_keyboard_focus_on_the_target() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let desk = &rig.desk;
    desk.hold_focus_on_next_front(desk.target);
    let reply = rig.type_text("a").await;
    assert_eq!(reply["fronting"]["fronted"], false, "{reply}");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    // Settle never treated the published target as fronted, so it sent no
    // return of its own.
    assert_eq!(desk.requests(), [desk.target]);
    assert_eq!(rig.listener.input_focus().unwrap(), Some(desk.previous));
    desk.focus_core_only(desk.target);
    rig.late_cleanup("restored").await;
    assert_eq!(desk.requests(), [desk.target, desk.previous]);
    assert_eq!(desk.active(), Some(desk.previous));
    assert!(desk.key_events().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_empty_active_window_restores_from_keyboard_focus() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let desk = &rig.desk;
    // Keyboard focus is on the previous window while no active window is
    // published, as during a window manager's switch.
    desk.clear_active_property();
    assert_eq!(rig.listener.input_focus().unwrap(), Some(desk.previous));
    let reply = rig.type_text("a").await;
    assert_eq!(reply["fronting"]["fronted"], true, "{reply}");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["outcome"], "restore_failed", "{reply}");
    assert_eq!(reply["target_fronted"], false, "{reply}");
    assert_eq!(reply["remedy"], HANDED_OFF, "{reply}");
    // The late watch returns to the window that held keyboard focus.
    rig.late_cleanup("restored").await;
    assert_eq!(desk.requests(), [desk.target, desk.previous]);
    assert_eq!(desk.active(), Some(desk.previous));
    assert_eq!(rig.listener.input_focus().unwrap(), Some(desk.previous));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_none_after_the_return_request_hands_off() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let (_, seat) = rig.live_seat().await;
    let (watching, watch_started) = std::sync::mpsc::channel();
    restore_fixture::at(&seat, Checkpoint::WatchStart, move |_| {
        let _ = watching.send(());
    });
    let desk = rig.desk.clone();
    rig.desk.on_next_previous_front(move || {
        // Clear the property, then finish the switch only once the late
        // watch has started, so the synchronous path reads only None.
        desk.clear_active_property();
        let _ = watch_started.recv_timeout(Duration::from_secs(2));
    });
    let reply = rig.type_text("a").await;
    assert_eq!(reply["fronting"]["fronted"], true, "{reply}");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["outcome"], "restore_failed", "{reply}");
    assert_eq!(reply["remedy"], HANDED_OFF, "{reply}");
    assert!(reply["fronting"]
        .get("person_input_during_fronting")
        .is_none());
    rig.late_cleanup("restored").await;
    assert_eq!(rig.desk.requests(), [rig.desk.target, rig.desk.previous]);
    assert_eq!(rig.desk.active(), Some(rig.desk.previous));
    assert_eq!(rig.listener.input_focus().unwrap(), Some(rig.desk.previous));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_cleanup_never_releases_a_key_it_did_not_post() {
    let reserve_start = Arc::new(std::sync::OnceLock::new());
    let recorded = reserve_start.clone();
    let rig = KeyboardRig::start_fixture(
        Some(Arc::new(move |_, checkpoint| {
            if matches!(checkpoint, KeyboardCheckpoint::BeforeKey) {
                recorded.set(x11::current_deadline().unwrap()).unwrap();
            }
        })),
        true,
    )
    .await;
    rig.bus.enable_keyboard_focus_events();
    rig.background_focus(KeyboardFocus::Entry).await;
    let (_, seat) = rig.live_seat().await;
    let stalled = Arc::new(AtomicBool::new(false));
    let stall = stalled.clone();
    restore_fixture::at(&seat, Checkpoint::DownAdmitted, move |_| {
        // Pass the held-input deadline after the down was admitted but
        // before it was posted.
        let reserve = Duration::from_millis(crate::budgets::RESTORE_PREPARATION_RESERVE_MS);
        wait_to(*reserve_start.get().unwrap() + reserve + Duration::from_millis(1));
        stall.store(true, AtomicOrdering::SeqCst);
    });
    let reply = rig.type_text("a").await;
    assert!(stalled.load(AtomicOrdering::SeqCst), "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert_eq!(reply["detail"]["held_state"], "none_held", "{reply}");
    assert!(rig.xtest_keys().is_empty(), "{reply}");
    assert!(rig.desk.key_events().is_empty());
    assert!(seat.is_live());
    seat.connection.check().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_cleanup_never_releases_a_down_it_never_wrote() {
    let reserve_start = Arc::new(std::sync::OnceLock::new());
    let recorded = reserve_start.clone();
    let rig = KeyboardRig::start_fixture(
        Some(Arc::new(move |_, checkpoint| {
            if matches!(checkpoint, KeyboardCheckpoint::BeforeKey) {
                recorded.set(x11::current_deadline().unwrap()).unwrap();
            }
        })),
        true,
    )
    .await;
    rig.bus.enable_keyboard_focus_events();
    rig.background_focus(KeyboardFocus::Entry).await;
    let (_, seat) = rig.live_seat().await;
    let stalled = Arc::new(AtomicBool::new(false));
    let stall = stalled.clone();
    cerebellum_linux::x11::fixture::keyboard::before_next_key_write(&seat.connection, move || {
        // Every check passed; pass the write's I/O deadline, the restore
        // request deadline, before the XTEST request is written.
        let reserve = Duration::from_millis(crate::budgets::RESTORE_PREPARATION_RESERVE_MS);
        wait_to(*reserve_start.get().unwrap() + reserve + Duration::from_millis(1));
        stall.store(true, AtomicOrdering::SeqCst);
    });
    let reply = rig.type_text("a").await;
    assert!(stalled.load(AtomicOrdering::SeqCst), "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert_eq!(reply["detail"]["held_state"], "none_held", "{reply}");
    assert!(reply["fronting"]
        .get("person_input_during_fronting")
        .is_none());
    assert!(rig.xtest_keys().is_empty(), "{reply}");
    assert!(rig.desk.key_events().is_empty());
    assert!(seat.is_live());
    seat.connection.check().unwrap();
}

/// Run `action` at the `nth` time (from 1) the product reaches `point`.
fn at_nth(
    seat: &Arc<Seat>,
    point: Checkpoint,
    nth: usize,
    action: impl FnOnce(&x11::Connection) + Send + 'static,
) {
    if nth <= 1 {
        restore_fixture::at(seat, point, action);
    } else {
        let again = seat.clone();
        restore_fixture::at(seat, point, move |_| at_nth(&again, point, nth - 1, action));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_restore_confirmation_uses_one_consistent_snapshot() {
    let rig = KeyboardRig::start().await;
    // The return leaves the stack as it was, so the first snapshot after
    // it can confirm the restore without a restack.
    rig.desk.hold_stack_on_next_front(rig.desk.previous);
    rig.background_focus(KeyboardFocus::Entry).await;
    let (_, seat) = rig.live_seat().await;
    // Once the window manager has published the previous window, another
    // client asks to move keyboard focus to a third window between the
    // confirmation snapshot's focus read and its other reads.
    let issued = Arc::new(AtomicBool::new(false));
    let at_decision = Arc::new(std::sync::Mutex::new(None));
    let hook_seat = seat.clone();
    let desk = rig.desk.clone();
    let (issue, record) = (issued.clone(), at_decision.clone());
    restore_fixture::at(&seat, Checkpoint::ReturnRequested, move |_| {
        await_active_in_poll(&desk, Some(desk.previous));
        let mover = desk.clone();
        let sent = issue.clone();
        restore_fixture::at(&hook_seat, Checkpoint::SnapshotFocusRead, move |_| {
            mover.send_focus_core_only(mover.third);
            sent.store(true, AtomicOrdering::SeqCst);
        });
        restore_fixture::at(&hook_seat, Checkpoint::SnapshotTaken, move |wire| {
            // Read on the snapshot's own wire, still under its grab.
            let focus = wire.input_focus().ok().flatten();
            *record.lock().unwrap() = Some((issue.load(AtomicOrdering::SeqCst), focus));
        });
    });
    let reply = rig.type_text("a").await;
    let (issued_first, focus_at_decision) = at_decision
        .lock()
        .unwrap()
        .expect("the confirmation snapshot finished");
    assert!(issued_first, "the competing focus request was issued first");
    // The request was queued behind the snapshot's grab, so every piece of
    // evidence is from one moment and the restore is genuinely confirmed.
    assert_eq!(focus_at_decision, Some(rig.desk.previous), "{reply}");
    assert_eq!(reply["fronting"]["fronted"], true, "{reply}");
    assert_eq!(reply["fronting"]["restore"], "restored", "{reply}");
    await_core_focus(&rig, rig.desk.third).await;
}

async fn await_core_focus(rig: &KeyboardRig, window: u32) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while rig.listener.input_focus().unwrap() != Some(window) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("keyboard focus moved");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_failed_restore_drain_is_not_reported_as_the_person() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let (_, seat) = rig.live_seat().await;
    let stalled = Arc::new(AtomicBool::new(false));
    let stall = stalled.clone();
    let observer = seat.clone();
    restore_fixture::at(&seat, Checkpoint::RestoreStart, move |_| {
        // Stall the restore's first input drain until its read deadline, so
        // the drain fails with the wire still live.
        cerebellum_linux::x11::fixture::keyboard::before_next_observer_sync(
            &observer.connection,
            move || {
                wait_to(x11::current_deadline().unwrap());
                stall.store(true, AtomicOrdering::SeqCst);
            },
        );
    });
    let reply = rig.type_text("a").await;
    assert!(stalled.load(AtomicOrdering::SeqCst), "{reply}");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["outcome"], "restore_failed", "{reply}");
    assert!(reply["fronting"]
        .get("person_input_during_fronting")
        .is_none());
    assert!(seat.is_live(), "{reply}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_person_input_in_the_request_drain_stops_the_return() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let (_, seat) = rig.live_seat().await;
    let keyboard = rig.desk.physical_keyboard();
    let injected = Arc::new(AtomicBool::new(false));
    let inject = injected.clone();
    // The first snapshot is the decision's; the second is the one under the
    // return request's grab. Input after it reaches only the later drain.
    at_nth(&seat, Checkpoint::SnapshotTaken, 2, move |wire| {
        cerebellum_linux::x11::fixture::keyboard::device_key_on_wire(wire, keyboard, 50, true);
        cerebellum_linux::x11::fixture::keyboard::device_key_on_wire(wire, keyboard, 50, false);
        inject.store(true, AtomicOrdering::SeqCst);
    });
    let reply = rig.type_text("a").await;
    assert!(injected.load(AtomicOrdering::SeqCst), "{reply}");
    assert_eq!(reply["fronting"]["restore"], "skipped_person", "{reply}");
    assert_eq!(
        reply["fronting"]["person_input_during_fronting"], true,
        "{reply}"
    );
    assert_eq!(rig.desk.requests(), [rig.desk.target]);
    assert_eq!(rig.desk.active(), Some(rig.desk.target));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_session_change_before_the_return_request_stops_it() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let (serial, seat) = rig.live_seat().await;
    let session = rig.session().clone();
    let replaced = Arc::new(AtomicBool::new(false));
    let replace = replaced.clone();
    // After the session check before the grab, the request's own snapshot
    // sees the session replaced.
    at_nth(&seat, Checkpoint::SnapshotTaken, 2, move |_| {
        session
            .keyboard_epoch
            .store(serial + 1, AtomicOrdering::Release);
        replace.store(true, AtomicOrdering::SeqCst);
    });
    let reply = rig.type_text("a").await;
    assert!(replaced.load(AtomicOrdering::SeqCst), "{reply}");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(rig.desk.requests(), [rig.desk.target]);
    assert_eq!(rig.desk.active(), Some(rig.desk.target));
}

/// Run `action` at the first `point` where `ready` holds; `ready` is
/// rechecked at each arrival until then.
fn at_first(
    seat: &Arc<Seat>,
    point: Checkpoint,
    ready: Arc<dyn Fn(&x11::Connection) -> bool + Send + Sync>,
    action: impl FnOnce(&x11::Connection) + Send + 'static,
) {
    let again = seat.clone();
    restore_fixture::at(seat, point, move |wire| {
        if ready(wire) {
            action(wire);
        } else {
            at_first(&again, point, ready, action);
        }
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_return_request_needs_keyboard_focus_on_the_target() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let (_, seat) = rig.live_seat().await;
    let desk = rig.desk.clone();
    let moved = Arc::new(AtomicBool::new(false));
    let move_flag = moved.clone();
    // Another switch begins after the front: focus leaves the target while
    // the target is still the published active window.
    restore_fixture::at(&seat, Checkpoint::RestoreStart, move |_| {
        desk.focus_core_only(desk.third);
        move_flag.store(true, AtomicOrdering::SeqCst);
    });
    let reply = rig.type_text("a").await;
    assert!(moved.load(AtomicOrdering::SeqCst), "{reply}");
    assert_eq!(reply["fronting"]["fronted"], true, "{reply}");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["remedy"], HANDED_OFF, "{reply}");
    assert_eq!(rig.desk.requests(), [rig.desk.target]);
    rig.late_cleanup("skipped_stale").await;
    assert_eq!(rig.desk.requests(), [rig.desk.target]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_failed_return_request_snapshot_hands_off() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let (_, seat) = rig.live_seat().await;
    let stalled = Arc::new(AtomicBool::new(false));
    let stall = stalled.clone();
    // The first snapshot is the decision's; the second is the return
    // request's. Stall it past its read deadline so its later reads fail.
    at_nth(&seat, Checkpoint::SnapshotFocusRead, 2, move |_| {
        wait_to(x11::current_deadline().unwrap());
        stall.store(true, AtomicOrdering::SeqCst);
    });
    let reply = rig.type_text("a").await;
    assert!(stalled.load(AtomicOrdering::SeqCst), "{reply}");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["remedy"], HANDED_OFF, "{reply}");
    assert!(seat.is_live(), "{reply}");
    rig.late_cleanup("restored").await;
    assert_eq!(rig.desk.requests(), [rig.desk.target, rig.desk.previous]);
    assert_eq!(rig.desk.active(), Some(rig.desk.previous));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_none_before_a_failed_confirmation_snapshot_reaches_the_watch() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let (_, seat) = rig.live_seat().await;
    let (failed_snapshot, snapshot_failed) = std::sync::mpsc::channel();
    let desk = rig.desk.clone();
    rig.desk.on_next_previous_front(move || {
        // Clear the property for the return, and finish the switch as soon
        // as the snapshot that read the clear has failed: the switch is
        // complete before the late watch can see the clear itself.
        desk.clear_active_property();
        let _ = snapshot_failed.recv_timeout(Duration::from_secs(2));
    });
    let stalled = Arc::new(AtomicBool::new(false));
    let stall = stalled.clone();
    let hook_seat = seat.clone();
    restore_fixture::at(&seat, Checkpoint::ReturnRequested, move |_| {
        // In the first confirmation snapshot that reads no active window,
        // fail the reads after that one.
        let ready: Arc<dyn Fn(&x11::Connection) -> bool + Send + Sync> =
            Arc::new(|wire| matches!(wire.active_window_at(), Ok((None, _))));
        at_first(
            &hook_seat,
            Checkpoint::SnapshotFocusRead,
            ready,
            move |_| {
                wait_to(x11::current_deadline().unwrap());
                stall.store(true, AtomicOrdering::SeqCst);
                let _ = failed_snapshot.send(());
            },
        );
    });
    let reply = rig.type_text("a").await;
    assert!(stalled.load(AtomicOrdering::SeqCst), "{reply}");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["remedy"], HANDED_OFF, "{reply}");
    // The watch uses the failed snapshot's read of the cleared active-window
    // property to prove the switch passed through it.
    rig.late_cleanup("restored").await;
    assert_eq!(rig.desk.requests(), [rig.desk.target, rig.desk.previous]);
    assert_eq!(rig.desk.active(), Some(rig.desk.previous));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_sent_return_with_a_dead_confirmation_wire_names_both_windows() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let (_, seat) = rig.live_seat().await;
    let peer = rig.listener.reopen_proven().unwrap();
    let desk = rig.desk.clone();
    restore_fixture::at(&seat, Checkpoint::ReturnRequested, move |wire| {
        cerebellum_linux::x11::fixture::keyboard::disconnect_observer(wire, &peer);
        desk.replace_target_at_same_xid(b"Replacement window");
    });

    let reply = rig.type_text("a").await;
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    // The failed synchronous confirmation left a sent return with the watch.
    rig.late_cleanup("skipped_coverage").await;
    assert_eq!(rig.desk.requests(), [rig.desk.target, rig.desk.previous]);
    assert_eq!(reply["remedy"], "Could not confirm a return from \"Editor window\" to \"Terminal window\"; switch back to \"Terminal window\" if needed", "{reply}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_restored_needs_the_confirmation_wait_still_open() {
    let rig = KeyboardRig::start().await;
    rig.desk.hold_stack_on_next_front(rig.desk.previous);
    rig.background_focus(KeyboardFocus::Entry).await;
    let (_, seat) = rig.live_seat().await;
    let stalled = Arc::new(AtomicBool::new(false));
    let stall = stalled.clone();
    let hook_seat = seat.clone();
    let desk = rig.desk.clone();
    restore_fixture::at(&seat, Checkpoint::ReturnRequested, move |_| {
        // The confirmation wait began before the request and lasts at most
        // the bracket's 200 ms restore wait.
        let wait_ends_by = Instant::now() + Duration::from_millis(200);
        await_active_in_poll(&desk, Some(desk.previous));
        restore_fixture::at(&hook_seat, Checkpoint::SnapshotTaken, move |_| {
            wait_to(wait_ends_by + Duration::from_millis(1));
            stall.store(true, AtomicOrdering::SeqCst);
        });
    });
    let reply = rig.type_text("a").await;
    assert!(stalled.load(AtomicOrdering::SeqCst), "{reply}");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["remedy"], HANDED_OFF, "{reply}");
    rig.late_cleanup("restored").await;
    assert_eq!(rig.desk.active(), Some(rig.desk.previous));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_restack_rechecks_the_session_before_its_deadline() {
    let reserve_start = Arc::new(std::sync::OnceLock::new());
    let recorded = reserve_start.clone();
    let rig = KeyboardRig::start_with(Some(Arc::new(move |_, checkpoint| {
        if matches!(checkpoint, KeyboardCheckpoint::BeforeKey) {
            recorded.set(x11::current_deadline().unwrap()).unwrap();
        }
    })))
    .await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let (_, seat) = rig.live_seat().await;
    let (start_watch, wait_to_watch) = std::sync::mpsc::channel::<()>();
    restore_fixture::at(&seat, Checkpoint::WatchStart, move |_| {
        let _ = wait_to_watch.recv_timeout(Duration::from_secs(5));
    });
    // The restore request deadline is the restore reserve after the input
    // cutoff that the first key ran under.
    let reserve = Duration::from_millis(crate::budgets::RESTORE_PREPARATION_RESERVE_MS);
    let request_end = Arc::new(std::sync::OnceLock::new());
    let (late_start, near) = (reserve_start.clone(), request_end.clone());
    restore_fixture::at(&seat, Checkpoint::RestoreStart, move |_| {
        // Start the restore shortly before its deadline, so the restack
        // comes within one snapshot's grab of it.
        let end = *late_start.get().unwrap() + reserve;
        near.set(end).unwrap();
        wait_to(end - Duration::from_millis(40));
    });
    let stalled = Arc::new(AtomicBool::new(false));
    let stall = stalled.clone();
    let passed = request_end.clone();
    restore_fixture::at(&seat, Checkpoint::RestackRevalidated, move |_| {
        // The recheck took the bracket past its restore-request deadline,
        // still inside the snapshot's grab.
        wait_to(*passed.get().unwrap() + Duration::from_millis(1));
        stall.store(true, AtomicOrdering::SeqCst);
    });
    let reply = rig.type_text("a").await;
    assert!(stalled.load(AtomicOrdering::SeqCst), "{reply}");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    // No restack was sent past the deadline; the late watch has not run.
    assert_eq!(rig.desk.restack_requests(), 0, "{reply}");
    start_watch.send(()).unwrap();
    rig.late_cleanup("restored").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_grab_safe_session_recheck_rereads_the_published_serial() {
    let session_slot = Arc::new(std::sync::OnceLock::<Arc<LinuxSession>>::new());
    let bump = session_slot.clone();
    let rig = KeyboardRig::start_with(Some(Arc::new(move |_, checkpoint| {
        if matches!(checkpoint, KeyboardCheckpoint::SessionRechecked) {
            // A newer epoch is published while the retained session is read.
            let session = bump.get().unwrap();
            let serial = session.keyboard_epoch.load(AtomicOrdering::Acquire);
            session
                .keyboard_epoch
                .store(serial + 1, AtomicOrdering::Release);
        }
    })))
    .await;
    assert!(session_slot.set(rig.session().clone()).is_ok());
    let driver = rig.session().driver();
    let checked = tokio::task::spawn_blocking(move || {
        let (_, _, revalidate, _) = driver.x11_seat_checks().unwrap();
        revalidate()
    })
    .await
    .unwrap();
    assert_eq!(checked, Err("stale_reference"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_restored_rechecks_the_session_first() {
    let rig = KeyboardRig::start().await;
    rig.desk.hold_stack_on_next_front(rig.desk.previous);
    rig.background_focus(KeyboardFocus::Entry).await;
    let (serial, seat) = rig.live_seat().await;
    let session = rig.session().clone();
    let replaced = Arc::new(AtomicBool::new(false));
    let replace = replaced.clone();
    let hook_seat = seat.clone();
    let desk = rig.desk.clone();
    restore_fixture::at(&seat, Checkpoint::ReturnRequested, move |_| {
        await_active_in_poll(&desk, Some(desk.previous));
        // The confirming snapshot is complete; the session is replaced
        // before the restore is accepted.
        restore_fixture::at(&hook_seat, Checkpoint::SnapshotTaken, move |_| {
            session
                .keyboard_epoch
                .store(serial + 1, AtomicOrdering::Release);
            replace.store(true, AtomicOrdering::SeqCst);
        });
    });
    let reply = rig.type_text("a").await;
    assert!(replaced.load(AtomicOrdering::SeqCst), "{reply}");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_restored_rechecks_the_session_first() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let desk = &rig.desk;
    desk.hold_focus_on_next_front(desk.previous);
    let (serial, seat) = rig.live_seat().await;
    let reply = rig.type_text("a").await;
    assert_eq!(reply["remedy"], HANDED_OFF, "{reply}");
    let session = rig.session().clone();
    let replaced = Arc::new(AtomicBool::new(false));
    let replace = replaced.clone();
    // Only the late watch takes snapshots now: its final check is the next.
    restore_fixture::at(&seat, Checkpoint::SnapshotTaken, move |_| {
        session
            .keyboard_epoch
            .store(serial + 1, AtomicOrdering::Release);
        replace.store(true, AtomicOrdering::SeqCst);
    });
    desk.focus_core_only(desk.previous);
    rig.late_cleanup("skipped_coverage").await;
    assert!(replaced.load(AtomicOrdering::SeqCst));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_unreadable_previous_record_in_the_request_snapshot_hands_off() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let (_, seat) = rig.live_seat().await;
    let armed = Arc::new(AtomicBool::new(false));
    let arm = armed.clone();
    let hook_seat = seat.clone();
    let previous = rig.desk.previous;
    // The first snapshot is the decision's; the second is the return
    // request's. Fail only its read of the previous window's record.
    at_nth(&seat, Checkpoint::SnapshotFocusRead, 2, move |_| {
        restore_fixture::fail_next_window_read(&hook_seat, previous);
        arm.store(true, AtomicOrdering::SeqCst);
    });
    let reply = rig.type_text("a").await;
    assert!(armed.load(AtomicOrdering::SeqCst), "{reply}");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["remedy"], HANDED_OFF, "{reply}");
    assert!(seat.is_live(), "{reply}");
    rig.late_cleanup("restored").await;
    assert_eq!(rig.desk.requests(), [rig.desk.target, rig.desk.previous]);
    assert_eq!(rig.desk.active(), Some(rig.desk.previous));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_restored_checks_cancellation_after_the_session_recheck() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let desk = &rig.desk;
    desk.hold_focus_on_next_front(desk.previous);
    let (_, seat) = rig.live_seat().await;
    let reply = rig.type_text("a").await;
    assert_eq!(reply["remedy"], HANDED_OFF, "{reply}");
    let cancellations = rig.wire.cancellations.clone();
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel = cancelled.clone();
    // The watch is cancelled while its session recheck runs, after its
    // final snapshot already proved the return.
    restore_fixture::at(&seat, Checkpoint::LateRestoreRevalidated, move |_| {
        cancellations.cancel_route(7, 1);
        cancel.store(true, AtomicOrdering::SeqCst);
    });
    desk.focus_core_only(desk.previous);
    rig.late_cleanup("skipped_stale").await;
    assert!(cancelled.load(AtomicOrdering::SeqCst));
}

async fn blocked_activation_with_none(rig: &KeyboardRig) -> std::sync::mpsc::Sender<()> {
    let release = block_target_after_none(rig, false, false).await;
    assert_blocked_at_none(rig, rig.type_text("a").await);
    release
}

async fn block_target_after_none(
    rig: &KeyboardRig,
    settle_only: bool,
    second_none: bool,
) -> std::sync::mpsc::Sender<()> {
    rig.background_focus(KeyboardFocus::Entry).await;
    let (release, wait) = std::sync::mpsc::channel();
    let (publish_none, wait_to_publish) = std::sync::mpsc::channel();
    if settle_only {
        let (_, seat) = rig.live_seat().await;
        let desk = rig.desk.clone();
        restore_fixture::at(&seat, Checkpoint::SettleStart, move |_| {
            publish_none.send(()).unwrap();
            await_active_in_poll(&desk, None);
        });
    }
    let desk = rig.desk.clone();
    rig.desk.on_next_target_front(move || {
        if settle_only {
            wait_to_publish
                .recv_timeout(Duration::from_secs(2))
                .unwrap();
        }
        desk.publish_active_only(0);
        let _ = wait.recv_timeout(Duration::from_secs(5));
        if second_none {
            desk.publish_active_only(0);
        }
    });
    release
}

fn await_active_in_poll(desk: &Desk, expected: Option<u32>) {
    let deadline = x11::current_deadline().expect("the poll runs within the bracket");
    loop {
        let active = desk.active();
        assert!(
            Instant::now() < deadline,
            "the WM must publish inside the poll's bound"
        );
        if active == expected {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn assert_blocked_at_none(rig: &KeyboardRig, reply: Value) {
    assert_eq!(rig.desk.active(), None);
    assert_eq!(rig.desk.requests(), [rig.desk.target]);
    assert_eq!(reply["outcome"], "restore_failed", "{reply}");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["fronting"]["fronted"], false, "{reply}");
    assert_eq!(reply["effect_status"], "not_dispatched", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_front_rejects_a_core_only_focus_excursion() {
    let rig = KeyboardRig::start().await;
    let (release, _) = blocked_activation(&rig).await;
    let desk = &rig.desk;
    desk.focus_core_only(desk.third);
    assert_eq!(rig.listener.input_focus().unwrap(), Some(desk.third));
    desk.focus_core_only(desk.previous);
    assert_eq!(desk.active(), Some(desk.previous));
    release.send(()).unwrap();

    rig.late_cleanup("skipped_stale").await;
    assert_eq!(desk.requests(), [desk.target]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_front_same_user_core_only_residual() {
    let rig = KeyboardRig::start().await;
    let (release, _) = blocked_activation(&rig).await;
    let desk = &rig.desk;
    desk.focus_core_only(desk.third);
    assert_eq!(rig.listener.input_focus().unwrap(), Some(desk.third));
    assert_eq!(desk.active(), Some(desk.previous));
    release.send(()).unwrap();

    // Known limitation: a program running as the same user can move focus
    // with XSetInputFocus through a window nobody subscribed to. The previous
    // and target windows then see the same focus events as a direct switch,
    // so the late watch cannot tell and still restores.
    rig.late_cleanup("restored").await;
    assert_eq!(desk.requests(), [desk.target, desk.previous]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_front_rejects_a_second_none() {
    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    let (release_watch, wait_to_watch) = std::sync::mpsc::channel();
    restore_fixture::at(&seat, Checkpoint::WatchStart, move |_| {
        wait_to_watch.recv_timeout(Duration::from_secs(2)).unwrap();
    });
    let release = blocked_activation_with_none(&rig).await;
    rig.desk.publish_active_only(0);
    release_watch.send(()).unwrap();
    rig.late_cleanup("skipped_stale").await;
    release_without_restore(&rig, release).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_front_keeps_coverage_at_the_front_cutoff() {
    late_front_keeps_coverage_at_cutoff(Checkpoint::FrontPoll).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_front_keeps_coverage_at_the_settle_cutoff() {
    late_front_keeps_coverage_at_cutoff(Checkpoint::SettleStart).await;
}

async fn late_front_keeps_coverage_at_cutoff(point: Checkpoint) {
    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    let (entered_sync, sync_entered) = tokio::sync::oneshot::channel();
    let (release_sync, wait_to_sync) = std::sync::mpsc::channel();
    restore_fixture::at(&seat, point, move |wire| {
        cerebellum_linux::x11::fixture::keyboard::before_next_observer_sync(wire, move || {
            entered_sync.send(x11::current_deadline().unwrap()).unwrap();
            wait_to_sync.recv_timeout(Duration::from_secs(2)).unwrap();
        });
    });
    let release_wm = block_target_after_none(&rig, false, false).await;
    let (reply, ()) = tokio::join!(rig.type_text("a"), async {
        let cutoff = tokio::time::timeout(Duration::from_secs(2), sync_entered)
            .await
            .unwrap()
            .unwrap();
        // The observer passed its deadline check but has not written the
        // sync request yet. Let the actual bracket deadline expire there.
        tokio::time::sleep_until(cutoff.into()).await;
        release_sync.send(()).unwrap();
    });
    assert_blocked_at_none(&rig, reply);
    rig.desk.publish_active_only(0);
    rig.late_cleanup("skipped_stale").await;
    assert!(
        seat.is_live(),
        "an ordinary cutoff must not retire the observer"
    );
    release_without_restore(&rig, release_wm).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_front_rejects_none_with_previous_unmapped() {
    let rig = KeyboardRig::start().await;
    let release = blocked_activation_with_none(&rig).await;
    rig.desk.unmap_previous();
    release_without_restore(&rig, release).await;
    rig.late_cleanup("skipped_stale").await;
    assert_eq!(rig.desk.requests(), [rig.desk.target]);
}

async fn blocked_activation(rig: &KeyboardRig) -> (std::sync::mpsc::Sender<()>, Value) {
    rig.background_focus(KeyboardFocus::Entry).await;
    assert!(rig.desk.requests().is_empty());
    let (release, wait) = std::sync::mpsc::channel();
    rig.desk.on_next_target_front(move || {
        // A failed assertion drops the sender; leave that assertion as the
        // failure instead of also panicking on the WM thread during teardown.
        assert_ne!(
            wait.recv_timeout(Duration::from_secs(5)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout),
            "the test never released the WM"
        );
    });
    let reply = rig.type_text("a").await;
    assert_eq!(reply["outcome"], "restore_failed", "{reply}");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["fronting"]["fronted"], false, "{reply}");
    assert_eq!(reply["effect_status"], "not_dispatched", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert_eq!(rig.desk.active(), Some(rig.desk.previous));
    assert_eq!(rig.desk.requests(), [rig.desk.target]);
    assert!(rig.desk.key_events().is_empty());
    (release, reply)
}

async fn release_without_restore(rig: &KeyboardRig, release: std::sync::mpsc::Sender<()>) {
    release.send(()).unwrap();
    wait_for_active_target(rig).await;
    assert_eq!(rig.desk.requests(), [rig.desk.target]);
    assert!(rig.desk.key_events().is_empty());
}

async fn wait_for_active_target(rig: &KeyboardRig) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while rig.desk.active() != Some(rig.desk.target) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the WM eventually honors the original front request");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_front_leaves_focus_alone_after_person_input() {
    let rig = KeyboardRig::start().await;
    let (release, _) = blocked_activation(&rig).await;
    let key = rig.code(u32::from(b'b'));
    rig.desk.physical_keyboard_tap(key);
    rig.late_cleanup("skipped_person").await;
    assert_eq!(rig.desk.key_events().len(), 2);
    release_without_restore(&rig, release).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_front_leaves_focus_alone_after_motion() {
    let rig = KeyboardRig::start().await;
    let (release, _) = blocked_activation(&rig).await;
    let (x, y) = rig.listener.pointer_position().unwrap();
    rig.listener
        .post_pointer_motion((if x > 0 { x - 1 } else { x + 1 }, y))
        .unwrap();
    rig.late_cleanup("skipped_person").await;
    release_without_restore(&rig, release).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_front_leaves_focus_alone_after_button_input() {
    let rig = KeyboardRig::start().await;
    let (release, _) = blocked_activation(&rig).await;
    rig.listener.post_pointer_button(1, true).unwrap();
    rig.listener.post_pointer_button(1, false).unwrap();
    rig.late_cleanup("skipped_person").await;
    release_without_restore(&rig, release).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_front_leaves_focus_alone_after_a_third_window() {
    let rig = KeyboardRig::start().await;
    let (release, _) = blocked_activation(&rig).await;
    rig.desk.focus(Some(rig.desk.third));
    rig.desk.focus(Some(rig.desk.previous));
    rig.late_cleanup("skipped_stale").await;
    release_without_restore(&rig, release).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_front_never_restores_a_destroyed_window() {
    let rig = KeyboardRig::start().await;
    let (release, _) = blocked_activation(&rig).await;
    rig.desk.destroy_previous();
    rig.late_cleanup("skipped_stale").await;
    release_without_restore(&rig, release).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_front_yields_to_a_new_request_for_previous_xid() {
    let rig = KeyboardRig::start().await;
    let (release, _) = blocked_activation(&rig).await;
    let desk = &rig.desk;
    assert_eq!(
        rig.listener.owner_pid(desk.target).unwrap(),
        rig.listener.owner_pid(desk.previous).unwrap()
    );
    rig.listener
        .request_active(desk.previous, Some(desk.previous))
        .unwrap();
    // The window manager has not yet read the newer request or changed focus.
    assert_eq!(desk.requests(), [desk.target]);
    rig.late_cleanup("skipped_stale").await;
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while desk.requests() != [desk.target, desk.previous]
            || desk.active() != Some(desk.previous)
        {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    assert!(desk.key_events().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_front_yields_to_a_new_request_for_target_xid() {
    let rig = KeyboardRig::start().await;
    let (release, _) = blocked_activation(&rig).await;
    let desk = &rig.desk;
    rig.listener
        .request_active(desk.target, Some(desk.previous))
        .unwrap();
    assert_eq!(desk.requests(), [desk.target]);
    rig.late_cleanup("skipped_stale").await;
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while desk.requests() != [desk.target, desk.target] || desk.active() != Some(desk.target) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    assert!(desk.key_events().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_unfronted_read_stops_the_live_watch() {
    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    let domain = rig.wire.computer.as_ref().unwrap().fronting_lock.domain();
    let (watching, started) = tokio::sync::oneshot::channel();
    restore_fixture::at(&seat, Checkpoint::WatchStart, move |_| {
        watching.send(()).unwrap();
        await_x11_watch_stop(domain, Duration::from_secs(1));
    });
    let (release, _) = blocked_activation(&rig).await;
    tokio::time::timeout(Duration::from_secs(1), started)
        .await
        .unwrap()
        .unwrap();
    let reply = wire(
        &rig.wire,
        "read_state",
        json!({"target":"Keyboard Fixture"}),
    )
    .await;
    assert!(state_text(&reply).contains("button Apply"), "{reply}");
    rig.late_cleanup("skipped_stale").await;
    assert_eq!(rig.desk.requests(), [rig.desk.target]);
    release_without_restore(&rig, release).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_binding_during_revalidation_stops_the_return_write() {
    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    let plane = rig.wire.computer.as_ref().unwrap();
    let domain = plane.fronting_lock.domain();
    let (grant, _) = rig
        .session()
        .select("Keyboard Fixture", true)
        .await
        .unwrap();
    // Let the first call register its restore before admitting the binder.
    // The blocked window manager still keeps revalidation from starting.
    let (release, _) = blocked_activation(&rig).await;
    let call = Arc::new(crate::TerminalArbiter::new(request(
        90,
        "computer.read_state",
        json!({}),
    )));
    call.fronting_domain.store(domain, AtomicOrdering::Release);
    let lease = plane
        .serializer
        .quarantine
        .enter(None, "computer.read_state", Some(call));
    let (bind, binding) = std::sync::mpsc::channel();
    let binder = tokio::task::spawn_blocking(move || {
        binding
            .recv_timeout(crate::test_support::HANG_GUARD)
            .unwrap();
        lease.bind(&grant);
    });
    restore_fixture::at(&seat, Checkpoint::LateRestoreRevalidated, move |_| {
        bind.send(()).unwrap();
        await_x11_watch_stop(domain, Duration::from_millis(50));
    });
    release.send(()).unwrap();
    rig.late_cleanup("skipped_stale").await;
    binder.await.unwrap();
    assert_eq!(rig.desk.requests(), [rig.desk.target]);
}

fn await_x11_watch_stop(domain: usize, bound: Duration) {
    let stop = crate::terminal_arbiter::x11_watch_stop_for_test(domain).expect("live X11 watch");
    let end = Instant::now() + bound;
    while stop.load(AtomicOrdering::Acquire) == 0 {
        assert!(
            Instant::now() < end,
            "the new call did not mark the live X11 watch"
        );
        std::thread::yield_now();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_front_checks_cancellation_inside_the_grab() {
    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    let (release, _) = blocked_activation(&rig).await;
    let cancellations = rig.wire.cancellations.clone();
    cerebellum_linux::x11::fixture::button::after_next_server_grab(&seat.connection, move || {
        cancellations.cancel_route(7, 1);
    });
    release_without_restore(&rig, release).await;
    rig.late_cleanup("skipped_stale").await;
    assert_eq!(rig.desk.requests(), [rig.desk.target]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_front_records_an_early_observer_disconnect() {
    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    let peer = rig.listener.reopen_proven().unwrap();
    rig.background_focus(KeyboardFocus::Entry).await;
    let (release, wait) = std::sync::mpsc::channel();
    rig.desk.on_next_target_front(move || {
        cerebellum_linux::x11::fixture::keyboard::disconnect_observer(&seat.connection, &peer);
        let _ = wait.recv_timeout(Duration::from_secs(5));
    });
    let reply = rig.type_text("a").await;
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    rig.late_cleanup("skipped_coverage").await;
    release_without_restore(&rig, release).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_restore_observes_input_in_the_post_send_drain() {
    use cerebellum_linux::x11::fixture::keyboard::device_key_on_wire;

    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    let code = rig.code(b'b'.into());
    let physical = rig.desk.physical_keyboard();
    let (release_target, _) = blocked_activation(&rig).await;
    let (acknowledge_restore, wait_to_acknowledge) = std::sync::mpsc::channel();
    rig.desk.on_next_previous_front(move || {
        let _ = wait_to_acknowledge.recv_timeout(Duration::from_secs(2));
    });
    let cancellations = rig.wire.cancellations.clone();
    restore_fixture::at(&seat, Checkpoint::RestoreSent, move |wire| {
        device_key_on_wire(wire, physical, code, true);
        device_key_on_wire(wire, physical, code, false);
        // Prevent the acknowledgement loop from seeing the input instead.
        cancellations.cancel_route(7, 1);
    });
    release_target.send(()).unwrap();
    rig.late_cleanup("sent_with_input_observed").await;
    assert_eq!(rig.desk.active(), Some(rig.desk.target));
    acknowledge_restore.send(()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_last_holder_releases_window_selection_after_drain_deadline() {
    use cerebellum_linux::x11::fixture::keyboard::window_event_selection;

    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    let previous = rig.desk.previous;
    let first = seat.record(previous).unwrap();
    let last = seat.record(previous).unwrap();
    seat.connection.watch_core_focus(previous).unwrap();
    assert_eq!(
        window_event_selection(&seat.connection, previous),
        (true, true)
    );
    drop(first);
    assert_eq!(
        window_event_selection(&seat.connection, previous),
        (true, true)
    );
    {
        let _expired = x11::bracket_scope(Instant::now());
        assert!(matches!(
            seat.connection.drain_input_with_deadline(),
            Err(x11::InputDrainError::SyncDeadline)
        ));
        drop(last);
    }
    assert!(seat.is_live());
    assert_eq!(
        window_event_selection(&seat.connection, previous),
        (false, false)
    );
}

struct KeyboardRig {
    desk: Arc<Desk>,
    wire: crate::Planes,
    listener: x11::Connection,
    devices: x11::InputDevices,
    app: Arc<cerebellum_linux::atspi::fixture::TestAtspiApp>,
    bus: TestAtspiBus,
}

impl KeyboardRig {
    async fn late_cleanup(&self, status: &str) {
        let audit = &self.wire.computer.as_ref().unwrap().audit;
        let record = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let bytes = audit
                    .request(|audit| Ok(audit.journal().export_bytes()))
                    .receive()
                    .await
                    .unwrap();
                for entry in serde_json::Deserializer::from_slice(&bytes).into_iter::<Value>() {
                    let entry = cerebellum_computer::audit::ComputerJournalCodec::decode_entry(
                        entry.unwrap().to_string().as_bytes(),
                    )
                    .unwrap();
                    let Some(material) = entry.get("completed_result") else {
                        continue;
                    };
                    let material: Vec<u8> = serde_json::from_value(material.clone()).unwrap();
                    let result: Value = serde_json::from_slice(&material).unwrap();
                    if result["cleanup"] == "restore" {
                        return result;
                    }
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("late restore is recorded in the journal");
        assert_eq!(record["restore"], status, "{record}");
        assert_eq!(record["target_xid"], self.desk.target, "{record}");
        assert_eq!(record["previous_xid"], self.desk.previous, "{record}");
        assert_eq!(
            record["person_input_during_fronting"],
            matches!(status, "skipped_person" | "sent_with_input_observed"),
            "{record}"
        );
    }

    async fn start() -> Self {
        Self::start_with(None).await
    }

    async fn start_with(checkpoint: Option<Arc<TestKeyboardCheckpoint>>) -> Self {
        Self::start_fixture(checkpoint, false).await
    }

    async fn start_fixture(
        checkpoint: Option<Arc<TestKeyboardCheckpoint>>,
        collection: bool,
    ) -> Self {
        Self::start_configured(checkpoint, collection, |_| {}).await
    }

    async fn start_configured(
        checkpoint: Option<Arc<TestKeyboardCheckpoint>>,
        collection: bool,
        configure: impl FnOnce(&mut LinuxSession),
    ) -> Self {
        let display = std::env::var("CK_X11_KEYBOARD_DISPLAY").unwrap();
        let authority = std::env::var("XAUTHORITY").unwrap();
        let desk = Arc::new(Desk::open(&display));
        let server =
            x11::ProvenX11Server::for_fixture(&display, Some(std::path::Path::new(&authority)))
                .unwrap();
        let listener = x11::Connection::open_proven(&server).unwrap();
        let devices = listener.begin_input_observation().unwrap();
        let bus = TestAtspiBus::start().await;
        bus.enable_keyboard_focus_events();
        let app = bus
            .app_with_focus_collection("Keyboard Fixture", collection)
            .await;
        *app.effects.keyboard_entry_extents.lock().unwrap() =
            Some(client_extents(&listener, desk.target));
        let environment = Environment::from([
            ("DISPLAY".into(), display),
            ("XAUTHORITY".into(), authority),
            ("XDG_CURRENT_DESKTOP".into(), "KDE".into()),
            ("HOME".into(), "/nonexistent/ck-x11-keyboard-fixture".into()),
        ]);
        let (wire, _) = rig_with(
            SessionKind::X11,
            bus.selected.clone(),
            false,
            environment,
            true,
            |session| {
                session.connect_x11 = true;
                session.fronting_reviewed = true;
                session.keyboard_checkpoint_for_test = checkpoint;
                session.proof_for_test = Some(keyboard_fixture_identity);
                Arc::make_mut(&mut session.admitted)
                    .extend(["computer.type".into(), "computer.keys".into()]);
                configure(session);
            },
        );
        let rig = Self {
            desk,
            wire,
            listener,
            devices,
            app: Arc::new(app),
            bus,
        };
        rig.remember().await;
        tokio::time::sleep(Duration::from_millis(1100)).await;
        rig
    }

    fn session(&self) -> &Arc<LinuxSession> {
        self.wire
            .computer
            .as_ref()
            .unwrap()
            .linux_session
            .as_ref()
            .unwrap()
    }

    fn before_extents_reply(&self, hook: impl FnOnce() + Send + 'static) {
        *self
            .app
            .effects
            .keyboard_entry_before_extents_reply
            .lock()
            .unwrap() = Some(Box::new(hook));
    }

    fn announce_after_grab(
        &self,
        seat: &Seat,
        event: KeyboardEvent,
        change: impl FnOnce() + Send + 'static,
    ) {
        let runtime = tokio::runtime::Handle::current();
        let app = self.app.clone();
        cerebellum_linux::x11::fixture::keyboard::after_next_server_grab(
            &seat.connection,
            move || {
                change();
                runtime.block_on(app.emit_keyboard_event(event));
            },
        );
    }

    async fn live_seat(&self) -> (u64, Arc<Seat>) {
        let (epoch, locked) = self.session().refresh().await.unwrap();
        assert!(!locked);
        (
            epoch.serial,
            epoch.x11.as_ref().unwrap().seat.clone().unwrap(),
        )
    }

    async fn remember(&self) {
        let reply = wire_observing_consent(
            &self.wire,
            "read_state",
            json!({"target":"Keyboard Fixture"}),
            || {},
        )
        .await;
        assert!(state_text(&reply).contains("button Apply"));
    }

    async fn type_text(&self, text: &str) -> Value {
        wire(
            &self.wire,
            "type",
            json!({"target":"Keyboard Fixture", "text":text}),
        )
        .await
    }

    async fn dispatch_active(&self) -> Result<DispatchResult, DriverError> {
        self.dispatch_active_text("a", || false).await
    }

    async fn dispatch_active_text(
        &self,
        text: &str,
        cancelled: impl Fn() -> bool + Send + 'static,
    ) -> Result<DispatchResult, DriverError> {
        self.dispatch_active_text_paced(text, Duration::ZERO, cancelled)
            .await
    }

    async fn dispatch_active_text_paced(
        &self,
        text: &str,
        interval: Duration,
        cancelled: impl Fn() -> bool + Send + 'static,
    ) -> Result<DispatchResult, DriverError> {
        self.dispatch_active_action(SyntheticAction::type_text(text), interval, cancelled)
            .await
    }

    async fn dispatch_active_action(
        &self,
        action: SyntheticAction,
        interval: Duration,
        cancelled: impl Fn() -> bool + Send + 'static,
    ) -> Result<DispatchResult, DriverError> {
        let mut driver = self.session().driver();
        let dispatch = move || {
            let target = driver
                .source()
                .inventory()
                .unwrap()
                .into_iter()
                .find_map(|app| app.grant.filter(|grant| grant.pid == std::process::id()))
                .expect("the fixture application is bound to this process");
            driver.dispatch_per_pid_paced(
                cerebellum_computer::dispatch::may_act(
                    &cerebellum_computer::dispatch::OpenGate,
                    || true,
                    &cerebellum_core::dispatch_witness::DispatchWitness::armed(),
                )
                .unwrap(),
                SyntheticDispatchRequest { target, action },
                interval,
                &cancelled,
            )
        };
        #[cfg(feature = "desk-probe")]
        let dispatch = cerebellum_linux::desk_trace::carry(dispatch);
        tokio::task::spawn_blocking(dispatch).await.unwrap()
    }

    fn focus_reading(&self, read: impl Fn() -> KeyboardFocus + Send + Sync + 'static) {
        *self.app.effects.keyboard_focus.lock().unwrap() = Some(Box::new(read));
    }

    async fn background_focus(&self, focus: KeyboardFocus) {
        let desk = self.desk.clone();
        self.focus_reading(move || {
            if desk.active_without_x() == Some(desk.target) {
                focus
            } else {
                KeyboardFocus::None
            }
        });
        self.desk.focus(Some(self.desk.previous));
        self.remember().await;
    }

    fn code(&self, symbol: u32) -> u8 {
        let map = self
            .listener
            .keyboard_map_for(self.devices.keyboard)
            .unwrap();
        let mut codes = map.codes();
        codes
            .find(|&code| {
                map.level(code, 0, 0)
                    .is_some_and(|level| level.keysym == symbol)
            })
            .unwrap()
    }

    fn xtest_keys(&self) -> Vec<(u32, bool)> {
        self.listener
            .drain_input()
            .unwrap()
            .into_iter()
            .filter_map(|reading| match reading {
                x11::InputReading::Raw(source, x11::RawInput::Key(code, down), _)
                    if source == self.devices.keyboard =>
                {
                    Some((code, down))
                }
                _ => None,
            })
            .collect()
    }

    async fn second_device_interrupt(&self) -> Value {
        let code = self.code(b'a'.into());
        let physical = self.desk.physical_keyboard();
        let (_, seat) = self.live_seat().await;
        cerebellum_linux::x11::fixture::keyboard::after_next_key_post_on_wire(
            &seat.connection,
            move |wire| {
                cerebellum_linux::x11::fixture::keyboard::device_key_on_wire(
                    wire, physical, code, true,
                );
            },
        );
        let reply = self.type_text("abc").await;
        let down_after_cleanup = self.desk.device_key_is_down(physical, code);
        self.desk.device_key(physical, code, false);
        assert!(
            down_after_cleanup,
            "the second device must still hold the key"
        );
        assert_eq!(reply["reason"], "human_or_ambiguous_input", "{reply}");
        assert_eq!(reply["detail"]["held_state"], "unknown", "{reply}");
        assert_eq!(reply["posts_returned"], 1, "{reply}");
        assert_eq!(
            self.xtest_keys(),
            [(u32::from(code), true), (u32::from(code), false)],
            "only the original down and its paired cleanup up"
        );
        reply
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_background_field_receives_keys_only_after_activation() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let reply = rig.type_text("a").await;
    assert_eq!(reply["outcome"], "delivery_unconfirmed", "{reply}");
    let code = rig.code(b'a'.into());
    assert_eq!(
        rig.desk.key_events(),
        [
            (rig.desk.target, code, true, 0),
            (rig.desk.target, code, false, 0)
        ]
    );
    assert_keyboard_restore(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_keyboard_bracket_reuses_preflight_session_until_restore() {
    let active_desk = Arc::new(std::sync::OnceLock::<Arc<Desk>>::new());
    let discoveries = Arc::new(AtomicUsize::new(0));
    let desk = active_desk.clone();
    let count = discoveries.clone();
    let rig = KeyboardRig::start_configured(None, false, |session| {
        let read = std::mem::replace(&mut session.read, Box::new(|| unreachable!()));
        session.read = Box::new(move || {
            if desk
                .get()
                .is_some_and(|desk| desk.active() == Some(desk.target))
            {
                count.fetch_add(1, AtomicOrdering::SeqCst);
            }
            read()
        });
    })
    .await;
    rig.background_focus(KeyboardFocus::Entry).await;
    assert!(active_desk.set(rig.desk.clone()).is_ok());
    let stack = rig.desk.stack();
    let reply = rig.type_text("a").await;
    assert_eq!(reply["outcome"], "delivery_unconfirmed", "{reply}");
    assert_keyboard_restore(&rig, &stack, &reply);
    assert_eq!(discoveries.load(AtomicOrdering::SeqCst), 0);
}

#[cfg(feature = "desk-probe")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "measurement: requires a private Xvfb display and desk-probe tracing"]
async fn native_x11_desk_trace_measures_focus_posts_and_confirmations() {
    let display = std::env::var("CK_X11_KEYBOARD_DISPLAY").unwrap();
    let authority = std::env::var("XAUTHORITY").unwrap();
    // Keep Xvfb from resetting when the first fixture disconnects.
    let server =
        x11::ProvenX11Server::for_fixture(&display, Some(std::path::Path::new(&authority)))
            .unwrap();
    let _display_guard = x11::Connection::open_proven(&server).unwrap();
    for collection in [false, true] {
        let rig = KeyboardRig::start_fixture(None, collection).await;
        let trace = cerebellum_linux::desk_trace::Trace::default();
        let reply = trace
            .scope("computer.type", rig.dispatch_active())
            .await
            .unwrap();
        assert_eq!(reply.delivery_posts_returned, 2);
        let (omitted, events) = trace.drain();
        assert_eq!(omitted, 0);
        let rendered = events
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        for wanted in [
            "trace computer.type",
            "preflight through keymap",
            "AT-SPI focus with both X input-focus checks",
            "classified AT-SPI field",
            "classified AT-SPI window ancestor",
            "classified X window name",
            "pre-grab AT-SPI GetExtents",
            "pre-grab Accessible.GetState (ordered focus history)",
            "last AT-SPI state reply to X11 server grab",
            "Accessible.GetState",
            "Accessible.GetRole",
            "Accessible.GetRoleName",
            "Accessible.GetAttributes",
            "Properties.Get(Accessible.Parent)",
            "Collection.GetMatches",
            "under-grab X geometry re-read",
            "AT-SPI Collection.GetMatches",
            "hold X11 server grab",
            "XTEST key press request",
            "XTEST key release request",
            "confirm XTEST echo",
            "query all-device key release confirmation",
        ] {
            assert!(rendered.contains(wanted), "missing {wanted:?}:\n{rendered}");
        }
        assert_eq!(
            rendered.contains("AT-SPI focus tree walk fallback"),
            !collection
        );
        assert_eq!(rendered.contains("Accessible.GetChildren"), !collection);
    }

    let rig = KeyboardRig::start_fixture(None, true).await;
    let trace = cerebellum_linux::desk_trace::Trace::default();
    let reply = trace
        .scope(
            "computer.type",
            rig.dispatch_active_text_paced("ab", Duration::from_millis(20), || false),
        )
        .await
        .unwrap();
    assert_eq!(reply.delivery_posts_returned, 4);
    let (omitted, events) = trace.drain();
    assert_eq!(omitted, 0);
    let requests: Vec<_> = events.iter().map(|event| event.request()).collect();
    let timing_points = [
        "last grab probe complete",
        "send fence GetNameOwner reply",
        "XTEST down socket write",
    ];
    let points: Vec<_> = events
        .iter()
        .filter(|event| timing_points.contains(&event.request()))
        .map(|event| {
            assert!(event.detail().unwrap().starts_with("trace_time=+"));
            event.request()
        })
        .collect();
    assert_eq!(points, timing_points.repeat(2));
    for (phase, count) in [
        ("pre-grab app GetState round trip", 0),
        ("pre-grab window snapshot", 1),
        ("take X11 server grab", 2),
        ("release X11 server grab", 2),
        ("pre-grab Accessible.GetState (ordered focus history)", 2),
        ("last AT-SPI state reply to X11 server grab", 2),
        ("pre-grab classify AT-SPI field and ancestry", 2),
        ("under-grab X geometry re-read", 2),
        ("complete pre-grab sensitive-field proof", 2),
        ("drain announced AT-SPI changes under X11 grab", 2),
        ("under-grab active keyboard routing probes", 2),
        ("under-grab passive keyboard routing probes", 2),
        ("re-read X keyboard delivery path before post", 2),
        ("re-read X keyboard delivery path after post", 4),
        ("inter-key pacing", 1),
    ] {
        assert_eq!(
            requests.iter().filter(|&&request| request == phase).count(),
            count,
            "{phase}"
        );
    }
    report_routing_ms("no modifiers (two taps)", &events);
    assert_eq!(
        requests
            .into_iter()
            .filter(|phase| matches!(
                *phase,
                "pre-grab window snapshot"
                    | "pre-grab select AT-SPI focus"
                    | "pre-grab classify AT-SPI field and ancestry"
                    | "pre-grab Accessible.GetState (ordered focus history)"
                    | "last AT-SPI state reply to X11 server grab"
                    | "release X11 server grab"
            ))
            .collect::<Vec<_>>(),
        [
            "pre-grab window snapshot",
            "pre-grab select AT-SPI focus",
            "pre-grab classify AT-SPI field and ancestry",
            "pre-grab Accessible.GetState (ordered focus history)",
            "last AT-SPI state reply to X11 server grab",
            "release X11 server grab",
            "pre-grab select AT-SPI focus",
            "pre-grab classify AT-SPI field and ancestry",
            "pre-grab Accessible.GetState (ordered focus history)",
            "last AT-SPI state reply to X11 server grab",
            "release X11 server grab",
        ],
    );

    let num_lock = num_lock_mod(&rig);
    rig.desk.lock_modifiers(num_lock, true);
    for (case, text, posts) in [("NumLock", "a", 2), ("Shift+NumLock", "A", 4)] {
        let reply = trace
            .scope("computer.type", rig.dispatch_active_text(text, || false))
            .await;
        let (omitted, events) = trace.drain();
        assert_eq!(omitted, 0);
        report_routing_ms(case, &events);
        assert_eq!(reply.unwrap().delivery_posts_returned, posts);
    }
    rig.desk.lock_modifiers(num_lock, false);
    use cerebellum_computer::platform::synthetic::{SyntheticKey, SyntheticKeyModifiers};
    let chord = SyntheticAction::key_combination(
        SyntheticKey::T,
        SyntheticKeyModifiers {
            control: true,
            option: true,
            ..SyntheticKeyModifiers::NONE
        },
    );
    let reply = trace
        .scope(
            "computer.keys",
            rig.dispatch_active_action(chord, Duration::ZERO, || false),
        )
        .await;
    let (omitted, events) = trace.drain();
    assert_eq!(omitted, 0);
    report_routing_ms("Ctrl+Alt chord", &events);
    for phase in ["take X11 server grab", "release X11 server grab"] {
        assert_eq!(
            events
                .iter()
                .filter(|event| event.request() == phase)
                .count(),
            3
        );
    }
    assert_eq!(reply.unwrap().delivery_posts_returned, 6);
}

#[cfg(all(test, feature = "desk-probe"))]
fn report_routing_ms(
    case: &str,
    events: &std::collections::VecDeque<cerebellum_linux::desk_trace::Event>,
) {
    for phase in [
        "take X11 server grab",
        "last AT-SPI state reply to X11 server grab",
        "release X11 server grab",
        "under-grab X keyboard delivery path",
        "under-grab active keyboard routing probes",
        "under-grab passive keyboard routing probes",
        "re-read X keyboard delivery path before post",
        "re-read X keyboard delivery path after post",
        "complete pre-grab sensitive-field proof",
        "drain announced AT-SPI changes under X11 grab",
        "hold X11 server grab",
    ] {
        let ms: Vec<_> = events
            .iter()
            .filter(|event| event.request() == phase)
            .map(|event| event.elapsed().as_secs_f64() * 1000.)
            .collect();
        println!("private Xvfb {case}: {phase} ms={ms:?}");
        assert!(!ms.is_empty(), "{case}: no {phase} timing");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_active_typing_accepts_unset_atspi_window_active() {
    let rig = KeyboardRig::start().await;
    // GTK 3 can leave the AT-SPI frame inactive even with a focused entry
    // and both X focus readings on that frame's XID.
    rig.app
        .effects
        .window_inactive
        .store(true, AtomicOrdering::SeqCst);
    assert_eq!(rig.desk.active(), Some(rig.desk.target));
    assert_eq!(rig.listener.input_focus().unwrap(), Some(rig.desk.target));

    let dispatch = rig.dispatch_active().await.unwrap();
    let code = u32::from(rig.code(b'a'.into()));
    assert_eq!(dispatch.delivery_posts_returned, 2);
    assert_eq!(rig.xtest_keys(), [(code, true), (code, false)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_refuses_extents_in_sibling_toplevel() {
    let rig = KeyboardRig::start().await;
    rig.desk.expand_frame();
    rig.desk.place_window(rig.desk.previous, 220, 10);
    *rig.app.effects.keyboard_entry_extents.lock().unwrap() =
        Some(client_extents(&rig.listener, rig.desk.previous));
    rig.app
        .effects
        .keyboard_entry_in_second_window
        .store(true, AtomicOrdering::SeqCst);
    assert_active_keyboard_refusal(&rig, "focus_unreadable").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_refuses_ambiguous_toplevels_without_screen_position() {
    let rig = KeyboardRig::start().await;
    *rig.app.effects.keyboard_entry_extents.lock().unwrap() = Some((0, 0, 120, 24));
    rig.app
        .effects
        .keyboard_entry_in_second_window
        .store(true, AtomicOrdering::SeqCst);
    assert_active_keyboard_refusal(&rig, "focus_unreadable").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_types_in_only_mapped_toplevel_without_screen_position() {
    let rig = KeyboardRig::start().await;
    rig.desk.hide_siblings();
    *rig.app.effects.keyboard_entry_extents.lock().unwrap() = Some((0, 0, 120, 24));
    let dispatch = rig.dispatch_active().await.unwrap();
    let code = u32::from(rig.code(b'a'.into()));
    assert_eq!(dispatch.delivery_posts_returned, 2);
    assert_eq!(rig.xtest_keys(), [(code, true), (code, false)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_refuses_embedded_child_on_a_second_x_client() {
    let rig = KeyboardRig::start().await;
    let display = std::env::var("CK_X11_KEYBOARD_DISPLAY").unwrap();
    let plug = PeerWindow::open(&display, Some(rig.desk.target));
    rig.desk.focus_child(plug.window);
    assert_eq!(
        rig.listener.owner_pid(plug.window).unwrap(),
        Some(std::process::id())
    );
    assert_eq!(rig.listener.input_focus().unwrap(), Some(plug.window));
    assert_active_keyboard_refusal(&rig, "focus_unreadable").await;
    assert!(plug.key_events().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_releases_the_key_without_rereading_accessibility() {
    let rig = KeyboardRig::start().await;
    let pressed = Arc::new(AtomicBool::new(false));
    let (_, seat) = rig.live_seat().await;
    let mark_pressed = pressed.clone();
    cerebellum_linux::x11::fixture::keyboard::after_next_key_post(&seat.connection, move || {
        mark_pressed.store(true, AtomicOrdering::SeqCst);
    });
    let late_reads = Arc::new(AtomicUsize::new(0));
    let reads = late_reads.clone();
    let was_pressed = pressed.clone();
    rig.focus_reading(move || {
        if was_pressed.load(AtomicOrdering::SeqCst) {
            reads.fetch_add(1, AtomicOrdering::SeqCst);
        }
        KeyboardFocus::Entry
    });
    let dispatch = rig.dispatch_active().await.unwrap();
    let code = u32::from(rig.code(b'a'.into()));
    assert_eq!(dispatch.delivery_posts_returned, 2);
    assert_eq!(rig.xtest_keys(), [(code, true), (code, false)]);
    assert!(pressed.load(AtomicOrdering::SeqCst));
    assert_eq!(late_reads.load(AtomicOrdering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_collection_requires_one_non_sensitive_focus_and_falls_back_on_error() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    let reads = Arc::new(AtomicUsize::new(0));
    for (mode, reason) in [
        (KeyboardFocus::None, "focus_unreadable"),
        (KeyboardFocus::Both, "focus_unreadable"),
        (KeyboardFocus::Password, "secure_field_focused"),
    ] {
        reads.store(0, AtomicOrdering::SeqCst);
        let focus_reads = reads.clone();
        rig.focus_reading(move || {
            focus_reads.fetch_add(1, AtomicOrdering::SeqCst);
            mode
        });
        assert_active_keyboard_refusal(&rig, reason).await;
        assert_eq!(
            reads.load(AtomicOrdering::SeqCst),
            2,
            "one history fence and one Collection reply, with no tree walk"
        );
    }
    rig.app
        .effects
        .collection_fails
        .store(true, AtomicOrdering::SeqCst);
    rig.focus_reading(|| KeyboardFocus::Entry);
    let dispatch = rig.dispatch_active().await.unwrap();
    assert_eq!(dispatch.delivery_posts_returned, 2);
    assert_eq!(
        rig.app
            .effects
            .collection_calls
            .load(AtomicOrdering::SeqCst),
        5,
        "classification and the pre-grab floor each try Collection before falling back"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_background_password_is_refused_and_restored() {
    assert_background_focus_refused(KeyboardFocus::Password, "secure_field_focused").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_background_unreadable_focus_is_refused_and_restored() {
    assert_background_focus_refused(KeyboardFocus::Unreadable, "focus_unreadable").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_background_focus_read_spends_the_fronting_bound() {
    let rig = KeyboardRig::start_with(Some(Arc::new(|_, checkpoint| {
        if matches!(checkpoint, KeyboardCheckpoint::BeforeKey) {
            // Start the slow read late enough to hit the typing cutoff
            // before the AT-SPI query times out on its own.
            let end = x11::current_deadline().expect("fronted focus read has a deadline");
            wait_to(end - Duration::from_millis(150));
        }
    })))
    .await;
    rig.background_focus(KeyboardFocus::Slow).await;
    let stack = rig.desk.stack();
    let reply = rig.type_text("a").await;
    assert_eq!(reply["outcome"], "fronting_bound_exceeded", "{reply}");
    assert_eq!(reply["effect_status"], "not_dispatched", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert!(rig.xtest_keys().is_empty());
    assert!(rig.desk.key_events().is_empty());
    assert_keyboard_restore(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_background_typing_admits_thirty_characters() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let text = "abcdefghijklmnopqrstuvwxyzabcd";
    let reply = rig.type_text(text).await;
    assert_eq!(reply["outcome"], "delivery_unconfirmed", "{reply}");
    let expected: Vec<_> = text
        .bytes()
        .flat_map(|byte| {
            let code = u32::from(rig.code(byte.into()));
            [(code, true), (code, false)]
        })
        .collect();
    assert_eq!(rig.xtest_keys(), expected);
    assert_keyboard_restore(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_overlong_text_refuses_before_fronting_or_posting() {
    let rig = KeyboardRig::start().await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let reply = rig.type_text(&"a".repeat(300)).await;
    assert_eq!(reply["outcome"], "fronting_bound_exceeded", "{reply}");
    assert_eq!(reply["effect_status"], "not_dispatched", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert!(rig.xtest_keys().is_empty());
    assert!(rig.desk.key_events().is_empty());
    assert!(rig.desk.requests().is_empty());
    assert_eq!(rig.desk.active(), Some(rig.desk.previous));
    assert_eq!(rig.desk.stack(), stack);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_confirmed_history_classifies_before_grab_but_refuses_a_stalled_recheck() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.bus.enable_keyboard_focus_events();
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    let effects = rig.app.effects.clone();
    rig.before_extents_reply(move || {
        assert_eq!(effects.collection_calls.load(AtomicOrdering::Acquire), 1);
        effects
            .collection_stalls
            .store(true, AtomicOrdering::Release);
    });
    cerebellum_linux::x11::fixture::keyboard::before_next_server_grab(&seat.connection, || {
        panic!("a stalled floor must not grab X");
    });

    let reply = rig.type_text("a").await;
    assert_eq!(reply["reason"], "focus_unreadable", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert!(rig.xtest_keys().is_empty());
    assert_eq!(rig.bus.focus_registration_attempts(), 1);
    assert_eq!(
        rig.app
            .effects
            .collection_calls
            .load(AtomicOrdering::SeqCst),
        5 // One classification and all four stalled attempts.
    );
    assert_keyboard_restore(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_pipelines_the_no_collection_qt_focus_walk_before_the_first_grab() {
    let rig = KeyboardRig::start().await;
    rig.bus.enable_keyboard_focus_events();
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    // Like Qt, this app has no Collection and exposes the editable widget as
    // focused text. Hold one sibling's reply until the entry's child query
    // arrives so serial client round trips cannot pass by running on a fast host.
    rig.app
        .effects
        .keyboard_qt_walk
        .set(tokio::sync::Notify::new())
        .unwrap();

    let reply = rig.type_text("a").await;
    let code = u32::from(rig.code(b'a'.into()));
    assert_eq!(rig.xtest_keys(), [(code, true), (code, false)], "{reply}");
    assert_eq!(rig.bus.focus_registration_attempts(), 1);
    assert_keyboard_restore(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_get_extents_can_make_an_app_x_round_trip() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.bus.enable_keyboard_focus_events();
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let app_x = rig.listener.reopen_proven().unwrap();
    let target = rig.desk.target;
    let round_trip = Arc::new(std::sync::OnceLock::new());
    let completed = round_trip.clone();
    *rig.app
        .effects
        .keyboard_entry_before_extents_reply
        .lock()
        .unwrap() = Some(Box::new(move || {
        let _io = x11::operation_scope();
        completed
            .set(app_x.translate(target, app_x.root()))
            .unwrap();
    }));

    let reply = rig.type_text("a").await;
    assert_eq!(rig.bus.focus_registration_attempts(), 1);
    assert_eq!(reply["outcome"], "delivery_unconfirmed", "{reply}");
    assert!(matches!(round_trip.get(), Some(Ok(_))), "{round_trip:?}");
    let code = rig.code(b'a'.into());
    assert_eq!(
        rig.xtest_keys(),
        [(u32::from(code), true), (u32::from(code), false)]
    );
    assert_eq!(
        rig.desk.key_events(),
        [(target, code, true, 0), (target, code, false, 0)]
    );
    assert_keyboard_restore(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_app_finishes_x_work_between_typing_grabs() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.bus.enable_keyboard_focus_events();
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    let app_x = rig.listener.reopen_proven().unwrap();
    let effects = rig.app.effects.clone();
    let round_trip = Arc::new(std::sync::OnceLock::new());
    let app_round_trip = round_trip.clone();
    cerebellum_linux::x11::fixture::keyboard::after_next_server_ungrab(
        &seat.connection,
        move || {
            *effects.keyboard_pending_work.lock().unwrap() = Some(Box::new(move || {
                // Model a toolkit's main loop: it finishes a synchronous X request
                // for the previous key before it can answer GetState or GetExtents.
                // Xvfb blocks the app's separate connection during a server grab.
                let began = std::time::Instant::now();
                let _io = x11::operation_scope();
                let result = app_x.check();
                app_round_trip.set((began.elapsed(), result)).unwrap();
            }));
        },
    );

    let reply = rig.type_text("ab").await;
    let app_x_result = round_trip.get();
    // The X window receives the keys; the AT-SPI fixture does not edit text.
    assert_eq!(
        reply["outcome"], "delivery_unconfirmed",
        "X round trip {app_x_result:?}: {reply}"
    );
    let (app_x_time, result) = app_x_result.expect("app made its X round trip");
    assert_eq!(*result, Ok(()));
    assert!(
        *app_x_time < Duration::from_millis(75),
        "X round trip {app_x_time:?}"
    );
    let a = rig.code(b'a'.into());
    let b = rig.code(b'b'.into());
    assert_eq!(
        rig.desk.key_events(),
        [
            (rig.desk.target, a, true, 0),
            (rig.desk.target, a, false, 0),
            (rig.desk.target, b, true, 0),
            (rig.desk.target, b, false, 0),
        ]
    );
    assert_eq!(
        rig.xtest_keys(),
        [(a, true), (a, false), (b, true), (b, false)].map(|(code, down)| (u32::from(code), down))
    );
    assert_keyboard_restore(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_chord_lets_the_app_finish_x_work_after_a_down() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.bus.enable_keyboard_focus_events();
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    let effects = rig.app.effects.clone();
    let app_x = rig.listener.reopen_proven().unwrap();
    let completed = Arc::new(AtomicBool::new(false));
    let round_trip = completed.clone();
    cerebellum_linux::x11::fixture::keyboard::after_next_key_post(&seat.connection, move || {
        *effects.keyboard_pending_work.lock().unwrap() = Some(Box::new(move || {
            // The accessibility handler will not answer GetState until the
            // app has processed the preceding modifier using its own X wire.
            let _io = x11::operation_scope();
            app_x.check().unwrap();
            round_trip.store(true, AtomicOrdering::Release);
        }));
    });

    let reply = rig.type_text("A").await;
    assert_eq!(reply["outcome"], "delivery_unconfirmed", "{reply}");
    assert!(completed.load(AtomicOrdering::Acquire));
    let shift = rig.code(0xffe1);
    let a = rig.code(b'a'.into());
    let keys = [(shift, true), (a, true), (a, false), (shift, false)];
    assert_eq!(
        rig.xtest_keys(),
        keys.map(|(code, down)| (u32::from(code), down))
    );
    assert_eq!(
        rig.desk.key_events(),
        [
            (rig.desk.target, shift, true, 0),
            (rig.desk.target, a, true, 1),
            (rig.desk.target, a, false, 1),
            (rig.desk.target, shift, false, 1),
        ]
    );
    assert_keyboard_restore(&rig, &stack, &reply);
}

fn stall_app_floor(
    effects: Arc<cerebellum_linux::atspi::fixture::Effects>,
    attempts: Arc<std::sync::atomic::AtomicUsize>,
    count: usize,
    focus_event: bool,
) {
    let app = Arc::downgrade(&effects);
    *effects.keyboard_entry_stall_role.lock().unwrap() = Some(Box::new(move || {
        if attempts.load(AtomicOrdering::SeqCst) >= count {
            return false;
        }
        attempts.fetch_add(1, AtomicOrdering::SeqCst);
        if focus_event {
            app.upgrade()
                .unwrap()
                .keyboard_focus_events_on_next_state
                .store(true, AtomicOrdering::SeqCst);
        }
        true
    }));
}

async fn type_with_busy_app(
    count: usize,
    focus_event: bool,
) -> (KeyboardRig, Vec<u32>, Value, Duration) {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.bus.enable_keyboard_focus_events();
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let began = Arc::new(std::sync::OnceLock::new());
    let start = began.clone();
    let effects = rig.app.effects.clone();
    let stalled = attempts.clone();
    cerebellum_linux::x11::fixture::keyboard::after_next_server_ungrab(
        &seat.connection,
        move || {
            start.set(std::time::Instant::now()).unwrap();
            stall_app_floor(effects, stalled, count, focus_event);
        },
    );
    let reply = rig.type_text("ab").await;
    assert_eq!(attempts.load(AtomicOrdering::SeqCst), count, "{reply}");
    let elapsed = began.get().unwrap().elapsed();
    // Both the app and observer wires are still usable and the server is free.
    rig.listener.check().unwrap();
    seat.connection.check().unwrap();
    (rig, stack, reply, elapsed)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_typing_retries_when_app_is_doing_x_work() {
    let (rig, stack, reply, _) = type_with_busy_app(1, false).await;
    assert_eq!(reply["outcome"], "delivery_unconfirmed", "{reply}");
    let a = rig.code(b'a'.into());
    let b = rig.code(b'b'.into());
    let keys = [(a, true), (a, false), (b, true), (b, false)];
    assert_eq!(
        rig.desk.key_events(),
        keys.map(|(code, down)| (rig.desk.target, code, down, 0))
    );
    assert_eq!(
        rig.xtest_keys(),
        keys.map(|(code, down)| (u32::from(code), down))
    );
    assert_keyboard_restore(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_typing_refuses_after_three_busy_retries() {
    let (rig, stack, reply, elapsed) = type_with_busy_app(4, false).await;
    assert_eq!(reply["outcome"], "secure_field_refused", "{reply}");
    assert_eq!(reply["reason"], "focus_unreadable", "{reply}");
    assert!(elapsed < Duration::from_millis(150), "{elapsed:?}: {reply}");
    assert_first_tap_only(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_first_floor_retries_before_grabbing() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let stalled = attempts.clone();
    let effects = rig.app.effects.clone();
    rig.before_extents_reply(move || stall_app_floor(effects, stalled, 2, false));

    let reply = rig.type_text("a").await;
    assert_eq!(reply["outcome"], "delivery_unconfirmed", "{reply}");
    assert_eq!(attempts.load(AtomicOrdering::SeqCst), 2);
    let a = rig.code(b'a'.into());
    assert_eq!(
        rig.xtest_keys(),
        [(u32::from(a), true), (u32::from(a), false)]
    );
    assert_eq!(
        rig.desk.key_events(),
        [
            (rig.desk.target, a, true, 0),
            (rig.desk.target, a, false, 0)
        ]
    );
    assert_keyboard_restore(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_chord_busy_retries_release_the_held_modifier() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let stalled = attempts.clone();
    let effects = rig.app.effects.clone();
    cerebellum_linux::x11::fixture::keyboard::after_next_server_ungrab(
        &seat.connection,
        move || {
            stall_app_floor(effects, stalled, 4, false);
        },
    );

    let reply = rig.type_text("A").await;
    assert_eq!(reply["reason"], "focus_unreadable", "{reply}");
    assert_eq!(attempts.load(AtomicOrdering::SeqCst), 4, "{reply}");
    assert_eq!(reply["posts_returned"], 1, "{reply}");
    assert_eq!(reply["detail"]["held_state"], "released", "{reply}");
    let shift = rig.code(0xffe1);
    assert_eq!(
        rig.xtest_keys(),
        [(u32::from(shift), true), (u32::from(shift), false)]
    );
    assert_eq!(rig.listener.keymap_pressed().unwrap(), [0; 32]);
    assert_keyboard_restore(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_typing_refuses_focus_change_during_retry_gap() {
    let (rig, stack, reply, _) = type_with_busy_app(1, true).await;
    assert_eq!(reply["reason"], "focus_changed", "{reply}");
    assert_eq!(
        rig.app
            .effects
            .keyboard_focus_events_sent
            .load(AtomicOrdering::SeqCst),
        2
    );
    assert_first_tap_only(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_ordered_atspi_focus_event_stops_the_next_tap() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.bus.enable_keyboard_focus_events();
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    let effects = rig.app.effects.clone();
    cerebellum_linux::x11::fixture::keyboard::after_next_key_post(&seat.connection, move || {
        effects
            .keyboard_focus_events_on_next_state
            .store(true, AtomicOrdering::SeqCst);
    });
    let reply = rig.type_text("ab").await;
    assert_eq!(reply["reason"], "focus_changed", "{reply}");
    assert_eq!(
        rig.app
            .effects
            .keyboard_focus_events_sent
            .load(AtomicOrdering::SeqCst),
        2
    );
    assert_eq!(
        rig.app
            .effects
            .collection_calls
            .load(AtomicOrdering::SeqCst),
        3 // Initial selection, first down, and the next down before its state check.
    );
    assert_first_tap_only(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_atspi_role_change_without_event_stops_the_next_tap() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.bus.enable_keyboard_focus_events();
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    let effects = rig.app.effects.clone();
    cerebellum_linux::x11::fixture::keyboard::after_next_key_post(&seat.connection, move || {
        effects
            .keyboard_entry_password_role
            .store(true, AtomicOrdering::SeqCst);
    });
    let reply = rig.type_text("ab").await;
    assert_eq!(reply["outcome"], "secure_field_refused", "{reply}");
    assert_eq!(reply["reason"], "secure_field_focused", "{reply}");
    assert_eq!(
        rig.app
            .effects
            .keyboard_focus_events_sent
            .load(AtomicOrdering::SeqCst),
        0
    );
    assert_eq!(
        rig.app
            .effects
            .collection_calls
            .load(AtomicOrdering::SeqCst),
        3 // Initial selection, first down, and the next down before reclassification.
    );
    assert_first_tap_only(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_new_payment_ancestor_without_focus_signal_refuses_first_down() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.bus.enable_keyboard_focus_events();
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let effects = rig.app.effects.clone();
    rig.before_extents_reply(move || {
        effects.window_payment.store(true, AtomicOrdering::Release);
    });
    let reply = rig.type_text("a").await;
    assert_eq!(reply["reason"], "secure_field_focused", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert!(rig.xtest_keys().is_empty());
    assert!(rig.desk.key_events().is_empty());
    assert_eq!(
        rig.app
            .effects
            .keyboard_focus_events_sent
            .load(AtomicOrdering::Acquire),
        0
    );
    assert_keyboard_restore(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_new_payment_attribute_refuses_next_chord_down() {
    for collection in [true, false] {
        let rig = KeyboardRig::start_fixture(None, collection).await;
        rig.background_focus(KeyboardFocus::Entry).await;
        let stack = rig.desk.stack();
        let (_, seat) = rig.live_seat().await;
        let effects = rig.app.effects.clone();
        cerebellum_linux::x11::fixture::keyboard::after_next_key_post(
            &seat.connection,
            move || {
                effects.entry_payment.store(true, AtomicOrdering::Release);
            },
        );
        let reply = rig.type_text("A").await;
        assert_eq!(reply["reason"], "secure_field_focused", "{reply}");
        let shift = u32::from(rig.code(0xffe1));
        assert_eq!(rig.xtest_keys(), [(shift, true), (shift, false)]);
        assert_eq!(
            rig.app
                .effects
                .keyboard_focus_events_sent
                .load(AtomicOrdering::Acquire),
            0
        );
        assert_keyboard_restore(&rig, &stack, &reply);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_unconfirmed_atspi_listener_refuses_before_fronting() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.bus.disable_keyboard_focus_events();
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let reply = rig.type_text("ab").await;
    assert_eq!(reply["reason"], "focus_unreadable", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert_eq!(rig.bus.focus_registration_attempts(), 1);
    assert_eq!(
        rig.app
            .effects
            .collection_calls
            .load(AtomicOrdering::SeqCst),
        0
    );
    assert!(rig.xtest_keys().is_empty());
    assert!(rig.desk.key_events().is_empty());
    assert!(rig.desk.requests().is_empty());
    assert_eq!(rig.desk.stack(), stack);
}

fn assert_first_tap_only(rig: &KeyboardRig, stack: &[u32], reply: &Value) {
    assert_eq!(reply["posts_returned"], 2, "{reply}");
    let code = u32::from(rig.code(b'a'.into()));
    assert_eq!(rig.xtest_keys(), [(code, true), (code, false)]);
    assert_eq!(rig.desk.key_events().len(), 2);
    assert_keyboard_restore(rig, stack, reply);
}

async fn type_after_floor_event(event: Option<KeyboardEvent>) {
    type_after_floor_event_on(event, true).await;
}

async fn type_after_floor_event_on(event: Option<KeyboardEvent>, collection: bool) {
    let rig = KeyboardRig::start_fixture(None, collection).await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    let app = rig.app.clone();
    let runtime = tokio::runtime::Handle::current();
    if event.is_none() {
        let effects = app.effects.clone();
        let ungrabbed = effects.clone();
        let app_x = rig.listener.reopen_proven().unwrap();
        cerebellum_linux::x11::fixture::keyboard::after_next_server_grab(
            &seat.connection,
            move || {
                // A toolkit that answers GetState only after its own X reply
                // would stall on an under-grab call, even for an unchanged field.
                *effects.keyboard_pending_work.lock().unwrap() = Some(Box::new(move || {
                    let _io = x11::operation_scope();
                    app_x.check().unwrap();
                }));
            },
        );
        cerebellum_linux::x11::fixture::keyboard::after_next_server_ungrab(
            &seat.connection,
            move || {
                assert!(ungrabbed
                    .keyboard_pending_work
                    .lock()
                    .unwrap()
                    .take()
                    .is_some());
            },
        );
    }
    cerebellum_linux::x11::fixture::keyboard::before_next_server_grab(
        &seat.connection,
        move || {
            if let Some(event) = event {
                match event {
                    KeyboardEvent::EditorDefunct => app
                        .effects
                        .keyboard_entry_defunct
                        .store(true, AtomicOrdering::SeqCst),
                    KeyboardEvent::WindowChildRemoved => app
                        .effects
                        .keyboard_entry_in_second_window
                        .store(true, AtomicOrdering::SeqCst),
                    // The field now carries a payment hint the attribute
                    // read before this point did not see.
                    KeyboardEvent::EditorAttributesChanged => app
                        .effects
                        .entry_payment
                        .store(true, AtomicOrdering::SeqCst),
                    // A branch the uniqueness proof read, outside the
                    // field's ancestry, announces new children.
                    KeyboardEvent::PaymentChildAdded => {}
                    _ => unreachable!("not a pre-grab floor fixture event"),
                }
                runtime.block_on(app.emit_keyboard_event(event));
            }
        },
    );
    let reply = rig.type_text("a").await;
    if event.is_some() {
        assert!(rig.xtest_keys().is_empty(), "XTEST posted a key: {reply}");
        assert_eq!(reply["posts_returned"], 0, "{reply}");
        assert_eq!(reply["reason"], "focus_changed", "{reply}");
        assert!(rig.desk.key_events().is_empty());
    } else {
        assert_eq!(reply["outcome"], "delivery_unconfirmed", "{reply}");
        let code = u32::from(rig.code(b'a'.into()));
        assert_eq!(rig.xtest_keys(), [(code, true), (code, false)]);
        assert_eq!(rig.desk.key_events().len(), 2);
    }
    assert_keyboard_restore(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_pre_grab_floor_refuses_announced_state_change() {
    type_after_floor_event(Some(KeyboardEvent::EditorDefunct)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_pre_grab_floor_refuses_announced_reparent() {
    type_after_floor_event(Some(KeyboardEvent::WindowChildRemoved)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_pre_grab_floor_posts_for_unchanged_field() {
    type_after_floor_event(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_attribute_change_after_the_attribute_read_refuses_the_down() {
    type_after_floor_event(Some(KeyboardEvent::EditorAttributesChanged)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_children_change_on_a_walked_branch_refuses_the_down() {
    for collection in [true, false] {
        type_after_floor_event_on(Some(KeyboardEvent::PaymentChildAdded), collection).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_floor_change_after_the_under_grab_drain_withholds_the_down() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    let app = rig.app.clone();
    let runtime = tokio::runtime::Handle::current();
    cerebellum_linux::x11::fixture::keyboard::before_next_key_post(&seat.connection, move || {
        // The under-grab drain has already run for this down.
        app.effects
            .entry_payment
            .store(true, AtomicOrdering::SeqCst);
        runtime.block_on(app.emit_keyboard_event(KeyboardEvent::EditorAttributesChanged));
    });
    let reply = rig.type_text("a").await;
    assert_eq!(reply["reason"], "focus_changed", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert!(rig.xtest_keys().is_empty(), "XTEST posted a key: {reply}");
    assert!(rig.desk.key_events().is_empty());
    assert_keyboard_restore(&rig, &stack, &reply);
}

async fn assert_late_floor_signal_withholds_down(rig: &KeyboardRig, event: KeyboardEvent) {
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    let app = rig.app.clone();
    let runtime = tokio::runtime::Handle::current();
    cerebellum_linux::x11::fixture::keyboard::before_next_key_post(&seat.connection, move || {
        // Emit after the first drain so only the send fence can see the signal.
        runtime.block_on(app.emit_keyboard_event(event));
    });
    let reply = rig.type_text("a").await;
    assert!(rig.xtest_keys().is_empty(), "XTEST posted a key: {reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert_eq!(reply["reason"], "focus_changed", "{reply}");
    assert!(rig.desk.key_events().is_empty());
    assert_keyboard_restore(rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_legacy_focus_after_the_drain_withholds_the_down() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.background_focus(KeyboardFocus::Entry).await;
    assert_late_floor_signal_withholds_down(&rig, KeyboardEvent::LegacyFocus).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_qt_other_window_activation_after_the_drain_withholds_the_down() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    background_qt_editor(&rig, EditorContainer::Panel, KeyboardFocus::Kate).await;
    queue_keyboard_events(
        &rig,
        &[KeyboardEvent::WindowActivated, KeyboardEvent::EditorFocused],
    );
    assert_late_floor_signal_withholds_down(&rig, KeyboardEvent::SecondWindowActivated).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_peer_stops_typing_on_both_focus_walks() {
    for collection in [true, false] {
        let rig = KeyboardRig::start_fixture(None, collection).await;
        rig.background_focus(KeyboardFocus::Entry).await;
        let stack = rig.desk.stack();
        let (_, seat) = rig.live_seat().await;
        let late = Arc::new(rig.bus.app("Late keyboard peer").await);
        late.unregister();
        let registering = late.clone();
        cerebellum_linux::x11::fixture::keyboard::after_next_key_post(
            &seat.connection,
            move || {
                registering.register();
            },
        );
        let reply = rig.type_text("ab").await;
        assert_eq!(reply["reason"], "focus_unreadable", "{reply}");
        assert_first_tap_only(&rig, &stack, &reply);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_keyboard_refuses_an_unattributed_registry_peer() {
    let rig = KeyboardRig::start().await;
    let peer = rig.bus.app("Vanished keyboard peer").await;
    let name = peer.peer().to_owned();
    peer.close().await;
    rig.bus.register_peer(&name);
    assert_active_keyboard_refusal(&rig, "accessibility_tree_unavailable").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_keyboard_refuses_an_unreadable_singleton_toolkit() {
    let rig = KeyboardRig::start().await;
    rig.app
        .effects
        .unreadable_toolkit
        .store(true, AtomicOrdering::SeqCst);
    assert_active_keyboard_refusal(&rig, "focus_unreadable").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_active_typing_still_confirms_a_text_change() {
    let rig = KeyboardRig::start().await;
    let effects = rig.app.effects.clone();
    *effects.text.lock().unwrap() = "before:".into();
    let (_, seat) = rig.live_seat().await;
    cerebellum_linux::x11::fixture::keyboard::after_next_key_post(&seat.connection, move || {
        effects.text.lock().unwrap().push('a');
    });
    let reply = rig.type_text("a").await;
    assert_eq!(reply["outcome"], "completed", "{reply}");
    assert_eq!(reply["effect_status"], "effect_observed", "{reply}");
    assert_eq!(rig.desk.key_events().len(), 2);
    assert!(rig.desk.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_exact_focus_refuses_two_focused_accessibles() {
    let rig = KeyboardRig::start().await;
    rig.focus_reading(|| KeyboardFocus::Both);
    assert_active_keyboard_refusal(&rig, "focus_unreadable").await;
}

fn set_editor_view(rig: &KeyboardRig, toolkit: &'static str, container: EditorContainer) {
    assert!(rig
        .app
        .effects
        .keyboard_editor_view
        .set(KeyboardEditorView { toolkit, container })
        .is_ok());
}

fn queue_keyboard_events(rig: &KeyboardRig, events: &[KeyboardEvent]) {
    *rig.app
        .effects
        .keyboard_events_before_classification
        .lock()
        .unwrap() = events.to_vec();
}

async fn background_qt_editor(rig: &KeyboardRig, container: EditorContainer, focus: KeyboardFocus) {
    set_editor_view(rig, "Qt", container);
    rig.bus.enable_keyboard_focus_events();
    rig.background_focus(focus).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_qt_requires_a_confirmed_focus_anchor() {
    let rig = KeyboardRig::start().await;
    rig.bus.enable_keyboard_focus_events();
    set_editor_view(&rig, "Qt", EditorContainer::Panel);
    rig.focus_reading(|| KeyboardFocus::EditorAndContainer);
    assert_active_keyboard_refusal(&rig, "focus_unreadable").await;
    assert_eq!(rig.bus.focus_registration_attempts(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_same_process_qt_gtk_window_union() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.bus.enable_keyboard_focus_events();
    set_editor_view(&rig, "Qt", EditorContainer::Panel);
    let gtk = Arc::new(rig.bus.app("Keyboard Fixture").await);
    gtk.effects.empty_root.store(true, AtomicOrdering::SeqCst);
    let rect = client_extents(&rig.listener, rig.desk.target);
    *rig.app.effects.pointer_window.lock().unwrap() = Some(rect);
    rig.focus_reading(|| KeyboardFocus::Kate);
    queue_keyboard_events(
        &rig,
        &[KeyboardEvent::WindowActivated, KeyboardEvent::EditorFocused],
    );
    let reply = rig.type_text("a").await;
    assert_eq!(reply["outcome"], "delivery_unconfirmed", "{reply}");
    let code = u32::from(rig.code(b'a'.into()));
    assert_eq!(rig.xtest_keys(), [(code, true), (code, false)]);
    rig.desk.key_events();

    queue_keyboard_events(&rig, &[KeyboardEvent::EditorFocused]);
    let runtime = tokio::runtime::Handle::current();
    let other = gtk.clone();
    *rig.app
        .effects
        .keyboard_entry_before_extents_reply
        .lock()
        .unwrap() = Some(Box::new(move || {
        runtime.block_on(other.emit_keyboard_event(KeyboardEvent::EditorFocused));
    }));
    assert!(rig.dispatch_active().await.is_err());
    assert!(rig.xtest_keys().is_empty());

    queue_keyboard_events(&rig, &[KeyboardEvent::EditorFocused]);
    let (_, seat) = rig.live_seat().await;
    let runtime = tokio::runtime::Handle::current();
    let other = gtk.clone();
    cerebellum_linux::x11::fixture::keyboard::after_next_server_grab(&seat.connection, move || {
        runtime.block_on(other.emit_keyboard_event(KeyboardEvent::EditorNameChanged));
    });
    assert_active_keyboard_refusal(&rig, "focus_changed").await;

    gtk.effects.empty_root.store(false, AtomicOrdering::SeqCst);
    gtk.effects.file_chooser.store(true, AtomicOrdering::SeqCst);
    *gtk.effects.pointer_window.lock().unwrap() = Some(rect);
    *gtk.effects.keyboard_entry_extents.lock().unwrap() = Some(rect);
    *gtk.effects.keyboard_focus.lock().unwrap() = Some(Box::new(|| KeyboardFocus::Entry));
    assert!(
        rig.dispatch_active().await.is_err(),
        "two peers match the same XID"
    );
    assert!(rig.xtest_keys().is_empty());

    *rig.app.effects.pointer_window.lock().unwrap() = Some((rect.0 + 1, rect.1, rect.2, rect.3));
    assert_eq!(
        rig.dispatch_active().await.unwrap().delivery_posts_returned,
        2
    );
    assert_eq!(rig.xtest_keys(), [(code, true), (code, false)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_qt_anchor_types_into_the_focused_editor() {
    // Collection's FOCUSED matches can include Qt widgets that cannot receive typing.
    let rig = KeyboardRig::start_fixture(None, true).await;
    set_editor_view(&rig, "Qt", EditorContainer::Panel);
    rig.bus.enable_keyboard_focus_events();
    rig.focus_reading(|| KeyboardFocus::Kate);
    queue_keyboard_events(&rig, &[KeyboardEvent::EditorFocused]);
    let dispatch = rig.dispatch_active().await.unwrap();
    let code = u32::from(rig.code(b'a'.into()));
    assert_eq!(dispatch.delivery_posts_returned, 2);
    assert_eq!(rig.xtest_keys(), [(code, true), (code, false)]);
    rig.background_focus(KeyboardFocus::Kate).await;
    queue_keyboard_events(
        &rig,
        &[KeyboardEvent::WindowActivated, KeyboardEvent::EditorFocused],
    );
    let stack = rig.desk.stack();
    let reply = rig.type_text("a").await;
    assert_eq!(reply["outcome"], "delivery_unconfirmed", "{reply}");
    assert_eq!(rig.xtest_keys(), [(code, true), (code, false)]);
    assert_keyboard_restore(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_qt_anchor_refuses_stale_or_ambiguous_focus() {
    use KeyboardEvent::{EditorFocused, TreeFocused, WindowActivated};
    for (focus, events) in [
        (
            KeyboardFocus::Kate,
            &[WindowActivated, EditorFocused, TreeFocused][..],
        ),
        (
            KeyboardFocus::KateWithEditableSibling,
            &[WindowActivated, EditorFocused][..],
        ),
        (
            KeyboardFocus::KateWithPasswordSibling,
            &[WindowActivated, EditorFocused][..],
        ),
        (KeyboardFocus::Kate, &[EditorFocused, WindowActivated][..]),
        (KeyboardFocus::Kate, &[EditorFocused][..]),
    ] {
        let rig = KeyboardRig::start().await;
        background_qt_editor(&rig, EditorContainer::Panel, focus).await;
        let stack = rig.desk.stack();
        queue_keyboard_events(&rig, events);
        let reply = rig.type_text("a").await;
        assert_eq!(reply["reason"], "focus_unreadable", "{reply}");
        assert_eq!(reply["posts_returned"], 0, "{reply}");
        assert!(rig.xtest_keys().is_empty());
        assert_keyboard_restore(&rig, &stack, &reply);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_qt_anchor_refuses_secure_ancestors_and_editors() {
    for (ancestor, editor_password, editor_payment) in [
        (EditorContainer::Password, false, false),
        (EditorContainer::Payment, false, false),
        (EditorContainer::Panel, true, false),
        (EditorContainer::Panel, false, true),
    ] {
        let rig = KeyboardRig::start().await;
        rig.bus.enable_keyboard_focus_events();
        set_editor_view(&rig, "Qt", ancestor);
        rig.focus_reading(|| KeyboardFocus::Entry);
        queue_keyboard_events(&rig, &[KeyboardEvent::EditorFocused]);
        rig.app
            .effects
            .keyboard_entry_password_role
            .store(editor_password, AtomicOrdering::SeqCst);
        rig.app
            .effects
            .entry_payment
            .store(editor_payment, AtomicOrdering::SeqCst);
        assert_active_keyboard_refusal(&rig, "secure_field_focused").await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_qt_anchor_rechecks_the_editor_before_grab() {
    let rig = KeyboardRig::start().await;
    background_qt_editor(&rig, EditorContainer::Panel, KeyboardFocus::Kate).await;
    queue_keyboard_events(
        &rig,
        &[KeyboardEvent::WindowActivated, KeyboardEvent::EditorFocused],
    );
    let stack = rig.desk.stack();
    let changed = Arc::new(AtomicBool::new(false));
    let changed_for_read = changed.clone();
    let desk = rig.desk.clone();
    rig.focus_reading(move || {
        if desk.active_without_x() != Some(desk.target)
            || changed_for_read.load(AtomicOrdering::SeqCst)
        {
            KeyboardFocus::None
        } else {
            KeyboardFocus::Kate
        }
    });
    rig.before_extents_reply(move || {
        changed.store(true, AtomicOrdering::SeqCst);
    });
    let reply = rig.type_text("a").await;
    assert_eq!(reply["reason"], "focus_unreadable", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert!(rig.xtest_keys().is_empty());
    assert_eq!(rig.bus.focus_registration_attempts(), 1);
    assert_keyboard_restore(&rig, &stack, &reply);
}

async fn assert_qt_walk_refusal(change: KeyboardWalkChange, reason: &str) {
    let rig = KeyboardRig::start().await;
    background_qt_editor(&rig, EditorContainer::Panel, KeyboardFocus::Kate).await;
    queue_keyboard_events(
        &rig,
        &[KeyboardEvent::WindowActivated, KeyboardEvent::EditorFocused],
    );
    let stack = rig.desk.stack();
    let effects = rig.app.effects.clone();
    rig.before_extents_reply(move || {
        // The initial snapshot is complete. Change the field when the fresh
        // uniqueness scan asks for the editor's children.
        *effects.keyboard_entry_during_walk.lock().unwrap() = Some(change);
    });
    let reply = rig.type_text("a").await;
    assert_eq!(reply["reason"], reason, "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert!(rig.xtest_keys().is_empty());
    assert!(rig.desk.key_events().is_empty());
    assert_keyboard_restore(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_qt_walk_classifies_a_silent_payment_change_after_uniqueness() {
    assert_qt_walk_refusal(
        KeyboardWalkChange::AddPaymentAttribute,
        "secure_field_focused",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_qt_walk_drains_an_announced_state_change_before_classification() {
    // The accessible's state reply stays unchanged. Only the deliberately
    // early announcement can stop this otherwise admissible key.
    assert_qt_walk_refusal(
        KeyboardWalkChange::Announce(KeyboardEvent::EditorDefunct),
        "focus_changed",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_qt_anchor_refuses_a_new_focus_event_under_grab() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    background_qt_editor(&rig, EditorContainer::Panel, KeyboardFocus::Kate).await;
    queue_keyboard_events(
        &rig,
        &[KeyboardEvent::WindowActivated, KeyboardEvent::EditorFocused],
    );
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    rig.announce_after_grab(&seat, KeyboardEvent::EditorUnfocused, || {});
    let reply = rig.type_text("a").await;
    assert_eq!(reply["reason"], "focus_changed", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert!(rig.xtest_keys().is_empty());
    assert_keyboard_restore(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_gtk_still_requires_exactly_one_focused_accessible() {
    let rig = KeyboardRig::start().await;
    set_editor_view(&rig, "gtk", EditorContainer::Panel);
    rig.focus_reading(|| KeyboardFocus::EditorAndContainer);
    assert_active_keyboard_refusal(&rig, "focus_unreadable").await;
    rig.focus_reading(|| KeyboardFocus::Entry);
    assert_eq!(
        rig.dispatch_active().await.unwrap().delivery_posts_returned,
        2
    );
    assert_eq!(rig.bus.focus_registration_attempts(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_exact_focus_refuses_sibling_before_accessibility_read() {
    let desk = Arc::new(std::sync::OnceLock::<Arc<Desk>>::new());
    let redirected = Arc::new(AtomicBool::new(false));
    let checkpoint = {
        let desk = desk.clone();
        let redirected = redirected.clone();
        move |_, at| {
            if at == KeyboardCheckpoint::BeforeKey {
                let desk = desk.get().unwrap();
                desk.focus_child(desk.previous);
                redirected.store(true, AtomicOrdering::SeqCst);
            }
        }
    };
    let rig = KeyboardRig::start_with(Some(Arc::new(checkpoint))).await;
    assert!(desk.set(rig.desk.clone()).is_ok());
    assert_eq!(
        rig.listener.owner_pid(rig.desk.previous).unwrap(),
        Some(std::process::id())
    );
    let late_reads = Arc::new(AtomicUsize::new(0));
    let reads = late_reads.clone();
    rig.focus_reading(move || {
        if redirected.load(AtomicOrdering::SeqCst) {
            reads.fetch_add(1, AtomicOrdering::SeqCst);
        }
        KeyboardFocus::Entry
    });
    assert_active_keyboard_refusal(&rig, "focus_changed").await;
    assert_eq!(rig.desk.active(), Some(rig.desk.target));
    assert_eq!(rig.listener.input_focus().unwrap(), Some(rig.desk.previous));
    assert_eq!(late_reads.load(AtomicOrdering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_exact_focus_refuses_a_move_while_reading_accessibility() {
    let armed = Arc::new(AtomicBool::new(false));
    let checkpoint = {
        let armed = armed.clone();
        move |_, at| {
            if at == KeyboardCheckpoint::BeforeKey {
                armed.store(true, AtomicOrdering::SeqCst);
            }
        }
    };
    let rig = KeyboardRig::start_with(Some(Arc::new(checkpoint))).await;
    let desk = rig.desk.clone();
    let moved = AtomicBool::new(false);
    rig.focus_reading(move || {
        if armed.load(AtomicOrdering::SeqCst) {
            if !moved.swap(true, AtomicOrdering::SeqCst) {
                desk.focus_child(desk.previous);
            }
            KeyboardFocus::Password
        } else {
            KeyboardFocus::Entry
        }
    });
    assert_active_keyboard_refusal(&rig, "focus_changed").await;
    assert_eq!(rig.desk.active(), Some(rig.desk.target));
    assert_eq!(rig.listener.input_focus().unwrap(), Some(rig.desk.previous));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_focus_history_refuses_away_and_back_during_classification() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    let desk = rig.desk.clone();
    let moved = AtomicBool::new(false);
    rig.focus_reading(move || {
        if !moved.swap(true, AtomicOrdering::SeqCst) {
            // Change only core focus; _NET_ACTIVE_WINDOW stays on the target.
            desk.focus_child(desk.previous);
            desk.focus_child(desk.target);
        }
        KeyboardFocus::Entry
    });
    assert_active_keyboard_refusal(&rig, "focus_changed").await;
    assert_eq!(rig.listener.input_focus().unwrap(), Some(rig.desk.target));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_history_refuses_active_property_changes_without_core_focus_change() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    let desk = rig.desk.clone();
    let moved = AtomicBool::new(false);
    rig.focus_reading(move || {
        if !moved.swap(true, AtomicOrdering::SeqCst) {
            desk.publish_active_only(desk.previous);
            desk.publish_active_only(desk.target);
        }
        KeyboardFocus::Entry
    });
    assert_active_keyboard_refusal(&rig, "focus_changed").await;
    assert_eq!(rig.listener.input_focus().unwrap(), Some(rig.desk.target));
    assert_eq!(rig.desk.active(), Some(rig.desk.target));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_grab_refuses_focus_move_after_last_pre_grab_check() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    let (_, seat) = rig.live_seat().await;
    let desk = rig.desk.clone();
    cerebellum_linux::x11::fixture::keyboard::before_next_server_grab(
        &seat.connection,
        move || {
            desk.focus_child(desk.previous);
        },
    );
    assert_active_keyboard_refusal(&rig, "focus_changed").await;
    assert_eq!(rig.listener.input_focus().unwrap(), Some(rig.desk.previous));
    assert!(seat.is_live(), "policy refusal must confirm the ungrab");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_grab_refuses_window_geometry_changed_since_extents() {
    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    let desk = rig.desk.clone();
    let target = desk.target;
    let old = client_extents(&rig.listener, target);
    let local = rig.listener.facts(target).unwrap().rect;
    cerebellum_linux::x11::fixture::keyboard::before_next_server_grab(
        &seat.connection,
        move || {
            // A one-pixel move still passes extents containment's rounding slop.
            desk.place_window(target, local.x + 1, local.y);
        },
    );
    assert_active_keyboard_refusal(&rig, "focus_unreadable").await;
    assert_eq!(
        client_extents(&rig.listener, target),
        (old.0 + 1, old.1, old.2, old.3)
    );
    assert!(seat.is_live(), "policy refusal must confirm the ungrab");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_second_grab_requires_the_original_window_geometry() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.bus.enable_keyboard_focus_events();
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    let desk = rig.desk.clone();
    let target = desk.target;
    let local = rig.listener.facts(target).unwrap().rect;
    cerebellum_linux::x11::fixture::keyboard::after_next_server_ungrab(
        &seat.connection,
        move || {
            // The second unit must reject the new geometry, even though its
            // position still contains the original extents with rounding slop.
            desk.place_window(target, local.x + 1, local.y);
        },
    );
    let reply = rig.type_text("ab").await;
    assert_eq!(reply["reason"], "focus_unreadable", "{reply}");
    assert_first_tap_only(&rig, &stack, &reply);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_grab_refuses_same_window_password_switch_and_restores() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    let switched = Arc::new(AtomicBool::new(false));
    let changed = switched.clone();
    rig.focus_reading(move || {
        if changed.load(AtomicOrdering::Acquire) {
            KeyboardFocus::Password
        } else {
            KeyboardFocus::Entry
        }
    });
    rig.announce_after_grab(&seat, KeyboardEvent::EditorUnfocused, move || {
        switched.store(true, AtomicOrdering::Release);
    });
    let reply = rig.type_text("a").await;
    assert_eq!(reply["reason"], "focus_changed", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert!(rig.xtest_keys().is_empty());
    assert!(rig.desk.key_events().is_empty());
    assert_keyboard_restore(&rig, &stack, &reply);
    seat.connection.check().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_stalled_atspi_revalidation_never_grabs_or_posts() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    let (_, seat) = rig.live_seat().await;
    let acquired = Arc::new(std::sync::OnceLock::new());
    let stalled = acquired.clone();
    rig.focus_reading(move || {
        if stalled.get().is_some() {
            KeyboardFocus::Slow
        } else {
            KeyboardFocus::Entry
        }
    });
    rig.before_extents_reply(move || {
        acquired.set(std::time::Instant::now()).unwrap();
    });
    cerebellum_linux::x11::fixture::keyboard::before_next_server_grab(&seat.connection, || {
        panic!("a stalled floor must not grab X");
    });
    let dispatch = rig.dispatch_active().await;
    rig.listener.reopen_proven().unwrap().check().unwrap();
    rig.listener.check().unwrap();
    assert!(
        matches!(dispatch, Err(DriverError::SyntheticDispatchFailed(ref failed))
        if failed.posts_returned == 0 && matches!(&failed.refusal,
            ProcessEventRefusal::WindowServerUnreadable { reason } if reason == "focus_unreadable")),
        "{dispatch:?}"
    );
    assert!(rig.xtest_keys().is_empty());
    seat.connection.check().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_grab_panic_disconnects_and_releases_the_server() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    let (_, seat) = rig.live_seat().await;
    cerebellum_linux::x11::fixture::keyboard::after_next_server_grab(&seat.connection, || {
        panic!("fixture panics under the server grab");
    });
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _grab = seat.connection.grab_keyboard_server().unwrap();
    }));
    assert!(unwound.is_err());
    assert!(!seat.is_live());
    rig.listener.reopen_proven().unwrap().check().unwrap();
    rig.listener.check().unwrap();
    assert!(rig.xtest_keys().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_policy_refusal_with_unconfirmed_ungrab_disconnects() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    let (_, seat) = rig.live_seat().await;
    let changed = Arc::new(AtomicBool::new(false));
    let switched = changed.clone();
    rig.focus_reading(move || {
        if switched.load(AtomicOrdering::Acquire) {
            KeyboardFocus::Password
        } else {
            KeyboardFocus::Entry
        }
    });
    rig.announce_after_grab(&seat, KeyboardEvent::EditorUnfocused, move || {
        changed.store(true, AtomicOrdering::Release);
    });
    cerebellum_linux::x11::fixture::keyboard::fail_next_ungrab_sync(&seat.connection);
    assert_active_keyboard_refusal(&rig, "observer_unavailable").await;
    assert!(!seat.is_live());
    rig.listener.reopen_proven().unwrap().check().unwrap();
    rig.listener.check().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_stalled_read_restores_only_if_ungrab_is_confirmed() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    let password = Arc::new(AtomicBool::new(false));
    let switched = password.clone();
    rig.focus_reading(move || {
        if switched.load(AtomicOrdering::Acquire) {
            KeyboardFocus::Password
        } else {
            KeyboardFocus::Entry
        }
    });
    for confirmed in [true, false] {
        password.store(false, AtomicOrdering::Release);
        let switched = password.clone();
        let grabbed_seat = seat.clone();
        rig.announce_after_grab(&seat, KeyboardEvent::EditorUnfocused, move || {
            cerebellum_linux::x11::fixture::keyboard::expire_read_wait_in_grab(
                &grabbed_seat.connection,
            );
            switched.store(true, AtomicOrdering::Release);
        });
        if !confirmed {
            cerebellum_linux::x11::fixture::keyboard::fail_next_ungrab_sync(&seat.connection);
        }

        let reply = rig.type_text("a").await;
        rig.listener.reopen_proven().unwrap().check().unwrap();
        assert_eq!(reply["posts_returned"], 0, "{reply}");
        assert!(rig.xtest_keys().is_empty());
        assert!(rig.desk.key_events().is_empty());
        rig.listener.check().unwrap();
        assert_eq!(seat.is_live(), confirmed);
        if confirmed {
            assert_eq!(reply["reason"], "focus_changed", "{reply}");
            assert_keyboard_restore(&rig, &stack, &reply);
        } else {
            assert_eq!(reply["outcome"], "restore_failed", "{reply}");
            assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
            assert!(reply["bundle_identity"].is_string(), "{reply}");
            assert_eq!(rig.desk.active(), Some(rig.desk.target));
            assert_eq!(
                rig.desk.requests(),
                [rig.desk.target, rig.desk.previous, rig.desk.target]
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_fatal_observer_read_after_ungrab_is_observation_only() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let (_, seat) = rig.live_seat().await;
    let password = Arc::new(AtomicBool::new(false));
    let switched = password.clone();
    rig.focus_reading(move || {
        if switched.load(AtomicOrdering::Acquire) {
            KeyboardFocus::Password
        } else {
            KeyboardFocus::Entry
        }
    });
    rig.announce_after_grab(&seat, KeyboardEvent::EditorUnfocused, move || {
        password.store(true, AtomicOrdering::Release);
    });
    let killed = seat.clone();
    let peer = rig.listener.reopen_proven().unwrap();
    cerebellum_linux::x11::fixture::keyboard::after_next_server_ungrab(
        &seat.connection,
        move || {
            cerebellum_linux::x11::fixture::keyboard::disconnect_observer(
                &killed.connection,
                &peer,
            );
        },
    );

    let reply = rig.type_text("a").await;
    assert_eq!(reply["outcome"], "restore_failed", "{reply}");
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert!(reply["bundle_identity"].is_string(), "{reply}");
    assert!(seat.connection.is_disconnected());
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert!(rig.xtest_keys().is_empty());
    assert!(rig.desk.key_events().is_empty());
    assert_eq!(rig.desk.active(), Some(rig.desk.target));
    assert_eq!(rig.desk.requests(), [rig.desk.target]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_cancel_after_down_still_releases_on_the_retained_wire() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    let (_, seat) = rig.live_seat().await;
    let cancelled = Arc::new(AtomicBool::new(false));
    let stop = cancelled.clone();
    cerebellum_linux::x11::fixture::keyboard::after_next_key_post(&seat.connection, move || {
        stop.store(true, AtomicOrdering::Release);
    });
    let dispatch = rig
        .dispatch_active_text("ab", move || cancelled.load(AtomicOrdering::Acquire))
        .await;
    rig.listener.reopen_proven().unwrap().check().unwrap();
    assert!(
        matches!(dispatch, Err(DriverError::SyntheticDispatchFailed(ref failed))
        if failed.posts_returned == 2 && matches!(failed.refusal, ProcessEventRefusal::Cancelled)),
        "{dispatch:?}"
    );
    let a = u32::from(rig.code(b'a'.into()));
    assert_eq!(rig.xtest_keys(), [(a, true), (a, false)]);
    seat.connection.check().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_cutoff_after_down_still_releases_on_the_retained_wire() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    let grabbed = Arc::new(std::sync::OnceLock::new());
    let start = grabbed.clone();
    cerebellum_linux::x11::fixture::keyboard::after_next_server_grab(&seat.connection, move || {
        start.set(std::time::Instant::now()).unwrap();
    });
    let released = Arc::new(std::sync::OnceLock::new());
    let end = released.clone();
    cerebellum_linux::x11::fixture::keyboard::after_next_server_ungrab(
        &seat.connection,
        move || {
            end.set(std::time::Instant::now()).unwrap();
        },
    );
    let missed = restore_deadline_missed(&seat);
    cerebellum_linux::x11::fixture::keyboard::after_next_key_post(&seat.connection, || {
        // Stall the first returned down past the input cutoff, but not the
        // separate deadline for confirming an already-admitted release.
        wait_into_typing_restore_reserve();
    });
    let reply = rig.type_text("ab").await;
    assert_eq!(reply["posts_returned"], 2, "{reply}");
    let a = u32::from(rig.code(b'a'.into()));
    assert_eq!(rig.xtest_keys(), [(a, true), (a, false)]);
    let hold = released
        .get()
        .unwrap()
        .duration_since(*grabbed.get().unwrap());
    assert!(
        hold < Duration::from_millis(crate::budgets::X11_TYPING_FRONTING_BRACKET_MS),
        "grab held for {hold:?}"
    );
    assert_cutoff_restore(&rig, &stack, &reply, &missed, &seat);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_cutoff_reached_after_admission_withholds_the_down() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    let missed = restore_deadline_missed(&seat);
    cerebellum_linux::x11::fixture::keyboard::before_next_key_post(&seat.connection, || {
        // The down was admitted before the input cutoff; a delay while it
        // waits for the observer carries it past the cutoff before sending.
        wait_into_typing_restore_reserve();
    });
    let reply = rig.type_text("a").await;
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert!(rig.xtest_keys().is_empty(), "XTEST posted a key: {reply}");
    assert!(rig.desk.key_events().is_empty());
    assert_cutoff_restore(&rig, &stack, &reply, &missed, &seat);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_does_not_grab_when_next_tap_cannot_fit() {
    let cutoff = Arc::new(std::sync::OnceLock::new());
    let deadline = cutoff.clone();
    let rig = KeyboardRig::start_fixture(
        Some(Arc::new(move |_, checkpoint| {
            if matches!(checkpoint, KeyboardCheckpoint::BeforeKey) {
                let end = x11::current_deadline().unwrap();
                deadline.set(end).unwrap();
            }
        })),
        true,
    )
    .await;
    rig.bus.enable_keyboard_focus_events();
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    let grabbed = Arc::new(AtomicBool::new(false));
    let second = grabbed.clone();
    let next_seat = seat.clone();
    cerebellum_linux::x11::fixture::keyboard::after_next_server_ungrab(
        &seat.connection,
        move || {
            // Come back from the confirmed ungrab with less than the normal
            // later-tap estimate left, before the next admission check.
            wait_to(*cutoff.get().unwrap() - Duration::from_millis(9));
            cerebellum_linux::x11::fixture::keyboard::before_next_server_grab(
                &next_seat.connection,
                move || {
                    second.store(true, AtomicOrdering::SeqCst);
                },
            );
        },
    );

    let reply = rig.type_text("ab").await;
    assert!(!grabbed.load(AtomicOrdering::SeqCst), "{reply}");
    assert_eq!(reply["outcome"], "fronting_bound_exceeded", "{reply}");
    assert_first_tap_only(&rig, &stack, &reply);
}

fn wait_to(end: std::time::Instant) {
    let remaining = end.saturating_duration_since(std::time::Instant::now());
    std::thread::sleep(remaining.saturating_sub(Duration::from_millis(1)));
    while std::time::Instant::now() < end {
        std::hint::spin_loop();
    }
}

/// Stall a post of a one-second typing front until just past its input
/// cutoff, which is the restore reserve before the restore-request deadline.
/// Waiting only 1 ms past the cutoff leaves the bracket nearly the whole
/// reserve to release its keys and request the restore.
fn wait_into_typing_restore_reserve() {
    let request_end = x11::current_deadline().expect("an admitted key has a cleanup deadline");
    let reserve = Duration::from_millis(crate::budgets::RESTORE_PREPARATION_RESERVE_MS);
    wait_to(request_end - reserve + Duration::from_millis(1));
    RESERVE_STALL_RAN.store(true, AtomicOrdering::SeqCst);
}

/// Each fixture test runs in its own process, so this records whether that
/// test's stall ran.
static RESERVE_STALL_RAN: AtomicBool = AtomicBool::new(false);

/// Set when the synchronous return request fails at or after its deadline.
fn restore_deadline_missed(seat: &Seat) -> Arc<AtomicBool> {
    let missed = Arc::new(AtomicBool::new(false));
    let flag = missed.clone();
    restore_fixture::at(seat, Checkpoint::RestoreMissedDeadline, move |_| {
        flag.store(true, AtomicOrdering::SeqCst);
    });
    missed
}

/// Check the restore after a front whose post stalled into the restore
/// reserve, and that the input observer survived it. The bracket must
/// request the previous window by the deadline on the real clock. When the
/// scheduler delays the bracket's own work past that deadline, the request
/// fails and is reported as a failed restore, with the previous window never
/// asked for. Any other failed restore is a defect.
fn assert_cutoff_restore(
    rig: &KeyboardRig,
    stack: &[u32],
    reply: &Value,
    missed: &AtomicBool,
    seat: &Seat,
) {
    assert!(
        RESERVE_STALL_RAN.load(AtomicOrdering::SeqCst),
        "the stall never ran: {reply}"
    );
    assert!(seat.is_live(), "{reply}");
    seat.connection.check().unwrap();
    if reply["fronting"]["restore"] == "restored" {
        assert!(!missed.load(AtomicOrdering::SeqCst), "{reply}");
        assert_eq!(reply["outcome"], "fronting_bound_exceeded", "{reply}");
        assert_keyboard_restore(rig, stack, reply);
        return;
    }
    assert!(
        missed.load(AtomicOrdering::SeqCst),
        "restore failed without missing its request deadline: {reply}"
    );
    assert_eq!(reply["fronting"]["restore"], "failed", "{reply}");
    assert_eq!(reply["outcome"], "restore_failed", "{reply}");
    assert_eq!(reply["reason"], "fronting_bound_exceeded", "{reply}");
    assert_eq!(reply["fronting"]["fronted"], true, "{reply}");
    assert_eq!(rig.desk.requests(), [rig.desk.target], "{reply}");
    assert_eq!(rig.desk.active(), Some(rig.desk.target), "{reply}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_cutoff_during_keyboard_state_request_keeps_observer_and_restores() {
    let cutoff = Arc::new(std::sync::OnceLock::new());
    let deadline = cutoff.clone();
    let expected = cutoff.clone();
    let rig = KeyboardRig::start_fixture(
        Some(Arc::new(move |_, checkpoint| {
            if matches!(checkpoint, KeyboardCheckpoint::BeforeKey) {
                deadline.set(x11::current_deadline().unwrap()).unwrap();
            }
        })),
        true,
    )
    .await;
    rig.bus.enable_keyboard_focus_events();
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    // Wait only once admission and the pre-grab proofs have passed, right
    // before the grab takes its deadline. Less than the 75 ms grab cap is
    // left, so the grab's deadline is the input cutoff, and only reads on
    // the grabbed wire remain before the keyboard-state request.
    let gate = cutoff.clone();
    let held = Arc::new(AtomicBool::new(false));
    let hold = held.clone();
    restore_fixture::at(&seat, Checkpoint::BeforeKeyboardGrab, move |_| {
        wait_to(*gate.get().unwrap() - Duration::from_millis(70));
        hold.store(true, AtomicOrdering::SeqCst);
    });
    let reached = Arc::new(std::sync::Mutex::new(None));
    let refused = Arc::new(std::sync::OnceLock::new());
    let refusal = refused.clone();
    restore_fixture::at(&seat, Checkpoint::InputCutoff, move |_| {
        refusal.set(Instant::now()).unwrap();
    });
    let state_request = reached.clone();
    let grabbed_seat = seat.clone();
    cerebellum_linux::x11::fixture::keyboard::after_next_server_grab(&seat.connection, move || {
        cerebellum_linux::x11::fixture::keyboard::before_next_keyboard_state_request(
            &grabbed_seat.connection,
            move || {
                let end = *cutoff.get().unwrap();
                let started = Instant::now();
                *state_request.lock().unwrap() = Some((started, x11::current_deadline()));
                // Reach the cutoff before the request is sent: X answers a
                // request on the grabbed wire at once, so the fixture cannot
                // hold a reply past the cutoff; the request is refused.
                wait_to(end);
            },
        );
    });

    let reply = rig.type_text("a").await;
    assert!(held.load(AtomicOrdering::SeqCst), "{reply}");
    let end = *expected.get().unwrap();
    let (started, request_deadline) = reached
        .lock()
        .unwrap()
        .unwrap_or_else(|| panic!("the keyboard-state request was never reached: {reply}"));
    // The request began before the cutoff, under the cutoff deadline rather
    // than the 75 ms grab cap, and the cutoff then ended the tap.
    assert!(started < end, "{reply}");
    assert_eq!(request_deadline, Some(end), "{reply}");
    let refused_at = *refused
        .get()
        .unwrap_or_else(|| panic!("the tap must end at the input cutoff: {reply}"));
    assert!(refused_at >= end, "{reply}");
    assert_eq!(reply["outcome"], "fronting_bound_exceeded", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert!(rig.xtest_keys().is_empty());
    assert!(rig.desk.key_events().is_empty());
    assert_keyboard_restore(&rig, &stack, &reply);
    assert!(seat.is_live());
    seat.connection.check().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_later_unit_past_cutoff_releases_then_restores() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    rig.bus.enable_keyboard_focus_events();
    rig.background_focus(KeyboardFocus::Entry).await;
    let stack = rig.desk.stack();
    let (_, seat) = rig.live_seat().await;
    let next = seat.clone();
    let missed = restore_deadline_missed(&seat);
    cerebellum_linux::x11::fixture::keyboard::after_next_server_ungrab(
        &seat.connection,
        move || {
            cerebellum_linux::x11::fixture::keyboard::after_next_key_post(&next.connection, || {
                // The second down was already admitted. Only its paired release
                // may still post once the bracket's input deadline passes.
                wait_into_typing_restore_reserve();
            });
        },
    );
    let reply = rig.type_text("abc").await;
    assert_eq!(reply["posts_returned"], 4, "{reply}");
    let a = u32::from(rig.code(b'a'.into()));
    let b = u32::from(rig.code(b'b'.into()));
    assert_eq!(
        rig.xtest_keys(),
        [(a, true), (a, false), (b, true), (b, false)]
    );
    assert_cutoff_restore(&rig, &stack, &reply, &missed, &seat);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_session_switch_after_down_does_not_redirect_releases() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    let (serial, seat) = rig.live_seat().await;
    let session = rig.session().clone();
    cerebellum_linux::x11::fixture::keyboard::after_next_key_post(&seat.connection, move || {
        session
            .keyboard_epoch
            .store(serial + 1, AtomicOrdering::Release);
    });
    let dispatch = rig.dispatch_active_text("ab", || false).await;
    assert!(
        matches!(dispatch, Err(DriverError::SyntheticDispatchFailed(ref failed))
        if failed.posts_returned == 2 && matches!(&failed.refusal,
            ProcessEventRefusal::WindowServerUnreadable { reason } if reason == "stale_reference")),
        "{dispatch:?}"
    );
    let a = u32::from(rig.code(b'a'.into()));
    assert_eq!(rig.xtest_keys(), [(a, true), (a, false)]);
    seat.connection.check().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_grab_finishes_a_balanced_chord_before_the_next_unit() {
    let rig = KeyboardRig::start_fixture(None, true).await;
    let (_, seat) = rig.live_seat().await;
    let checked = Arc::new(AtomicBool::new(false));
    let check = checked.clone();
    let for_first_grab = seat.clone();
    let shift_key = usize::from(rig.code(0xffe1));
    cerebellum_linux::x11::fixture::keyboard::after_next_server_grab(&seat.connection, move || {
        let for_second_grab = for_first_grab.clone();
        cerebellum_linux::x11::fixture::keyboard::after_next_server_grab(
            &for_first_grab.connection,
            move || {
                let mut held = [0; 32];
                held[shift_key / 8] = 1 << (shift_key % 8);
                assert_eq!(for_second_grab.connection.keymap_pressed().unwrap(), held);
                let for_next_unit = for_second_grab.clone();
                cerebellum_linux::x11::fixture::keyboard::after_next_server_grab(
                    &for_second_grab.connection,
                    move || {
                        assert_eq!(for_next_unit.connection.keymap_pressed().unwrap(), [0; 32]);
                        check.store(true, AtomicOrdering::Release);
                    },
                );
            },
        );
    });
    let shift = u32::from(rig.code(0xffe1));
    let a = u32::from(rig.code(b'a'.into()));
    let b = u32::from(rig.code(b'b'.into()));
    let dispatch = rig.dispatch_active_text("Ab", || false).await.unwrap();
    assert_eq!(dispatch.delivery_posts_returned, 6);
    assert_eq!(
        rig.xtest_keys(),
        [
            (shift, true),
            (a, true),
            (a, false),
            (shift, false),
            (b, true),
            (b, false)
        ]
    );
    assert_eq!(rig.listener.keymap_pressed().unwrap(), [0; 32]);
    assert!(
        checked.load(AtomicOrdering::Acquire),
        "the next unit acquired a separate grab"
    );
}

async fn assert_active_keyboard_refusal(rig: &KeyboardRig, reason: &str) {
    let error = rig
        .dispatch_active()
        .await
        .expect_err("nothing may be posted");
    let DriverError::SyntheticDispatchFailed(failed) = error else {
        panic!("expected a keyboard dispatch refusal, got {error:?}");
    };
    assert!(
        matches!(failed.refusal, ProcessEventRefusal::WindowServerUnreadable { reason: ref observed } if observed == reason),
        "{failed:?}"
    );
    assert_eq!(failed.posts_returned, 0);
    assert!(rig.xtest_keys().is_empty());
    assert!(rig.desk.key_events().is_empty());
    assert!(rig.desk.requests().is_empty());
}

async fn assert_background_focus_refused(focus: KeyboardFocus, reason: &str) {
    let rig = KeyboardRig::start().await;
    rig.background_focus(focus).await;
    let stack = rig.desk.stack();
    let reply = wire(
        &rig.wire,
        "keys",
        json!({"target":"Keyboard Fixture", "keys":["a"]}),
    )
    .await;
    assert_eq!(reply["outcome"], "secure_field_refused", "{reply}");
    assert_eq!(reply["reason"], reason, "{reply}");
    assert_eq!(reply["effect_status"], "not_dispatched", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert!(rig.xtest_keys().is_empty());
    assert!(rig.desk.key_events().is_empty());
    assert_keyboard_restore(&rig, &stack, &reply);
}

fn assert_keyboard_restore(rig: &KeyboardRig, stack: &[u32], reply: &Value) {
    assert_eq!(reply["fronting"]["restore"], "restored", "{reply}");
    assert_eq!(rig.desk.requests(), [rig.desk.target, rig.desk.previous]);
    assert_eq!(rig.desk.active(), Some(rig.desk.previous));
    assert_eq!(rig.desk.stack(), stack);
}

fn keyboard_fixture_identity(pid: u32) -> Result<VerifiedApp, IdentityRefusal> {
    let mut app = fixture_proof(pid)?;
    if pid != std::process::id() {
        app.subject = "dpkg:keyboard-peer-fixture".into();
    }
    Ok(app)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_reused_xid_is_never_reactivated_or_typed_into() {
    let rig = KeyboardRig::start().await;
    let desk = &rig.desk;
    let previous = rig.listener.window_generation(desk.previous).unwrap();
    desk.focus(Some(desk.previous));
    rig.remember().await;
    let watched = Arc::downgrade(desk);
    desk.on_next_target_front(move || {
        let desk = watched.upgrade().unwrap();
        desk.recreate(desk.previous, false);
    });
    let reply = rig.type_text("a").await;
    assert_eq!(reply["outcome"], "delivery_unconfirmed", "{reply}");
    assert_eq!(reply["fronting"]["restore"], "not_needed", "{reply}");
    assert_eq!(
        rig.listener.window_generation(desk.previous).unwrap(),
        previous
    );
    assert_eq!(
        desk.requests(),
        [desk.target],
        "never reactivate the reused XID"
    );
    assert_eq!(
        rig.xtest_keys(),
        [
            (u32::from(rig.code(b'a'.into())), true),
            (u32::from(rig.code(b'a'.into())), false)
        ]
    );
    assert!(desk.key_events().iter().all(|event| event.0 == desk.target));

    let target = rig.listener.window_generation(desk.target).unwrap();
    desk.focus(Some(desk.previous));
    rig.remember().await;
    let watched = Arc::downgrade(desk);
    desk.on_next_target_front(move || {
        let desk = watched.upgrade().unwrap();
        desk.recreate(desk.target, false);
    });
    let reply = rig.type_text("ab").await;
    assert_eq!(reply["reason"], "stale_reference", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert_eq!(rig.listener.window_generation(desk.target).unwrap(), target);
    assert_eq!(desk.requests(), [desk.target, desk.target]);
    assert!(rig.xtest_keys().is_empty());
    assert!(desk.key_events().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_observer_reconnect_resets_idle_after_an_admitted_post() {
    let rig = KeyboardRig::start().await;
    let sent = rig.type_text("a").await;
    assert_eq!(sent["outcome"], "delivery_unconfirmed", "{sent}");
    assert_eq!(rig.xtest_keys().len(), 2);
    let (old_epoch, old_seat) = rig.live_seat().await;
    cerebellum_linux::x11::fixture::keyboard::disconnect_observer(
        &old_seat.connection,
        &rig.listener,
    );
    assert!(old_seat.sample().is_err());
    assert!(!old_seat.is_live());
    let refused = rig.type_text("bc").await;
    assert_eq!(refused["outcome"], "not_idle", "{refused}");
    assert_eq!(refused["reason"], "user_idle_below_threshold", "{refused}");
    assert_eq!(refused["posts_returned"], 0);
    assert!(rig.xtest_keys().is_empty());
    assert!(rig.desk.requests().is_empty());
    let (new_epoch, new_seat) = rig.live_seat().await;
    assert_ne!(old_epoch, new_epoch);
    assert!(!Arc::ptr_eq(&old_seat, &new_seat));
    assert!(new_seat.is_live());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_cleanup_is_unknown_while_a_second_device_holds_the_key() {
    let rig = KeyboardRig::start().await;
    let reply = rig.second_device_interrupt().await;
    assert_eq!(reply["outcome"], "held_state_unknown", "{reply}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_unconfirmed_second_device_release_prevents_restore() {
    let rig = KeyboardRig::start().await;
    rig.desk.focus(Some(rig.desk.previous));
    rig.remember().await;
    let reply = rig.second_device_interrupt().await;
    assert_eq!(reply["outcome"], "restore_failed", "{reply}");
    assert_eq!(rig.desk.active(), Some(rig.desk.target));
    assert_eq!(
        rig.desk.requests(),
        [rig.desk.target],
        "no restore request while the key can still be down"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_core_active_grab_refuses_before_posts() {
    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    let desk = rig.desk.clone();
    cerebellum_linux::x11::fixture::keyboard::before_next_server_grab(
        &seat.connection,
        move || {
            desk.active_grab(true);
        },
    );
    assert_active_keyboard_refusal(&rig, "key_grabbed_elsewhere").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_core_passive_ancestor_grab_refuses_modifier_down() {
    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    let desk = rig.desk.clone();
    cerebellum_linux::x11::fixture::keyboard::before_next_server_grab(
        &seat.connection,
        move || {
            // AnyKey at zero modifiers also matches the Shift down used to type 'A'.
            desk.core_grab(desk.frame, 0, 0, true);
        },
    );
    let reply = rig.type_text("A").await;
    assert_eq!(reply["reason"], "key_grabbed_elsewhere", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert!(rig.xtest_keys().is_empty());
    assert!(rig.desk.key_events().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_xi2_grab_on_intermediate_delivery_window_refuses() {
    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    let desk = rig.desk.clone();
    let code = rig.code(b'a'.into());
    let device = rig.devices.keyboard_master;
    let middle = desk.target_child();
    let leaf = desk.nested_child(middle);
    // Focus the innermost window: a route through child windows under the
    // pointer is refused outright, but `middle` is still an intermediate
    // window between the root and the focus.
    desk.focus_child(leaf);
    cerebellum_linux::x11::fixture::keyboard::before_next_server_grab(
        &seat.connection,
        move || {
            desk.xi_grab_for(middle, device, code, 0, true);
        },
    );
    assert_active_keyboard_refusal(&rig, "key_grabbed_elsewhere").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_legacy_passive_grab_refuses_before_posts() {
    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    let code = rig.code(b'a'.into());
    let device = rig.devices.keyboard;
    let modifier = rig.desk.physical_keyboard();
    let desk = rig.desk.clone();
    cerebellum_linux::x11::fixture::keyboard::before_next_server_grab(
        &seat.connection,
        move || {
            desk.legacy_key_grab(desk.frame, code, 0, device, modifier);
        },
    );
    assert_active_keyboard_refusal(&rig, "key_grabbed_elsewhere").await;
}

async fn late_active_device_grab_refuses(legacy: bool) {
    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    let device = rig.devices.keyboard;
    let desk = rig.desk.clone();
    cerebellum_linux::x11::fixture::keyboard::before_next_server_grab(
        &seat.connection,
        move || {
            desk.active_xi_grab(device, legacy);
        },
    );
    assert_active_keyboard_refusal(&rig, "key_grabbed_elsewhere").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_xi2_active_grab_refuses_before_posts() {
    late_active_device_grab_refuses(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_late_legacy_active_grab_refuses_before_posts() {
    late_active_device_grab_refuses(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_pointer_over_foreign_child_refuses_before_posts() {
    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    let display = std::env::var("CK_X11_KEYBOARD_DISPLAY").unwrap();
    let child = PeerWindow::open(&display, Some(rig.desk.target));
    let desk = rig.desk.clone();
    let xid = child.window;
    cerebellum_linux::x11::fixture::keyboard::before_next_server_grab(
        &seat.connection,
        move || {
            desk.warp_pointer(xid);
        },
    );
    assert_active_keyboard_refusal(&rig, "focus_unreadable").await;
    assert!(child.key_events().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_focus_with_a_mapped_child_refuses_whatever_the_pointer() {
    let rig = KeyboardRig::start().await;
    // A child of the focused window from the same client: the person can
    // move the pointer into or out of it after the last route check.
    let child = rig.desk.target_child();
    for pointer in [child, rig.desk.frame] {
        rig.desk.warp_pointer(pointer);
        assert_active_keyboard_refusal(&rig, "focus_unreadable").await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_route_change_after_post_reports_unknown_and_releases() {
    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    let elsewhere = rig.desk.previous;
    cerebellum_linux::x11::fixture::keyboard::after_next_key_post_on_wire(
        &seat.connection,
        move |wire| cerebellum_linux::x11::fixture::keyboard::focus_on_wire(wire, elsewhere),
    );
    let reply = rig.type_text("ab").await;
    assert_eq!(reply["reason"], "focus_changed", "{reply}");
    assert_eq!(reply["effect_status"], "effect_indeterminate", "{reply}");
    assert_eq!(reply["posts_returned"], 1, "{reply}");
    let a = u32::from(rig.code(b'a'.into()));
    assert_eq!(rig.xtest_keys(), [(a, true), (a, false)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_later_chord_probe_refusal_releases_the_modifier() {
    let rig = KeyboardRig::start().await;
    let (_, seat) = rig.live_seat().await;
    cerebellum_linux::x11::fixture::keyboard::after_next_key_post_on_wire(
        &seat.connection,
        cerebellum_linux::x11::fixture::keyboard::fail_next_passive_keyboard_probe,
    );
    // Let the preview and Shift down succeed, then fail the current probe.
    let reply = rig.type_text("A").await;
    assert_eq!(reply["reason"], "key_grabbed_elsewhere", "{reply}");
    assert_eq!(reply["posts_returned"], 1, "{reply}");
    assert_eq!(reply["detail"]["held_state"], "released", "{reply}");
    let shift = u32::from(rig.code(0xffe1));
    assert_eq!(rig.xtest_keys(), [(shift, true), (shift, false)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_numlock_grab_modifier_subset_refuses_before_posts() {
    let rig = KeyboardRig::start().await;
    let num_lock = num_lock_mod(&rig);
    rig.desk.lock_modifiers(num_lock, true);
    assert_eq!(
        rig.listener.keyboard_state().unwrap().effective & num_lock,
        num_lock
    );
    // A non-NumLock grab does not match the derived NumLock state, but it
    // would match a server cache computed with NumLock ignored.
    rig.desk
        .core_grab(rig.desk.frame, rig.code(b'a'.into()), 0, true);
    assert_active_keyboard_refusal(&rig, "key_grabbed_elsewhere").await;
}

fn num_lock_mod(rig: &KeyboardRig) -> u8 {
    let map = rig.listener.keyboard_map_for(rig.devices.keyboard).unwrap();
    let mask = map.modmap(rig.code(0xff7f)).unwrap();
    assert_ne!(mask, 0);
    mask
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_caps_lock_does_not_change_planned_case() {
    let rig = KeyboardRig::start().await;
    rig.desk.lock_caps();
    assert_eq!(rig.listener.keyboard_state().unwrap().locked & 2, 2);
    let reply = rig.type_text("aA").await;
    assert_eq!(reply["outcome"], "delivery_unconfirmed", "{reply}");
    let a = rig.code(b'a'.into());
    let shift = rig.code(0xffe1);
    let down: Vec<_> = rig
        .desk
        .key_events()
        .into_iter()
        .filter(|e| e.2)
        .map(|e| (e.1, e.3 & 3))
        .collect();
    assert_eq!(
        down,
        [(shift, 2), (a, 3), (a, 2)],
        "Shift cancels Caps for the lowercase key only"
    );
    assert_eq!(rig.listener.keyboard_state().unwrap().locked & 2, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display"]
async fn native_x11_real_same_group_map_change_aborts_after_the_first_post() {
    let rig = KeyboardRig::start().await;
    let a = rig.code(b'a'.into());
    let b = rig.code(b'b'.into());
    let group = rig.listener.keyboard_state().unwrap().group;
    let (_, seat) = rig.live_seat().await;
    cerebellum_linux::x11::fixture::keyboard::after_next_key_post_on_wire(
        &seat.connection,
        move |wire| {
            cerebellum_linux::x11::fixture::keyboard::replace_keysym_on_wire(wire, b, b'z');
        },
    );
    let reply = rig.type_text("ab").await;
    assert_eq!(reply["outcome"], "dispatch_failed", "{reply}");
    assert_eq!(reply["reason"], "keymap_changed", "{reply}");
    assert_eq!(reply["posts_returned"], 1, "{reply}");
    assert_eq!(reply["detail"]["held_state"], "released", "{reply}");
    assert_eq!(
        rig.xtest_keys(),
        [(u32::from(a), true), (u32::from(a), false)],
        "only the original down and its paired cleanup up"
    );
    assert_eq!(rig.listener.keyboard_state().unwrap().group, group);
    assert_eq!(
        rig.listener
            .keyboard_map()
            .unwrap()
            .level(b, group, 0)
            .unwrap()
            .keysym,
        u32::from(b'z')
    );
}

const PEER_NAME: &str = "Second Keyboard Fixture";

fn peer_directory() -> std::path::PathBuf {
    let directory = std::path::PathBuf::from(
        std::env::var_os("CK_X11_KEYBOARD_PEER").expect("run the isolated keyboard fixture runner"),
    );
    assert!(directory.starts_with("/tmp"));
    directory
}

fn publish_fixture_file(path: &std::path::Path, contents: &Value) {
    let temporary = path.with_extension("writing");
    std::fs::write(&temporary, contents.to_string()).unwrap();
    std::fs::rename(temporary, path).unwrap();
}

async fn wait_for_fixture_file(path: &std::path::Path) -> Value {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match std::fs::read(path) {
                Ok(bytes) => return serde_json::from_slice(&bytes).unwrap(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    tokio::time::sleep(Duration::from_millis(2)).await
                }
                Err(error) => panic!("read fixture signal: {error}"),
            }
        }
    })
    .await
    .expect("timed out waiting for the other fixture process")
}

#[tokio::test]
#[ignore = "helper: helper executable launched only by the private keyboard fixture runner"]
async fn x11_keyboard_peer_fixture() {
    let directory = peer_directory();
    let request = wait_for_fixture_file(&directory.join("request")).await;
    let parent = request["parent"]
        .as_u64()
        .map(|id| u32::try_from(id).unwrap());
    let display = std::env::var("CK_X11_KEYBOARD_DISPLAY").unwrap();
    let window = cerebellum_linux::x11::fixture::keyboard::PeerWindow::open(&display, parent);
    let application = if let Some(address) = request["bus"].as_str() {
        let name = request["name"].as_str().unwrap_or(PEER_NAME);
        Some(cerebellum_linux::atspi::fixture::connect_application(address, name).await)
    } else {
        None
    };
    let peer = application
        .as_ref()
        .map(|(connection, _)| connection.unique_name().unwrap().as_str());
    publish_fixture_file(
        &directory.join("ready"),
        &json!({"window": window.window, "pid": std::process::id(), "peer": peer}),
    );
    wait_for_fixture_file(&directory.join("finish")).await;
    publish_fixture_file(&directory.join("keys"), &json!(window.key_events()));
}

async fn start_peer(rig: &KeyboardRig, parent: Option<u32>) -> (u32, u32) {
    start_peer_named(rig, parent, PEER_NAME).await
}

async fn start_peer_named(rig: &KeyboardRig, parent: Option<u32>, name: &str) -> (u32, u32) {
    let directory = peer_directory();
    let bus = parent
        .is_none()
        .then_some(rig.bus.selected.address.as_str());
    publish_fixture_file(
        &directory.join("request"),
        &json!({"parent": parent, "bus": bus, "name": name}),
    );
    let ready = wait_for_fixture_file(&directory.join("ready")).await;
    let window = u32::try_from(ready["window"].as_u64().unwrap()).unwrap();
    let pid = u32::try_from(ready["pid"].as_u64().unwrap()).unwrap();
    assert_ne!(pid, std::process::id());
    assert_eq!(rig.listener.owner_pid(window).unwrap(), Some(pid));
    if bus.is_some() {
        rig.bus.register_peer(ready["peer"].as_str().unwrap());
        rig.desk.adopt_client(window);
    }
    (window, pid)
}

async fn finish_peer() -> Vec<(u32, u8, bool, u16)> {
    let directory = peer_directory();
    publish_fixture_file(&directory.join("finish"), &json!(true));
    serde_json::from_value(wait_for_fixture_file(&directory.join("keys")).await).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display and the separate fixture process"]
async fn native_x11_same_name_different_process_stays_ambiguous() {
    let rig = KeyboardRig::start().await;
    start_peer_named(&rig, None, "Keyboard Fixture").await;
    let reply = rig.type_text("a").await;
    assert_eq!(reply["outcome"], "ambiguous_app", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert_eq!(reply["candidates"].as_array().unwrap().len(), 2);
    assert!(rig.xtest_keys().is_empty());
    assert!(finish_peer().await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires a private Xvfb display and the separate fixture process"]
async fn native_x11_foreign_focused_child_is_refused_before_any_post() {
    let rig = KeyboardRig::start().await;
    let (child, _) = start_peer(&rig, Some(rig.desk.target)).await;
    assert_eq!(rig.listener.tree(child).unwrap().parent, rig.desk.target);
    rig.desk.focus_child(child);
    assert_eq!(rig.desk.active(), Some(rig.desk.target));
    assert_eq!(rig.listener.input_focus().unwrap(), Some(child));
    let reply = rig.type_text("abc").await;
    assert_eq!(reply["reason"], "focus_changed", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert!(rig.xtest_keys().is_empty());
    assert!(rig.desk.requests().is_empty());
    assert!(finish_peer().await.is_empty());
}

async fn second_conversation_call(planes: &crate::Planes, action: &str, args: Value) -> Value {
    static NEXT: AtomicU64 = AtomicU64::new(90_000);
    let name = format!("computer.{action}");
    let frame = subc_protocol::Frame::build(
        FrameType::Request,
        subc_protocol::Flags::new(false, subc_protocol::Priority::Interactive, true),
        8,
        1,
        NEXT.fetch_add(1, AtomicOrdering::Relaxed),
        serde_json::to_vec(&json!({"name":name, "arguments":args})).unwrap(),
    )
    .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    crate::handle_frame_for_test(frame, &tx, planes)
        .await
        .unwrap();
    tokio::time::timeout(crate::test_support::HANG_GUARD, async {
        loop {
            tokio::select! {
                question = planes.consent_test.as_ref().unwrap().card(8, 1), if action == "read_state" => {
                    assert!(planes.consent_test.as_ref().unwrap().answer(question.header.corr,
                        crate::cingulate_client::ScriptedAnswer::Answered(json!({"decision":"allow_30m"}))));
                }
                frame = rx.recv() => {
                    let frame = frame.unwrap();
                    let reply: Value = serde_json::from_slice(&frame.body).unwrap();
                    assert_eq!(frame.header.ty, FrameType::Response, "{reply}");
                    validate_capability_result(&name, &reply).unwrap();
                    return reply;
                }
            }
        }
    }).await.expect("second conversation did not settle")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "ci: requires a private Xvfb display and the separate fixture process"]
async fn native_x11_two_conversations_and_two_processes_serialize_the_seat() {
    use std::{future::Future, task::Poll};

    let first_down = Arc::new(tokio::sync::Notify::new());
    let first_unit_finished = Arc::new(tokio::sync::Notify::new());
    let second_at_seat = Arc::new(tokio::sync::Notify::new());
    let second_pid = Arc::new(AtomicU32::new(0));
    let (resume_chord, held_chord) = std::sync::mpsc::channel();
    let (resume_unit, between_units) = std::sync::mpsc::channel();
    let checkpoint = {
        let second_at_seat = second_at_seat.clone();
        let second_pid = second_pid.clone();
        move |pid, at| {
            if pid == second_pid.load(AtomicOrdering::Relaxed)
                && at == KeyboardCheckpoint::WaitingForSeat
            {
                second_at_seat.notify_one();
            }
        }
    };
    let rig = KeyboardRig::start_with(Some(Arc::new(checkpoint))).await;
    let (peer, pid) = start_peer(&rig, None).await;
    second_pid.store(pid, AtomicOrdering::Relaxed);
    rig.wire.routes.insert(8, 1, crate::AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("test", "keyboard-second-session".to_owned()),
        crate::session_caller_principal_for_test(),
        Some(&json!({"agentProjectId":"test-project", "sessionKind":"primary", "effectiveCapabilityScope":["*"]})),
        Some(&["elicitation".to_owned()]),
        &subc_protocol::RouteTarget::ToolProvider { module_id: "cerebellum".into() },
    ).with_scope(Some(crate::computer_grants::tests::stamp("test-project"))));
    assert_ne!(
        rig.wire.routes.get(7, 1).unwrap().identity.conversation_key,
        rig.wire.routes.get(8, 1).unwrap().identity.conversation_key
    );
    let seen = second_conversation_call(&rig.wire, "read_state", json!({"target":PEER_NAME})).await;
    assert!(state_text(&seen).contains("button Apply"));
    assert_eq!(rig.desk.active(), Some(rig.desk.target));
    let (shift, a, b, c) = (
        rig.code(0xffe1),
        rig.code(b'a'.into()),
        rig.code(b'b'.into()),
        rig.code(b'c'.into()),
    );
    let (_, seat) = rig.live_seat().await;
    let pressed = first_down.clone();
    let finished = first_unit_finished.clone();
    let next = seat.clone();
    cerebellum_linux::x11::fixture::keyboard::after_next_key_post_on_wire(
        &seat.connection,
        move |wire| {
            // Only the wire that owns this grab can sample the held modifier.
            assert!(keyboard::is_down(&wire.keymap_pressed().unwrap(), shift));
            let after_a = next.clone();
            cerebellum_linux::x11::fixture::keyboard::after_next_key_post_on_wire(
                &next.connection,
                move |wire| {
                    // Shift and A use separate grabs. A-up and Shift-up share
                    // A's grab; wait only after that grab has been released.
                    assert!(keyboard::is_down(&wire.keymap_pressed().unwrap(), a));
                    cerebellum_linux::x11::fixture::keyboard::after_next_server_ungrab(
                        &after_a.connection,
                        move || {
                            finished.notify_one();
                            between_units.recv_timeout(Duration::from_secs(4)).unwrap();
                        },
                    );
                },
            );
            pressed.notify_one();
            held_chord.recv_timeout(Duration::from_secs(4)).unwrap();
        },
    );
    let first = rig.type_text("Ab");
    let second = async {
        tokio::time::timeout(Duration::from_secs(4), first_down.notified())
            .await
            .unwrap();
        let call =
            second_conversation_call(&rig.wire, "type", json!({"target":PEER_NAME, "text":"c"}));
        tokio::pin!(call);
        let started = std::future::poll_fn(|cx| Poll::Ready(call.as_mut().poll(cx))).await;
        assert!(
            started.is_pending(),
            "the second call began while Shift was held"
        );
        resume_chord.send(()).unwrap();
        call.await
    };
    let coordinate = async {
        tokio::time::timeout(Duration::from_secs(4), second_at_seat.notified())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(4), first_unit_finished.notified())
            .await
            .unwrap();
        assert!(
            rig.desk.requests().is_empty(),
            "the background request must wait before fronting"
        );
        assert_eq!(
            rig.xtest_keys(),
            [
                (shift.into(), true),
                (a.into(), true),
                (a.into(), false),
                (shift.into(), false)
            ]
        );
        resume_unit.send(()).unwrap();
    };
    let (first, second, ()) = tokio::join!(first, second, coordinate);
    assert_eq!(first["outcome"], "delivery_unconfirmed", "{first}");
    assert_eq!(second["outcome"], "delivery_unconfirmed", "{second}");
    assert_eq!(second["fronting"]["restore"], "restored", "{second}");
    assert_eq!(rig.desk.requests(), [peer, rig.desk.target]);
    assert_eq!(
        rig.xtest_keys(),
        [
            (b.into(), true),
            (b.into(), false),
            (c.into(), true),
            (c.into(), false)
        ]
    );
    assert_eq!(
        rig.desk.key_events(),
        [
            (rig.desk.target, shift, true, 0),
            (rig.desk.target, a, true, 1),
            (rig.desk.target, a, false, 1),
            (rig.desk.target, shift, false, 1),
            (rig.desk.target, b, true, 0),
            (rig.desk.target, b, false, 0)
        ]
    );
    assert_eq!(
        finish_peer().await,
        [(peer, c, true, 0), (peer, c, false, 0)]
    );
}
