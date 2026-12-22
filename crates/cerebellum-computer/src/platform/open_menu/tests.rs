use super::*;
use crate::dispatch::FrontedKeyChecks;
use crate::platform::process_event::*;
use std::collections::VecDeque;
use std::time::Duration;

const PID: u32 = 7;
const STARTED: u64 = 11;

/// Answers whether a menu is open from a script, the last answer for good.
struct Transport {
    menu_open: VecDeque<bool>,
    posted: Vec<usize>,
}

impl PerProcessEventTransport for Transport {
    type Event = usize;
    fn wait_between_characters(&mut self, _interval: Duration) {}
    fn process_generation(&mut self, _pid: u32) -> ProcessGenerationReading {
        ProcessGenerationReading::Started(STARTED)
    }
    fn window_server_visibility(&mut self, _pid: u32) -> WindowServerVisibility {
        WindowServerVisibility::Visible
    }
    fn menu_is_open(&mut self, _pid: u32) -> bool {
        if self.menu_open.len() > 1 {
            self.menu_open.pop_front().unwrap()
        } else {
            self.menu_open[0]
        }
    }
    fn post_to_pid(&mut self, _pid: u32, event: usize) -> Result<PostCallMade, PostCallFailure> {
        self.posted.push(event);
        Ok(PostCallMade::public_core_graphics())
    }
}

type Outcome = Result<u64, SequencePostFailure>;

/// Post the action to an application in the background, and as one unit while
/// it is in front, which are the two ways every key goes out.
fn post_both_ways(action: &SyntheticAction, menu_open: &[bool]) -> [(Outcome, Vec<usize>); 2] {
    let target = ProcessEventTarget {
        pid: PID,
        start_time_micros: STARTED,
    };
    let steps = || {
        action
            .step_roles()
            .into_iter()
            .enumerate()
            .map(|(event, role)| SyntheticStep { role, event })
            .collect()
    };
    let transport = || Transport {
        menu_open: menu_open.iter().copied().collect(),
        posted: Vec::new(),
    };
    let menus = OpenMenus::for_action(action);
    let mut background = transport();
    let in_background = post_action_sequence(
        target,
        steps(),
        Duration::from_millis(1),
        menus,
        &mut background,
        &never_cancelled,
    );
    let mut front = transport();
    let in_front = post_event_sequence_fronted(
        target,
        steps(),
        &mut front,
        &mut VisibilityMemo::uncached(),
        menus,
        &never_cancelled,
        &mut FrontedKeyChecks {
            target_pid: PID,
            deadline_ms: 100,
            now_ms: || 0,
            frontmost_pid: || Some(PID),
            cutoff: None,
        },
    );
    [
        (
            in_background.map(|report| report.posts_returned),
            background.posted,
        ),
        (in_front.map(|report| report.posts_returned), front.posted),
    ]
}

fn key(key: SyntheticKey) -> SyntheticAction {
    SyntheticAction::key_combination(key, SyntheticKeyModifiers::NONE)
}

fn stopped_after(posts_returned: u64) -> Outcome {
    Err(SequencePostFailure {
        posts_returned,
        refusal: menu_open_refusal(),
        held_state: HeldStateDisposition::NoneHeld,
    })
}

#[test]
fn an_open_menu_is_a_window_on_the_pop_up_menu_layer() {
    // An ordinary window, the menu bar and a status item are not one.
    assert!(!shows_menu(Some(&[0, 24, 25, 3])));
    assert!(!shows_menu(Some(&[])));
    assert!(shows_menu(Some(&[0, 101])));
}

#[test]
fn a_window_list_that_cannot_be_read_counts_as_an_open_menu() {
    assert!(shows_menu(None));
}

#[test]
fn no_kind_of_keyboard_action_is_sent_into_an_open_menu() {
    let command = SyntheticKeyModifiers {
        command: true,
        ..SyntheticKeyModifiers::NONE
    };
    for action in [
        key(SyntheticKey::LeftArrow),
        key(SyntheticKey::UpArrow),
        key(SyntheticKey::Return),
        key(SyntheticKey::Space),
        key(SyntheticKey::A),
        SyntheticAction::key_combination(SyntheticKey::K, command),
        SyntheticAction::key_combination(SyntheticKey::Escape, command),
        SyntheticAction::type_text("l"),
        SyntheticAction::type_text("\n"),
    ] {
        for (outcome, posted) in post_both_ways(&action, &[true]) {
            assert_eq!(outcome, stopped_after(0), "{action:?}");
            assert!(posted.is_empty(), "{action:?}");
        }
    }
}

#[test]
fn escape_is_sent_whether_or_not_a_menu_is_open() {
    for open in [true, false] {
        for (outcome, posted) in post_both_ways(&key(SyntheticKey::Escape), &[open]) {
            assert_eq!(outcome, Ok(2));
            assert_eq!(posted, [0, 1]);
        }
    }
}

/// The first character's key is up again before the menu is asked about, so
/// nothing is left held, and the reply says that one character went out.
#[test]
fn a_menu_that_opens_between_two_characters_stops_the_text_there() {
    for (outcome, posted) in
        post_both_ways(&SyntheticAction::type_text("abc"), &[false, true, false])
    {
        assert_eq!(outcome, stopped_after(2));
        assert_eq!(posted, [0, 1]);
    }
}

/// A menu that a key opens is seen by its own release, which still goes out.
#[test]
fn the_release_of_a_sent_key_is_never_held_back() {
    for (outcome, posted) in post_both_ways(&key(SyntheticKey::Space), &[false, true]) {
        assert_eq!(outcome, Ok(2));
        assert_eq!(posted, [0, 1]);
    }
}
