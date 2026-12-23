//! Commands of the menu bar, whose enabled state is refreshed only when the
//! menu that holds them opens. Every run here also checks that no menu is left
//! open once it ends.

use super::*;

fn command(menus: usize) -> StepScript {
    StepScript {
        menus,
        ..StepScript::disabled_in_background()
    }
}

fn after_front(desk: &PressDesk) -> &[&'static str] {
    let front = desk.log.iter().position(|entry| *entry == "front");
    &desk.log[front.expect("the target was fronted") + 1..]
}

#[test]
fn a_command_enabled_by_its_menu_opening_is_pressed_well_inside_the_poll() {
    let mut desk = PressDesk::new(vec![command(1)]);
    desk.settle_ms = Some(0);
    let report = run(&mut desk);
    assert_eq!(report.stop, None, "{report:?}");
    assert_eq!(desk.pressed, [0]);
    assert_eq!(
        after_front(&desk),
        [
            "poll",
            "open_menu",
            "poll",
            "press",
            "settle",
            "claim",
            "restore_request",
            "finish"
        ],
        "the command closes its own menu"
    );
    assert_eq!(desk.menu_bounds, [ENABLE_POLL_MS]);
    assert!(report.fronted_interval_ms < 150, "{report:?}");
    assert_eq!(report.restore, RestoreStatus::Restored);
}

/// The menu opens and the command is still disabled at the poll's end: the
/// menu is closed again before the previous application is brought back.
#[test]
fn a_command_its_menu_does_not_enable_is_refused_with_the_menu_closed() {
    let mut desk = PressDesk::new(vec![StepScript {
        stays_disabled: true,
        ..command(1)
    }]);
    let report = run(&mut desk);
    assert_eq!(report.stop, Some(PressRunStop::ElementDisabled));
    assert!(desk.pressed.is_empty());
    assert_eq!(
        desk.log
            .iter()
            .filter(|entry| **entry == "open_menu")
            .count(),
        1
    );
    assert!(
        desk.log
            .ends_with(&["close_menus", "claim", "restore_request", "finish"]),
        "{:?}",
        desk.log
    );
    // Opening the menu is part of the poll, not added to it.
    assert!(
        report.fronted_interval_ms <= FRONT_WAIT_MS + ENABLE_POLL_MS + RESTORE_WAIT_MS,
        "{report:?}"
    );
    assert_eq!(report.restore, RestoreStatus::Restored);
}

/// An item that leads to a submenu is itself refreshed by its menu opening. It
/// is pressed once it reads enabled, not before.
#[test]
fn a_command_in_a_submenu_opens_each_menu_on_the_way_down() {
    let mut desk = PressDesk::new(vec![command(3)]);
    desk.submenu_ready_ms = 40;
    let report = run(&mut desk);
    assert_eq!(report.stop, None, "{report:?}");
    assert_eq!(desk.pressed, [0]);
    assert_eq!(desk.menu_bounds.len(), 3);
    assert!(
        desk.menu_bounds.windows(2).all(|pair| pair[1] < pair[0]),
        "each opening gets only what is left of the poll: {:?}",
        desk.menu_bounds
    );
}

#[test]
fn input_while_the_menu_is_open_presses_nothing_more_and_closes_it() {
    for at in [0, 1] {
        let mut desk = PressDesk::new(vec![StepScript {
            tap_input_on_menu: Some(at),
            ..command(2)
        }]);
        let report = run(&mut desk);
        assert_eq!(
            report.stop,
            Some(PressRunStop::Interrupted(FrontingStop::UserSeizedControl))
        );
        assert_eq!(desk.menu_bounds.len(), at + 1, "no later menu opened");
        assert!(desk.pressed.is_empty());
        assert!(
            desk.log
                .ends_with(&["close_menus", "claim", "restore_request", "finish"]),
            "{:?}",
            desk.log
        );
        assert!(report.person_input_during_fronting);
    }
}

#[test]
fn a_cancel_before_or_after_the_menu_opened_presses_nothing_more() {
    for before in [true, false] {
        let mut desk = PressDesk::new(vec![command(2)]);
        desk.cancel_once_fronted = before;
        desk.cancel_once_menu_open = !before;
        let report = run(&mut desk);
        assert_eq!(
            report.stop,
            Some(PressRunStop::Interrupted(FrontingStop::Cancelled))
        );
        assert_eq!(desk.menu_bounds.len(), usize::from(!before));
        assert!(desk.pressed.is_empty());
        assert_eq!(report.restore, RestoreStatus::Restored);
    }
}

/// The person's key arrives between the read that found the command disabled
/// and the press that would open its menu.
#[test]
fn input_just_before_the_menu_would_open_keeps_it_closed() {
    let mut desk = PressDesk::new(vec![command(1)]);
    desk.tap_input_on_poll = Some((0, 1));
    let report = run(&mut desk);
    assert_eq!(
        report.stop,
        Some(PressRunStop::Interrupted(FrontingStop::UserSeizedControl))
    );
    assert!(desk.menu_bounds.is_empty());
}

#[test]
fn a_batch_opens_the_menus_of_each_command_that_needs_it_and_fronts_once() {
    let mut desk = PressDesk::new(vec![
        command(1),
        StepScript::disabled_in_background(),
        command(2),
    ]);
    let report = run(&mut desk);
    assert_eq!(report.stop, None, "{report:?}");
    assert_eq!(desk.pressed, [0, 1, 2]);
    assert_eq!(desk.menu_bounds.len(), 3);
    assert_eq!(desk.front_requests, [TARGET, PREVIOUS]);
}

/// A step that presses an item leading to a submenu leaves its menu open. It
/// is closed before the next step looks for its own.
#[test]
fn a_menu_a_press_left_open_is_closed_before_the_next_step() {
    let mut desk = PressDesk::new(vec![
        StepScript {
            opens_submenu: true,
            ..command(1)
        },
        command(1),
    ]);
    let report = run(&mut desk);
    assert_eq!(report.stop, None, "{report:?}");
    let entries = after_front(&desk);
    let closed = entries.iter().position(|entry| *entry == "close_menus");
    let last_open = entries.iter().rposition(|entry| *entry == "open_menu");
    assert!(closed.unwrap() < last_open.unwrap(), "{entries:?}");
}
