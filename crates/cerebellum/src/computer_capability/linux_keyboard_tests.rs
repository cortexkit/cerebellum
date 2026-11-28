use super::*;
use cerebellum_linux::x11::fixture::keyboard::Desk;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a private Xvfb display"]
async fn native_x11_keyboard_matrix() {
    let display = std::env::var("CK_X11_KEYBOARD_DISPLAY").unwrap();
    let authority = std::env::var("XAUTHORITY").unwrap();
    let desk = Desk::open(&display);
    let bus = TestAtspiBus::start().await;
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

    // A fresh Xvfb master copies its XTEST slave's keymap on the first
    // FakeInput. XKB attributes the resulting NewKeyboardNotify to SetMap,
    // which is not proof the agent's requested map still applies.
    let first = call("Ab").await;
    assert_eq!(first["reason"], "keymap_changed", "{first}");
    assert_eq!(first["posts_returned"], 1, "{first}");
    assert_eq!(first["detail"]["held_state"], "released", "{first}");
    assert_eq!(desk.key_events().len(), 2, "only the Shift pair may return");

    let reply = call("Ab").await;
    assert_eq!(reply["outcome"], "delivery_unconfirmed", "{reply}");
    assert!(desk.requests().is_empty());
    let events = desk.key_events();
    assert_eq!(events.len(), 6, "{events:?}");
    assert!(events.iter().all(|event| event.0 == desk.target));
    assert_eq!(reply["containment_rung"], "global_none");

    let reply = call("abc🛰").await;
    assert_eq!(reply["reason"], "character_not_typable", "{reply}");
    assert_eq!(reply["posts_returned"], 0);
    assert!(desk.key_events().is_empty());

    let x = x11::Connection::open(&display, Some(std::path::Path::new(&authority))).unwrap();
    x.begin_input_observation().unwrap();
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
    assert_eq!(desk.active(), Some(desk.previous));
    assert_eq!(desk.stack(), initial);
    assert!(desk.key_events().is_empty());
    assert!(desk.requests().ends_with(&[desk.target, desk.previous]));

    desk.delay(450);
    let _ = read().await;
    let before = desk.requests().len();
    let reply = call("a").await;
    assert_eq!(reply["outcome"], "restore_failed", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(desk.active(), Some(desk.target));
    assert_eq!(desk.requests().len(), before + 1);
    assert!(desk.key_events().is_empty());
    app.close().await;
}
