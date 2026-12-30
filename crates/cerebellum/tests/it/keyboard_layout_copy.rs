//! The keyboard layouts, read through a copy of the real module binary from a
//! worker thread of a process without a window, as a running module reads it.

use std::path::Path;
use std::time::{Duration, Instant};

use cerebellum::keyboard_layouts_from_copy;
use cerebellum_computer::platform::key_layout::{key_code_to_send, KeyRefusal, KeyboardLayouts};
use cerebellum_computer::platform::{SyntheticKey, SyntheticKeyModifiers};

const COMMAND: SyntheticKeyModifiers = SyntheticKeyModifiers {
    command: true,
    ..SyntheticKeyModifiers::NONE
};
const COMMAND_SHIFT: SyntheticKeyModifiers = SyntheticKeyModifiers {
    shift: true,
    ..COMMAND
};

fn read(identifier: Option<&str>) -> KeyboardLayouts {
    let binary = Path::new(env!("CARGO_BIN_EXE_ck-cerebellum"));
    let identity = cerebellum_macos::installed_image_identity(binary).expect("the built binary");
    let started = Instant::now();
    // The guardian's part lasts until it has exited, and the copy runs from
    // shortly before that. So a slow exit makes the answer look quick.
    let mut parts = Vec::new();
    let mut last = started;
    let layout = keyboard_layouts_from_copy(
        binary,
        &identity,
        identifier,
        started + Duration::from_secs(30),
        &mut |part| {
            let now = Instant::now();
            parts.push((part, now - last));
            last = now;
        },
    );
    println!(
        "layout read {identifier:?} took {:?}: {parts:?}",
        started.elapsed()
    );
    layout.unwrap_or_else(|| panic!("the copy answers for {identifier:?}"))
}

#[test]
fn command_a_is_found_in_the_layouts_that_macos_ships() {
    assert!(cerebellum_macos::is_off_main_thread());
    for (name, a, q) in [
        ("US", 0x00, 0x0c),
        ("French", 0x0c, 0x00),
        ("Belgian", 0x0c, 0x00),
        ("Dvorak", 0x00, 0x07),
        ("DVORAK-QWERTYCMD", 0x00, 0x0c),
        ("Russian", 0x00, 0x0c),
    ] {
        let menu = read(Some(&format!("com.apple.keylayout.{name}")));
        // The layouts of this computer's own input menu are in the answer too.
        // Here only the requested one counts.
        let layout = KeyboardLayouts::new(menu.current().clone(), Vec::new(), None).unwrap();
        let sent =
            |key, position, modifiers| key_code_to_send(Some(&layout), key, modifiers, position);
        assert_eq!(sent(SyntheticKey::A, 0x00, COMMAND), Ok(a), "{name}");
        assert_eq!(sent(SyntheticKey::A, 0x00, COMMAND_SHIFT), Ok(a), "{name}");
        assert_eq!(sent(SyntheticKey::Q, 0x0c, COMMAND), Ok(q), "{name}");
        assert!(
            matches!(
                sent(SyntheticKey::Q, 0x0c, COMMAND_SHIFT),
                Err(KeyRefusal::Blocked(_))
            ),
            "{name}"
        );
        // The digit row is in one place, with or without Shift.
        assert_eq!(
            sent(SyntheticKey::Digit1, 0x12, COMMAND),
            Ok(0x12),
            "{name}"
        );
    }
}

/// With a layout in use that isn't in the input menu, the copy still answers for
/// the menu's layouts: the French A is the key of the Q in a QWERTY one.
#[test]
fn a_key_is_checked_in_the_layouts_of_this_computers_input_menu() {
    const Q: u16 = 0x0c;
    let person = read(None);
    let sent = |layouts, modifiers| {
        key_code_to_send(Some(layouts), SyntheticKey::Q, modifiers, Q).ok() == Some(Q)
    };
    let own = KeyboardLayouts::new(person.current().clone(), Vec::new(), None).unwrap();
    if !sent(&own, COMMAND) {
        println!("SKIPPED: the layout in use has no Q where a QWERTY one has it");
        return;
    }
    let french = read(Some("com.apple.keylayout.French"));
    assert!(
        matches!(
            key_code_to_send(Some(&french), SyntheticKey::A, COMMAND_SHIFT, 0x00),
            Err(KeyRefusal::Blocked(blocked)) if blocked.reason == "logout"
        ),
        "the French A is Log Out in the layout of the person's menu"
    );
    println!(
        "macOS follows a document's input source: {:?}",
        cerebellum_macos::input_source_follows_document()
    );
}

/// When the preference exists it must name the current layout. A fresh Mac
/// may not have it yet; each shortcut then needs a fresh read by the copy.
#[test]
fn the_identifier_read_in_this_process_names_the_current_layout() {
    let reads = 20;
    let started = Instant::now();
    let identifiers: Vec<_> = (0..reads)
        .map(|_| cerebellum_macos::keyboard_layout_identifier())
        .collect();
    println!("identifier read took {:?}", started.elapsed() / reads);
    if cerebellum_macos::test_support::has_saved_keyboard_layout() {
        let identifier = identifiers[0].as_deref().expect("macOS names the layout");
        assert!(read(Some(identifier)) == read(None), "{identifier}");
    } else {
        assert!(identifiers.iter().all(Option::is_none));
        let first = read(None);
        assert!(first == read(None), "two fresh layout readers disagree");
    }

    let binary = Path::new(env!("CARGO_BIN_EXE_ck-cerebellum"));
    let identity = cerebellum_macos::installed_image_identity(binary).expect("the built binary");
    let unknown = keyboard_layouts_from_copy(
        binary,
        &identity,
        Some("com.example.no-such-layout"),
        Instant::now() + Duration::from_secs(30),
        &mut |_| {},
    );
    assert_eq!(unknown, None);
}

#[test]
fn the_list_of_window_owners_names_other_programs_or_isn_t_there_at_all() {
    let Some(owners) = cerebellum_macos::window_owners() else {
        println!("no window list: there is no login session");
        return;
    };
    assert!(owners.iter().all(|(pid, _)| *pid != std::process::id()));
    assert!(
        owners.iter().any(|(_, name)| !name.is_empty()),
        "{owners:?}"
    );
}

#[test]
fn the_window_list_answers_for_every_layer_or_not_at_all() {
    let started = Instant::now();
    let layers = cerebellum_macos::on_screen_window_layers(std::process::id());
    println!("window layers {layers:?} took {:?}", started.elapsed());
    // This process shows no window. Without a login session there is no list.
    assert!(layers.is_none_or(|layers| layers.is_empty()));
}
