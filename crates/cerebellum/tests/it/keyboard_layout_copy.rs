//! The keyboard layout, read through a copy of the real module binary from a
//! worker thread of a process without a window, as a running module reads it.

use std::path::Path;
use std::time::{Duration, Instant};

use cerebellum::keyboard_layout_from_copy;
use cerebellum_computer::platform::key_layout::{key_code_to_send, KeyRefusal, KeyboardLayout};
use cerebellum_computer::platform::{SyntheticKey, SyntheticKeyModifiers};

const COMMAND: SyntheticKeyModifiers = SyntheticKeyModifiers {
    command: true,
    ..SyntheticKeyModifiers::NONE
};
const COMMAND_SHIFT: SyntheticKeyModifiers = SyntheticKeyModifiers {
    shift: true,
    ..COMMAND
};

fn read(identifier: Option<&str>) -> KeyboardLayout {
    let binary = Path::new(env!("CARGO_BIN_EXE_ck-cerebellum"));
    let identity = cerebellum_macos::installed_image_identity(binary).expect("the built binary");
    let started = Instant::now();
    let layout = keyboard_layout_from_copy(
        binary,
        &identity,
        identifier,
        started + Duration::from_secs(30),
    )
    .unwrap_or_else(|| panic!("the copy answers for {identifier:?}"));
    println!("layout read {identifier:?} took {:?}", started.elapsed());
    layout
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
        let layout = read(Some(&format!("com.apple.keylayout.{name}")));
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

/// The setting that names the layout is read in this process, for each
/// shortcut, so it has to name the layout that macOS uses now.
#[test]
fn the_identifier_read_in_this_process_names_the_current_layout() {
    let reads = 20;
    let started = Instant::now();
    let identifiers: Vec<_> = (0..reads)
        .map(|_| cerebellum_macos::keyboard_layout_identifier())
        .collect();
    println!("identifier read took {:?}", started.elapsed() / reads);
    let identifier = identifiers[0].as_deref().expect("macOS names the layout");
    assert!(read(Some(identifier)) == read(None), "{identifier}");

    let binary = Path::new(env!("CARGO_BIN_EXE_ck-cerebellum"));
    let identity = cerebellum_macos::installed_image_identity(binary).expect("the built binary");
    let unknown = keyboard_layout_from_copy(
        binary,
        &identity,
        Some("com.example.no-such-layout"),
        Instant::now() + Duration::from_secs(30),
    );
    assert_eq!(unknown, None);
}

#[test]
fn the_window_list_answers_for_every_layer_or_not_at_all() {
    let started = Instant::now();
    let layers = cerebellum_macos::on_screen_window_layers(std::process::id());
    println!("window layers {layers:?} took {:?}", started.elapsed());
    // This process shows no window. Without a login session there is no list.
    assert!(layers.is_none_or(|layers| layers.is_empty()));
}
