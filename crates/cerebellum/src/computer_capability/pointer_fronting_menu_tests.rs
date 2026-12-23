//! A takeover never acts on a menu command that no approval admits, whatever
//! language names it.

use super::*;
use cerebellum_computer::app_state::menu::MenuShortcut;

/// An item of the Apple menu.
const LOCK: u64 = 53;
/// Items of a menu inside the imaged window. The first has the Empty Trash
/// shortcut, the second an ordinary one.
const EMPTY_TRASH: u64 = 62;
const NEW_FOLDER: u64 = 63;

/// The screen points of the image's pixels (10, 20) and (20, 30).
const FIRST: (f64, f64) = (110.0, 70.0);
const SECOND: (f64, f64) = (120.0, 80.0);

/// Put the menus on the desk, with translated titles. A point still hits the
/// window itself until a test says otherwise.
fn add_menus(rig: &Rig) {
    let item = |token| RawElement::fixture(token, "AXMenuItem");
    let menu = |token, items| RawElement::fixture(token, "AXMenu").with_children(items);
    let mut desk = rig.desk.state();
    desk.menus.present = true;
    desk.roots = vec![
        RawElement::fixture(1, "AXWindow")
            .with_children(vec![menu(61, vec![item(EMPTY_TRASH), item(NEW_FOLDER)])]),
        RawElement::fixture(50, "AXMenuBar").with_children(vec![RawElement::fixture(
            51,
            "AXMenuBarItem",
        )
        .with_children(vec![menu(52, vec![item(LOCK)])])]),
    ];
    for (token, title) in [
        (LOCK, "Bildschirm sperren"),
        (EMPTY_TRASH, "Papierkorb entleeren …"),
        (NEW_FOLDER, "Neuer Ordner"),
    ] {
        desk.elements.insert(
            token,
            support::DeskElement {
                facts: ElementFacts {
                    title: Some(title.into()),
                    ..support::facts("AXMenuItem", &["AXPress"])
                },
                ..support::DeskElement::default()
            },
        );
    }
    // Shift-Command-Delete, as macOS reports it for a key with no printable
    // character, and Shift-Command-N.
    desk.menus.shortcuts.insert(
        EMPTY_TRASH,
        MenuShortcut {
            virtual_key: Some(51),
            glyph: Some(0x17),
            modifiers: Some(1),
            ..MenuShortcut::default()
        },
    );
    desk.menus.shortcuts.insert(
        NEW_FOLDER,
        MenuShortcut {
            character: Some("N".into()),
            modifiers: Some(1),
            ..MenuShortcut::default()
        },
    );
}

/// The three actions that take a point, each with the screen point it ends on.
fn actions(image_id: &str) -> [(&'static str, Value, (f64, f64)); 3] {
    [
        (
            "computer.takeover_click",
            json!({"image_id":image_id,"x":10,"y":20}),
            FIRST,
        ),
        (
            "computer.takeover_move",
            json!({"image_id":image_id,"to":{"x":10,"y":20}}),
            FIRST,
        ),
        (
            "computer.takeover_drag",
            json!({"image_id":image_id,"from":{"x":10,"y":20},"to":{"x":20,"y":30}}),
            SECOND,
        ),
    ]
}

#[tokio::test]
async fn a_takeover_onto_a_translated_forbidden_menu_command_never_fronts_or_posts() {
    for (item, title) in [
        (EMPTY_TRASH, "Papierkorb entleeren …"),
        (LOCK, "Bildschirm sperren"),
    ] {
        for index in 0..3 {
            let (rig, image_id) = fixture().await;
            add_menus(&rig);
            let (action, arguments, end) = actions(&image_id)[index].clone();
            rig.desk.state().application_hits_at = vec![(end, (item, Some(TARGET)))];
            let reply = rig.call_under(&under_terminal(), action, arguments).await;
            assert!(
                rig.screen.log().is_empty(),
                "{action}: {:?}",
                rig.screen.log()
            );
            assert_eq!(
                reply["outcome"], "target_not_frontmost",
                "{action}: {reply}"
            );
            assert_eq!(reply["reason"], "blocked_menu_item", "{action}: {reply}");
            let remedy = reply["remedy"].as_str().unwrap();
            assert!(
                remedy.contains(title) && remedy.contains("the person has to do it"),
                "{remedy}"
            );
            assert!(!rig.lock.held());
            assert!(rig.plane.result_schema_findings().is_empty());
        }
    }
}

#[tokio::test]
async fn a_takeover_onto_an_ordinary_menu_command_is_posted() {
    for index in 0..3 {
        let (rig, image_id) = fixture().await;
        add_menus(&rig);
        let (action, arguments, end) = actions(&image_id)[index].clone();
        rig.desk.state().application_hits_at = vec![(end, (NEW_FOLDER, Some(TARGET)))];
        let reply = rig.call_under(&under_terminal(), action, arguments).await;
        assert_eq!(reply["outcome"], "completed", "{action}: {reply}");
    }
}

/// The point is looked at again once the application is in front, and a
/// forbidden command that appeared there meanwhile is not clicked.
#[tokio::test]
async fn a_forbidden_menu_command_that_appears_before_the_click_is_not_clicked() {
    let (rig, image_id) = fixture().await;
    add_menus(&rig);
    let desk = rig.desk.clone();
    rig.screen.state().pointer.before_post = Some(support::DeskHook(Arc::new(move || {
        desk.state().application_hit = Some((EMPTY_TRASH, Some(TARGET)));
    })));
    let (action, arguments, _) = actions(&image_id)[0].clone();
    let reply = rig.call_under(&under_terminal(), action, arguments).await;
    assert_eq!(rig.screen.log(), ["front:4242", "restore:100"]);
    assert_eq!(reply["outcome"], "target_not_frontmost", "{reply}");
    assert_eq!(reply["reason"], "blocked_menu_item", "{reply}");
    assert_eq!(reply["fronting"]["restore"], "restored", "{reply}");
    assert!(rig.plane.result_schema_findings().is_empty());
}

/// An element that can't be read keeps the refusal it had: nothing shows that
/// it is a menu command.
#[tokio::test]
async fn an_unreadable_element_is_still_nothing_at_the_point() {
    let (rig, image_id) = fixture().await;
    add_menus(&rig);
    rig.desk.state().application_hit = Some((999, Some(TARGET)));
    let (action, arguments, _) = actions(&image_id)[0].clone();
    let reply = rig.call_under(&under_terminal(), action, arguments).await;
    assert_eq!(reply["outcome"], "target_not_frontmost", "{reply}");
    assert_eq!(reply["reason"], "no_application_at_point", "{reply}");
    assert!(rig.screen.log().is_empty());
}
