//! Pressing a command of an application's menu bar while the application is in
//! the background.

use super::*;
use cerebellum_computer::app_state::menu::MenuShortcut;

const EDIT: u64 = 110;
const EDIT_MENU: u64 = 111;
const SELECT_ALL: u64 = 112;
const FIND: u64 = 113;
const FIND_NEXT: u64 = 115;
const COPY: u64 = 116;
const LOCK: u64 = 103;

/// A window and a menu bar: the Apple menu under a translated title, and an
/// Edit menu with a Find submenu. Every command reads disabled until its menu
/// opens with the application in front.
fn menu_desk() -> support::Desk {
    let item = |token, title: &str| RawElement::fixture(token, "AXMenuItem").titled(title);
    let title = |token, title: &str| RawElement::fixture(token, "AXMenuBarItem").titled(title);
    let menu = |token, items| RawElement::fixture(token, "AXMenu").with_children(items);
    let roots = vec![
        // Enough lines that one change is not most of the window.
        RawElement::fixture(1, "AXWindow")
            .titled("Untitled")
            .with_children(
                (0..4)
                    .map(|row| {
                        RawElement::fixture(10 + row, "AXStaticText").titled(&format!("Row {row}"))
                    })
                    .collect(),
            ),
        RawElement::fixture(100, "AXMenuBar").with_children(vec![
            title(101, "Apfel")
                .with_children(vec![menu(102, vec![item(LOCK, "Bildschirm sperren")])]),
            title(EDIT, "Edit").with_children(vec![menu(
                EDIT_MENU,
                vec![
                    item(SELECT_ALL, "Select All"),
                    item(COPY, "Copy"),
                    item(FIND, "Find")
                        .with_children(vec![menu(114, vec![item(FIND_NEXT, "Find Next")])]),
                ],
            )]),
        ]),
    ];
    let mut desk = support::Desk::new(roots);
    for (token, role, title) in [
        (101, "AXMenuBarItem", "Apfel"),
        (LOCK, "AXMenuItem", "Bildschirm sperren"),
        (EDIT, "AXMenuBarItem", "Edit"),
        (SELECT_ALL, "AXMenuItem", "Select All"),
        (COPY, "AXMenuItem", "Copy"),
        (FIND, "AXMenuItem", "Find"),
        (FIND_NEXT, "AXMenuItem", "Find Next"),
    ] {
        desk = desk.with_element(
            token,
            support::DeskElement {
                facts: ElementFacts {
                    title: Some(title.into()),
                    ..support::facts(role, &["AXPress"])
                },
                enabled: Some(role == "AXMenuBarItem"),
                ..support::DeskElement::default()
            },
        );
    }
    {
        let menus = &mut desk.state().menus;
        menus.present = true;
        menus.enabled_by_opening = [
            (SELECT_ALL, EDIT),
            (COPY, EDIT),
            (FIND, EDIT),
            (FIND_NEXT, FIND),
        ]
        .into();
    }
    desk
}

/// The ids of the menu bar's items, by title.
async fn ids(rig: &Rig, titles: &[&str]) -> Vec<String> {
    rig.read().await;
    let reply = rig
        .call(
            "computer.read_state",
            json!({"target": support::TARGET_BUNDLE_ID, "zoom": "menubar"}),
        )
        .await;
    let tree = reply["state_text"].as_str().unwrap();
    titles
        .iter()
        .map(|title| {
            tree.lines()
                .find(|line| {
                    line.ends_with(&format!(" {title}"))
                        || line.contains(&format!(" (disabled) {title}"))
                        || line.contains(&format!("menu bar item {title}"))
                })
                .unwrap_or_else(|| panic!("no {title} in {tree}"))
                .split_whitespace()
                .next()
                .unwrap()
                .to_owned()
        })
        .collect()
}

/// A rig, its terminal's rows, and the ids of the commands it presses.
async fn menu_rig(titles: &[&str]) -> (Rig, Vec<String>) {
    let rig = rig(AppUse::Background, menu_desk()).await;
    let ids = ids(&rig, titles).await;
    (rig, ids)
}

