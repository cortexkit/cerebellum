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
fn a_layout_without_a_saved_name_uses_the_current_layout_reader() {
    let french = reader(&[(0x0d, 'z'), (0x06, 'w')]);
    let current = KeyboardLayoutReader(Arc::new(move |identifier, deadline| {
        assert!(identifier.is_none(), "do not guess a layout by name");
        (french.0)(identifier, deadline)
    }));
    let reading = LayoutReading::of_layout_in_use(
        || None,
        Some(&current),
        Instant::now() + LAYOUT_READ_TIMEOUT,
    );
    assert!(reading.identifier.is_none());
    assert_eq!(
        key_code_to_send(
            reading.layouts.as_ref(),
            SyntheticKey::Z,
            COMMAND,
            position_of(SyntheticKey::Z),
        )
        .ok(),
        Some(0x0d)
    );
}

#[test]
fn a_layout_that_was_switched_during_its_read_is_read_again() {
    let french: &[(u16, char)] = &[(0x0d, 'z'), (0x06, 'w')];
    let us: &[(u16, char)] = &[(0x06, 'z'), (0x0d, 'w')];
    let in_use = Arc::new(Mutex::new("french"));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let switching = {
        let (in_use, asked) = (Arc::clone(&in_use), Arc::clone(&asked));
        KeyboardLayoutReader(Arc::new(move |identifier, deadline| {
            asked.lock().unwrap().push(identifier.unwrap().to_owned());
            // The person switches while the first read is under way.
            *in_use.lock().unwrap() = "us";
            let keys = if identifier == Some("us") { us } else { french };
            (reader(keys).0)(identifier, deadline)
        }))
    };
    let now = || Some((*in_use.lock().unwrap()).to_owned());
    let soon = || Instant::now() + LAYOUT_READ_TIMEOUT;
    let reading = LayoutReading::of_layout_in_use(now, Some(&switching), soon());
    assert_eq!(reading.identifier.as_deref(), Some("us"));
    assert_eq!(*asked.lock().unwrap(), ["french", "us"]);
    let key_code = key_code_to_send(
        reading.layouts.as_ref(),
        SyntheticKey::Z,
        COMMAND,
        position_of(SyntheticKey::Z),
    );
    assert_eq!(key_code.ok(), Some(0x06));

    // With no time left for another read, the old one doesn't count.
    *in_use.lock().unwrap() = "french";
    let late = LayoutReading::of_layout_in_use(now, Some(&switching), Instant::now());
    assert_eq!(late.identifier.as_deref(), Some("us"));
    assert!(late.layouts.is_none());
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

/// The menu is read once, before the application comes to the front. The read
/// can take a while, and in front the person waits for it.
#[test]
fn a_shortcut_of_the_apple_menu_is_refused_and_its_menu_read_only_before_the_front() {
    let _source = cerebellum_macos::detached_event_source_for_test();
    let sleep = MenuShortcut {
        character: Some("K".into()),
        modifiers: Some(0),
        ..MenuShortcut::default()
    };
    let refused = ProcessEventRefusal::WindowServerUnreadable {
        reason: APPLE_MENU_COMMAND.into(),
    };
    let layout = || Some(reader(&[(0x28, 'k'), (0x01, 's')]));
    let mut apple = AppleMenu {
        items: vec![sleep],
        reads: 0,
    };
    let mut keys = chord(SyntheticKey::K, COMMAND, layout());
    assert_eq!(keys.before_front(1, &mut apple), Err(refused.clone()));
    assert_eq!(
        keys.chord_steps(None).unwrap().unwrap_err(),
        nothing_posted(refused)
    );
    assert_eq!(apple.reads, 1);

    let mut keys = chord(SyntheticKey::S, COMMAND, layout());
    assert_eq!(keys.before_front(1, &mut apple), Ok(()));
    assert_eq!(key_codes(&keys.chord_steps(None).unwrap().unwrap()), [1, 1]);
    assert_eq!(apple.reads, 2);

    // A plain key is not read for, but a function key can be a shortcut alone.
    for (key, reads) in [(SyntheticKey::Return, 2), (SyntheticKey::F5, 3)] {
        let mut keys = chord(key, SyntheticKeyModifiers::NONE, None);
        assert_eq!(keys.before_front(1, &mut apple), Ok(()));
        assert_eq!(apple.reads, reads, "{key:?}");
    }
}

/// An application with these shortcuts in its Apple menu, and no open menu.
struct AppleMenu {
    items: Vec<MenuShortcut>,
    reads: usize,
}

impl PerProcessEventTransport for AppleMenu {
    type Event = ();
    fn process_generation(&mut self, _pid: u32) -> ProcessGenerationReading {
        unreachable!("only the menus are asked about")
    }
    fn window_server_visibility(&mut self, _pid: u32) -> crate::platform::WindowServerVisibility {
        unreachable!("only the menus are asked about")
    }
    fn apple_menu_shortcuts(&mut self, _pid: u32) -> Vec<MenuShortcut> {
        self.reads += 1;
        self.items.clone()
    }
    fn post_to_pid(&mut self, _pid: u32, _event: ()) -> Result<PostCallMade, PostCallFailure> {
        unreachable!("nothing is posted")
    }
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
