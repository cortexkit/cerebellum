use super::*;
use crate::platform::key_layout::KeyboardLayout;
use crate::platform::open_menu::MENU_OPEN;
use crate::platform::{PostCallFailure, PostCallMade, ProcessGenerationReading};
use objc2_core_graphics::{CGEvent, CGEventField};

const COMMAND: SyntheticKeyModifiers = SyntheticKeyModifiers {
    command: true,
    ..SyntheticKeyModifiers::NONE
};
const COMMAND_SHIFT: SyntheticKeyModifiers = SyntheticKeyModifiers {
    shift: true,
    ..COMMAND
};

/// A reader of one layout that types these characters whatever is held.
fn reader(keys: &'static [(u16, char)]) -> KeyboardLayoutReader {
    KeyboardLayoutReader(Arc::new(move |_, _| {
        let mut characters = vec![0; 16 * 128];
        for state in 0..16 {
            for (key_code, typed) in keys {
                characters[state * 128 + usize::from(*key_code)] = *typed as u16;
            }
        }
        KeyboardLayouts::new(
            KeyboardLayout::from_characters(characters)?,
            Vec::new(),
            None,
        )
    }))
}

fn chord(
    key: SyntheticKey,
    modifiers: SyntheticKeyModifiers,
    reader: Option<KeyboardLayoutReader>,
) -> Keys {
    Keys::new(
        &SyntheticAction::key_combination(key, modifiers),
        reader.as_ref(),
    )
    .unwrap()
}

fn key_codes(steps: &[SyntheticStep<cerebellum_macos::OwnedCgEvent>]) -> Vec<i64> {
    steps
        .iter()
        .map(|step| {
            CGEvent::integer_value_field(Some(&step.event), CGEventField::KeyboardEventKeycode)
        })
        .collect()
}

#[test]
fn a_shortcut_carries_the_key_code_of_its_letter_and_so_does_a_later_release() {
    let _source = cerebellum_macos::detached_event_source_for_test();
    // A French keyboard has Z where a US one has W.
    let mut keys = chord(
        SyntheticKey::Z,
        COMMAND,
        Some(reader(&[(0x0d, 'z'), (0x06, 'w')])),
    );
    let steps = keys.chord_steps(None).unwrap().unwrap();
    assert_eq!(key_codes(&steps), [0x0d, 0x0d]);

    let held = held_chord_steps(SyntheticKey::Z, COMMAND).unwrap();
    assert_eq!(key_codes(&held), [0x0d, 0x0d]);
    // A key this process has not sent is where a US keyboard has it.
    let never_sent = held_chord_steps(SyntheticKey::F19, COMMAND).unwrap();
    assert_eq!(key_codes(&never_sent), [0x50, 0x50]);
}

#[test]
fn a_refused_shortcut_builds_no_event_and_brings_nothing_to_the_front() {
    let _source = cerebellum_macos::detached_event_source_for_test();
    for (reader, reason) in [
        (Some(reader(&[(0x00, 'q')])), "logout"),
        (None, super::super::super::key_layout::LAYOUT_UNREADABLE),
    ] {
        let mut keys = chord(SyntheticKey::A, COMMAND_SHIFT, reader);
        let refusal = ProcessEventRefusal::WindowServerUnreadable {
            reason: reason.into(),
        };
        assert_eq!(keys.before_front(1, &mut Menu(false)), Err(refusal.clone()));
        let failure = keys.chord_steps(None).unwrap().unwrap_err();
        assert_eq!(failure, nothing_posted(refusal));
    }
}

#[test]
fn an_open_menu_stops_the_front_of_every_key_but_escape() {
    let open = Err(ProcessEventRefusal::WindowServerUnreadable {
        reason: MENU_OPEN.into(),
    });
    let plain = SyntheticKeyModifiers::NONE;
    let mut arrow = chord(SyntheticKey::LeftArrow, plain, None);
    assert_eq!(arrow.before_front(1, &mut Menu(true)), open);
    assert_eq!(arrow.before_front(1, &mut Menu(false)), Ok(()));
    let mut escape = chord(SyntheticKey::Escape, plain, None);
    assert_eq!(escape.before_front(1, &mut Menu(true)), Ok(()));
    let mut text = Keys::new(&SyntheticAction::type_text("a"), None).unwrap();
    assert_eq!(text.before_front(1, &mut Menu(true)), open);
}

#[test]
fn the_windows_modifier_is_refused_before_any_event_is_built() {
    let modifiers = SyntheticKeyModifiers {
        windows: true,
        ..SyntheticKeyModifiers::NONE
    };
    assert!(matches!(
        Keys::new(
            &SyntheticAction::key_combination(SyntheticKey::L, modifiers),
            None
        ),
        Err(DriverError::InvalidRequest(
            "Windows modifier is unsupported on macOS"
        ))
    ));
}

/// Answers only whether a menu is open.
struct Menu(bool);

impl PerProcessEventTransport for Menu {
    type Event = ();
    fn process_generation(&mut self, _pid: u32) -> ProcessGenerationReading {
        unreachable!("only the menu is asked about")
    }
    fn window_server_visibility(&mut self, _pid: u32) -> crate::platform::WindowServerVisibility {
        unreachable!("only the menu is asked about")
    }
    fn menu_is_open(&mut self, _pid: u32) -> bool {
        self.0
    }
    fn post_to_pid(&mut self, _pid: u32, _event: ()) -> Result<PostCallMade, PostCallFailure> {
        unreachable!("nothing is posted")
    }
}