async fn press(rig: &Rig, arguments: Value) -> Value {
    let reply = rig
        .call_under(&under_terminal(), "computer.press_element", arguments)
        .await;
    assert!(
        rig.desk.state().menus.open.is_empty(),
        "a menu was left open: {reply}"
    );
    assert!(!rig.lock.held());
    reply
}

/// Let `command` put a ruler into the window at whole read `effect_at` after its
/// press, and leave its menu open until read `closed_at`.
fn script_command(desk: &support::Desk, command: u64, effect_at: usize, closed_at: usize) {
    fn arm(desk: &support::Desk, command: u64, effect_at: usize, closed_at: usize, read: usize) {
        let next = desk.clone();
        desk.state().on_app_read = Some(support::DeskHook(Arc::new(move || {
            let pressed = next.state().presses.contains(&command);
            if pressed {
                let mut state = next.state();
                if read == closed_at {
                    state.menus.open.clear();
                }
                if read == effect_at {
                    state.roots[0]
                        .children
                        .push(RawElement::fixture(20, "AXRuler"));
                }
            }
            arm(
                &next,
                command,
                effect_at,
                closed_at,
                read + usize::from(pressed),
            );
        })));
    }
    desk.state().menus.lingering = true;
    arm(desk, command, effect_at, closed_at, 0);
}

/// The menu that the run opens is open, or closing, while the command takes
/// effect. The reply is about the window, and so is the next one.
#[tokio::test]
async fn the_reply_reports_the_command_and_not_the_menu_the_run_opened() {
    for (effect_at, closed_at) in [(0, 1), (1, 0), (3, 1), (1, usize::MAX)] {
        let (rig, ids) = menu_rig(&["Select All", "Copy"]).await;
        script_command(&rig.desk, SELECT_ALL, effect_at, closed_at);
        let reply = press(&rig, json!({"element_id": ids[0]})).await;
        assert_eq!(reply["outcome"], "completed", "{reply}");
        assert_eq!(reply["state_report"], "diff", "{reply}");
        let text = reply["state_text"].as_str().unwrap();
        assert!(text.contains(" ruler\n"), "{reply}");
        assert!(!text.contains("menu"), "{reply}");
        assert_eq!(reply["fronting"]["restore"], "restored", "{reply}");
        assert!(reply.get("fronting_bound_exceeded").is_none(), "{reply}");

        // A command with no effect: nothing of the first menu is left over.
        rig.desk.state().menus.lingering = false;
        let reply = press(&rig, json!({"element_id": ids[1]})).await;
        assert_eq!(reply["outcome"], "completed", "{reply}");
        let text = reply["state_text"].as_str().unwrap();
        assert!(text.contains("No change seen"), "{reply}");
    }
}

/// A batch reports from its first press to its last, without the menus.
#[tokio::test]
async fn a_batch_of_menu_commands_reports_only_what_they_did() {
    let (rig, ids) = menu_rig(&["Select All", "Find Next"]).await;
    script_command(&rig.desk, SELECT_ALL, 1, usize::MAX);
    let reply = press(&rig, json!({"element_ids": ids})).await;
    assert_eq!(reply["outcome"], "completed", "{reply}");
    assert_eq!(reply["state_report"], "diff", "{reply}");
    let text = reply["state_text"].as_str().unwrap();
    assert!(text.contains(" ruler\n"), "{reply}");
    assert!(!text.contains("menu"), "{reply}");
}

#[tokio::test]
async fn a_background_menu_command_opens_its_menu_is_pressed_and_restores() {
    let (rig, ids) = menu_rig(&["Select All"]).await;
    let reply = press(&rig, json!({"element_id": ids[0]})).await;
    assert_eq!(reply["outcome"], "completed", "{reply}");
    assert_eq!(reply["fronting"]["restore"], "restored", "{reply}");
    assert_eq!(rig.desk.state().presses, [EDIT, SELECT_ALL]);
    assert!(
        rig.desk.state().menus.cancels.is_empty(),
        "the command closed its own menu"
    );
    assert_eq!(rig.screen.log(), ["front:4242", "restore:100"]);
}

#[tokio::test]
async fn a_command_in_a_submenu_opens_both_menus() {
    let (rig, ids) = menu_rig(&["Find Next"]).await;
    let reply = press(&rig, json!({"element_id": ids[0]})).await;
    assert_eq!(reply["outcome"], "completed", "{reply}");
    assert_eq!(rig.desk.state().presses, [EDIT, FIND, FIND_NEXT]);
}

/// Pressing the item that leads to the submenu leaves the menus open, which
/// only a cancel closes.
#[tokio::test]
async fn a_submenu_a_press_opened_is_closed_again() {
    let (rig, ids) = menu_rig(&["Find"]).await;
    let reply = press(&rig, json!({"element_id": ids[0]})).await;
    assert_eq!(reply["outcome"], "completed", "{reply}");
    assert_eq!(rig.desk.state().presses, [EDIT, FIND]);
    assert_eq!(rig.desk.state().menus.cancels, [EDIT_MENU]);
    let text = reply["state_text"].as_str().unwrap();
    assert!(text.contains("Opened menu:\n"), "{reply}");
    assert!(text.contains("Find Next"), "{reply}");
    assert!(!text.contains("Select All"), "{reply}");
}

/// The command stays disabled, and the application answers the cancel only
/// once the previous application is back: the restore does not wait for it.
#[tokio::test]
async fn a_command_that_stays_disabled_has_its_menu_closed_without_delaying_the_restore() {
    let (rig, ids) = menu_rig(&["Select All"]).await;
    let screen = rig.screen.clone();
    {
        let menus = &mut rig.desk.state().menus;
        menus.enabled_by_opening.clear();
        menus.on_cancel = Some(support::DeskHook(Arc::new(move || {
            let end = std::time::Instant::now() + crate::test_support::HANG_GUARD;
            while !screen.log().contains(&"restore:100".to_owned()) {
                assert!(
                    std::time::Instant::now() < end,
                    "the restore waited for the menu to close"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        })));
    }
    let reply = press(&rig, json!({"element_id": ids[0]})).await;
    assert_eq!(reply["outcome"], "element_disabled", "{reply}");
    assert_eq!(reply["fronting"]["restore"], "restored", "{reply}");
    assert_eq!(rig.desk.state().presses, [EDIT]);
    assert_eq!(rig.desk.state().menus.cancels, [EDIT_MENU]);
}

#[tokio::test]
async fn input_while_the_menu_is_open_presses_nothing_and_closes_the_menu() {
    let (rig, ids) = menu_rig(&["Select All"]).await;
    let screen = rig.screen.clone();
    rig.desk.state().on_press = Some(support::DeskHook(Arc::new(move || {
        let mut state = screen.state();
        state.person_key_pending = true;
        state.last_input_ms = Some(state.now + 1);
        state.now += 2;
    })));
    let reply = press(&rig, json!({"element_id": ids[0]})).await;
    assert_eq!(reply["outcome"], "not_fronted", "{reply}");
    assert_eq!(rig.desk.state().presses, [EDIT]);
    assert_eq!(rig.desk.state().menus.cancels, [EDIT_MENU]);
}

/// A panic while the menu is open still closes it and puts the previous
/// application back.
#[tokio::test]
async fn a_panic_while_the_menu_is_open_closes_it() {
    let (rig, ids) = menu_rig(&["Select All"]).await;
    rig.desk.state().on_press = Some(support::DeskHook(Arc::new(|| {
        panic!("the press that opened the menu failed")
    })));
    let reply = rig
        .call_under(
            &under_terminal(),
            "computer.press_element",
            json!({"element_id": ids[0]}),
        )
        .await;
    assert_eq!(reply["outcome"], "dispatch_outcome_unknown", "{reply}");
    // The panicking worker doesn't wait for the close it started.
    let end = std::time::Instant::now() + crate::test_support::HANG_GUARD;
    while !rig.desk.state().menus.open.is_empty() {
        assert!(std::time::Instant::now() < end, "the menu stayed open");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert_eq!(rig.screen.log(), ["front:4242", "restore:100"]);
}

/// The application rebuilds the menu as it opens, and the element now answers
/// for another command: nothing in its place is pressed.
#[tokio::test]
async fn an_item_that_became_another_command_is_stale_and_never_pressed() {
    for (named, changed, pressed) in [
        ("Select All", SELECT_ALL, vec![EDIT]),
        // The item that would open the submenu is a command now.
        ("Find Next", FIND, vec![EDIT]),
    ] {
        let (rig, ids) = menu_rig(&[named]).await;
        let desk = rig.desk.clone();
        rig.desk.state().on_press = Some(support::DeskHook(Arc::new(move || {
            let mut state = desk.state();
            let element = state.elements.get_mut(&changed).unwrap();
            element.facts.title = Some("Delete".into());
        })));
        let reply = press(&rig, json!({"element_id": ids[0]})).await;
        assert_eq!(reply["outcome"], "stale_element", "{reply}");
        assert_eq!(rig.desk.state().presses, pressed);
        assert_eq!(rig.desk.state().menus.cancels, [EDIT_MENU]);
    }
}

#[tokio::test]
async fn a_batch_of_menu_commands_opens_each_menu_and_fronts_once() {
    let (rig, ids) = menu_rig(&["Select All", "Find Next"]).await;
    let reply = press(&rig, json!({"element_ids": ids})).await;
    assert_eq!(reply["outcome"], "completed", "{reply}");
    assert_eq!(
        rig.desk.state().presses,
        [EDIT, SELECT_ALL, EDIT, FIND, FIND_NEXT]
    );
    assert_eq!(rig.screen.log(), ["front:4242", "restore:100"]);
}

/// A command that is never pressed is refused before the application is brought
/// forward, alone and as a step of a batch, whose earlier step still runs. The
/// Apple menu is recognised by its place, not by its title.
#[tokio::test]
async fn a_forbidden_command_is_refused_without_opening_its_menu_or_fronting() {
    let (rig, ids) = menu_rig(&["Select All", "Apfel", "Copy"]).await;
    for id in [&ids[1], &ids[2]] {
        // Copy stands for any command with a shortcut the keyboard refuses.
        rig.desk.state().menus.shortcuts.insert(
            COPY,
            MenuShortcut {
                character: Some("Q".into()),
                modifiers: Some(4),
                ..MenuShortcut::default()
            },
        );
        let reply = press(&rig, json!({"element_id": id})).await;
        assert_eq!(reply["outcome"], "blocked_menu_item", "{reply}");
        assert!(rig.desk.state().presses.is_empty());
        assert!(rig.screen.log().is_empty(), "{:?}", rig.screen.log());
    }
    let reply = press(&rig, json!({"element_ids": [ids[0], ids[2]]})).await;
    assert_eq!(reply["outcome"], "blocked_menu_item", "{reply}");
    assert_eq!(reply["stopped_at"], 2, "{reply}");
    assert_eq!(rig.desk.state().presses, [EDIT, SELECT_ALL]);
    assert_eq!(rig.screen.log(), ["front:4242", "restore:100"]);
}

const HELP_MENU: u64 = 121;
const HELP_ITEM: u64 = 122;

/// The Help menu of [`menu_desk`], as an application that rebuilds it at every
/// front has it before and after.
fn help_menu(rebuilt: bool) -> RawElement {
    let menu = if rebuilt {
        let mut menu = RawElement::fixture(131, "AXMenu");
        menu.closed_menu_children = 2;
        menu
    } else {
        RawElement::fixture(HELP_MENU, "AXMenu").with_children(vec![RawElement::fixture(
            HELP_ITEM,
            "AXMenuItem",
        )
        .titled("Editor Help")])
    };
    RawElement::fixture(120, "AXMenuBarItem")
        .titled("Help")
        .with_children(vec![menu])
}

/// Changes the application before a whole read, given how many whole reads the
/// person's application has been back in front for, this one included.
type EachRead = Arc<dyn Fn(usize, &mut support::DeskState) + Send + Sync>;

/// A rig whose application has a Help menu, the id of its Select All command
/// and the id of the Help menu's item. `each_read` runs before every whole read
/// that follows the press on the command.
async fn help_rig(
    each_read: impl Fn(usize, &mut support::DeskState) + Send + Sync + 'static,
) -> (Rig, String, String) {
    fn arm(desk: &support::Desk, each_read: EachRead, since_return: usize) {
        let next = desk.clone();
        desk.state().on_app_read = Some(support::DeskHook(Arc::new(move || {
            let mut since_return = since_return;
            {
                let mut state = next.state();
                if state.presses.contains(&SELECT_ALL) {
                    since_return += usize::from(state.frontmost == Some(PREVIOUS));
                    each_read(since_return, &mut state);
                }
            }
            arm(&next, each_read.clone(), since_return);
        })));
    }
    let desk = menu_desk();
    desk.state().roots[1].children.push(help_menu(false));
    let rig = rig(AppUse::Background, desk).await;
    let ids = ids(&rig, &["Select All", "Editor Help"]).await;
    arm(&rig.desk, Arc::new(each_read), 0);
    (rig, ids[0].clone(), ids[1].clone())
}

fn set_help(state: &mut support::DeskState, menu: RawElement) {
    *state.roots[1].children.last_mut().unwrap() = menu;
}

fn show_ruler(state: &mut support::DeskState) {
    let window = &mut state.roots[0].children;
    if window
        .iter()
        .all(|child| child.role.as_deref() != Some("AXRuler"))
    {
        window.push(RawElement::fixture(20, "AXRuler"));
    }
}

/// The application rebuilds its Help menu as it comes to the front, and the
/// command's effect shows only after the person's application is back, once
/// the person has stopped typing in it.
#[tokio::test]
async fn an_effect_after_the_return_is_reported_and_a_rebuilt_menu_is_not() {
    let (rig, command, old_help) = help_rig(|since_return, state| {
        set_help(state, help_menu(true));
        if (1..=2).contains(&since_return) {
            state.input.push((0, std::time::Instant::now()));
        }
        // Input a moment before a look can count for the next one, too.
        if since_return > 4 {
            show_ruler(state);
        }
    })
    .await;
    let reply = press(&rig, json!({"element_id": command})).await;
    assert_eq!(reply["outcome"], "completed", "{reply}");
    assert_eq!(reply["fronting"]["restore"], "restored", "{reply}");
    assert!(reply.get("fronting_bound_exceeded").is_none(), "{reply}");
    let text = reply["state_text"].as_str().unwrap();
    assert!(text.contains(" ruler\n"), "{reply}");
    assert!(!text.contains("Removed element IDs"), "{reply}");
    assert!(!text.contains("menu"), "{reply}");
    assert!(!text.contains("came to the front"), "{reply}");
    assert_eq!(rig.screen.log(), ["front:4242", "restore:100"]);

    // What the reply left out is in the baseline all the same.
    let gone = press(&rig, json!({"element_id": old_help})).await;
    assert_eq!(gone["outcome"], "stale_element", "{gone}");
    let next = press(&rig, json!({"element_id": command})).await;
    let text = next["state_text"].as_str().unwrap();
    assert!(text.contains("No change seen"), "{next}");
}

#[tokio::test]
async fn a_batch_leaves_out_a_rebuilt_menu_too() {
    let (rig, command, _) = help_rig(|since_return, state| {
        set_help(state, help_menu(true));
        if since_return > 2 {
            show_ruler(state);
        }
    })
    .await;
    let reply = press(&rig, json!({"element_ids": [command]})).await;
    let text = reply["state_text"].as_str().unwrap();
    assert!(text.contains(" ruler\n"), "{reply}");
    assert!(!text.contains("menu"), "{reply}");
    assert!(!text.contains("Removed element IDs"), "{reply}");
}

#[tokio::test]
async fn a_rebuilt_menu_alone_is_no_change_seen_yet() {
    let (rig, command, _) = help_rig(|_, state| set_help(state, help_menu(true))).await;
    for arguments in [
        json!({"element_id": command}),
        json!({"element_ids": [command]}),
    ] {
        let reply = press(&rig, arguments).await;
        let text = reply["state_text"].as_str().unwrap();
        // The second press starts from the rebuilt menu.
        assert!(
            text.contains("No change confirmed yet") || text.contains("No change seen"),
            "{reply}"
        );
        assert!(!text.contains("Removed element IDs"), "{reply}");
        assert!(!text.contains("menu bar item"), "{reply}");
    }
}

/// The new title can be read only while the application is in front.
#[tokio::test]
async fn a_command_that_changes_its_own_title_is_reported_by_that() {
    let (rig, command, _) = help_rig(|since_return, state| {
        set_help(state, help_menu(true));
        let menu = &mut state.roots[1].children[1].children[0];
        if since_return > 0 {
            menu.children.clear();
            menu.closed_menu_children = 3;
        } else {
            menu.children[0].title = Some("Select None".into());
        }
    })
    .await;
    let reply = press(&rig, json!({"element_id": command})).await;
    let text = reply["state_text"].as_str().unwrap();
    assert!(
        text.contains("The pressed element's own state changed"),
        "{reply}"
    );
    assert!(!text.contains("Help"), "{reply}");
    assert!(!text.contains("Removed element IDs"), "{reply}");
}

/// Nothing outside the menus changes, so the item of the other menu is what
/// there is to say, although its menu is closed.
#[tokio::test]
async fn a_command_that_changes_an_item_of_another_menu_is_reported_by_that() {
    for batch in [false, true] {
        let (rig, command, _) = help_rig(|_, state| {
            state.roots[1].children[2].children[0].children[0].title = Some("Editor Guide".into());
        })
        .await;
        let reply = press(
            &rig,
            if batch {
                json!({"element_ids": [command]})
            } else {
                json!({"element_id": command})
            },
        )
        .await;
        let text = reply["state_text"].as_str().unwrap();
        assert!(text.contains(" Editor Guide\n"), "{reply}");
        assert!(!text.contains("still changing"), "{reply}");
        assert!(!text.contains("Opened menu"), "{reply}");
    }
}

/// The person brings the target forward and clicks in it while the wait goes
/// on. The wait ends without reporting that, and the next action notices it.
#[tokio::test]
async fn the_person_in_the_target_after_the_return_ends_the_wait() {
    let (rig, command, _) = help_rig(|since_return, state| {
        set_help(state, help_menu(true));
        if since_return == 1 {
            state.input.push((0, std::time::Instant::now()));
            state.frontmost = Some(TARGET);
            show_ruler(state);
        }
    })
    .await;
    let reply = press(&rig, json!({"element_id": command})).await;
    assert_eq!(reply["outcome"], "completed", "{reply}");
    let text = reply["state_text"].as_str().unwrap();
    assert!(text.contains("No change confirmed yet"), "{reply}");
    let next = press(&rig, json!({"element_id": command})).await;
    assert_eq!(next["outcome"], "state_changed_by_person", "{next}");
}

/// A press whose reply must not name the ruler, because the person put it there,
/// and a next press that must notice them by the focus they moved.
async fn assert_left_to_the_person(rig: &Rig, command: &str) -> Value {
    let reply = press(rig, json!({"element_id": command})).await;
    assert_eq!(reply["outcome"], "completed", "{reply}");
    assert_eq!(reply["fronting"]["restore"], "restored", "{reply}");
    let text = reply["state_text"].as_str().unwrap();
    assert!(text.contains("No change confirmed yet"), "{reply}");
    assert!(!text.contains("ruler"), "{reply}");
    let next = press(rig, json!({"element_id": command})).await;
    assert_eq!(next["outcome"], "state_changed_by_person", "{next}");
    assert_eq!(rig.desk.state().presses, [EDIT, SELECT_ALL]);
    reply
}

/// The person presses a key in the target after the last look in front, before
/// the module asks for their application or while that is still on its way.
#[tokio::test]
async fn a_key_in_the_target_just_before_the_return_is_not_the_commands_effect() {
    for on_its_way in [false, true] {
        let screen = Arc::new(std::sync::OnceLock::<Screen>::new());
        let pressed_in = screen.clone();
        let (rig, command, _) = help_rig(move |since_return, state| {
            set_help(state, help_menu(true));
            if since_return > 0 {
                show_ruler(state);
            } else if !on_its_way {
                let mut screen = pressed_in.get().unwrap().state();
                screen.last_input_ms = Some(screen.now + 1);
                screen.now += 2;
            }
        })
        .await;
        assert!(screen.set(rig.screen.clone()).is_ok());
        let desk = rig.desk.clone();
        rig.screen.state().pointer.after_restore = Some(support::DeskHook(Arc::new(move || {
            let mut state = desk.state();
            state.focus = support::DeskFocus::Element(10);
            if on_its_way {
                state.input.push((0, std::time::Instant::now()));
            }
        })));
        let reply = assert_left_to_the_person(&rig, &command).await;
        assert_eq!(
            reply["fronting"]["person_input_during_fronting"] == true,
            !on_its_way,
            "{reply}"
        );
    }
}

/// The person clicks into the target and back to their application, or scrolls
/// in the target behind it, while the module reads. Their application is in
/// front whenever the module looks.
#[tokio::test]
async fn input_while_the_target_is_read_after_the_return_is_not_the_commands_effect() {
    for reads_with_input in [1, usize::MAX] {
        let (rig, command, _) = help_rig(move |since_return, state| {
            set_help(state, help_menu(true));
            if since_return > 0 {
                show_ruler(state);
                state.focus = support::DeskFocus::Element(10);
                if since_return <= reads_with_input {
                    state.input.push((0, std::time::Instant::now()));
                }
            }
        })
        .await;
        assert_left_to_the_person(&rig, &command).await;
    }
}

#[tokio::test]
async fn an_application_the_person_switches_to_after_the_return_is_not_an_effect() {
    let (rig, command, _) = help_rig(|since_return, state| {
        set_help(state, help_menu(true));
        if since_return > 0 {
            state.frontmost = Some(300);
            state.running = Some(vec![cerebellum_computer::app_state::source::RunningApp {
                name: "Notes".into(),
                bundle_identity: "com.example.notes".into(),
                pid: 300,
                frontmost: true,
            }]);
        }
    })
    .await;
    let reply = press(&rig, json!({"element_id": command})).await;
    assert_eq!(reply["outcome"], "completed", "{reply}");
    let text = reply["state_text"].as_str().unwrap();
    assert!(!text.contains("came to the front"), "{reply}");
}

#[tokio::test]
async fn a_cancel_after_the_return_ends_the_wait() {
    let cancel = cerebellum_permissions::cancel_handle::CancelHandle::pending();
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (rig, command, _) = help_rig({
        let (cancel, reads) = (cancel.clone(), reads.clone());
        move |since_return, _| {
            reads.store(since_return, std::sync::atomic::Ordering::SeqCst);
            if since_return == 1 {
                cancel.cancel();
            }
        }
    })
    .await;
    let reply = crate::terminal_arbiter::scope_call(
        under_terminal(),
        rig.serve(
            "computer.press_element",
            json!({"element_id": command}),
            cancel,
        ),
    )
    .await;
    assert_eq!(
        reads.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "{reply}"
    );
}
