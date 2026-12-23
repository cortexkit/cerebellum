//! The keyboard layouts, read through a copy of the real module binary from a
//! worker thread of a process without a window, as a running module reads it.

use std::io::Read;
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
    let layout = keyboard_layouts_from_copy(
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
    let unknown = keyboard_layouts_from_copy(
        binary,
        &identity,
        Some("com.example.no-such-layout"),
        Instant::now() + Duration::from_secs(30),
    );
    assert_eq!(unknown, None);
}

/// Which part of a start takes its time. The guardian's part lasts until it has
/// exited, and the copy runs from shortly before that: a slow exit of the
/// guardian makes the copy look quick. Run it on a busy computer too.
#[test]
#[ignore = "measurement; prints latencies"]
fn where_the_time_of_a_start_goes() {
    const STARTS: usize = 50;
    let binary = Path::new(env!("CARGO_BIN_EXE_ck-cerebellum"));
    let mut parts = [
        "spawn and fork",
        "signature check",
        "guardian's wait",
        "copy's first byte",
        "rest and exit",
    ]
    .map(|part| (part, Vec::new()));
    let mut unreleased = Vec::new();
    for _ in 0..STARTS {
        let mut last = Instant::now();
        let deadline = last + Duration::from_secs(30);
        let mut took = Vec::new();
        let mut part_ends = || took.push(std::mem::replace(&mut last, Instant::now()).elapsed());
        let (child, mut output) = cerebellum_macos::spawn_barred_stdout_until(
            binary,
            "--keyboard-layout-copy".into(),
            deadline,
        )
        .expect("the copy is created");
        part_ends();
        cerebellum_macos::executed_image_identity(child.generation().pid).expect("its signature");
        part_ends();
        let released = child.release();
        part_ends();
        match released {
            Ok(mut child) => {
                output.set_nonblocking(false).unwrap();
                output.read_exact(&mut [0]).expect("the copy answers");
                part_ends();
                output.read_to_end(&mut Vec::new()).unwrap();
                assert_eq!(child.exit_status_until(deadline), Some(0));
                part_ends();
            }
            Err(error) => unreleased.push(error),
        }
        for ((_, all), took) in parts.iter_mut().zip(took) {
            all.push(took);
        }
    }
    for (part, mut took) in parts {
        took.sort();
        let at = |share: usize| took.get((took.len().max(1) - 1) * share / 100);
        println!(
            "{part}: median {:?}, 90% {:?}, longest {:?}",
            at(50),
            at(90),
            at(100)
        );
    }
    println!(
        "not released: {} of {STARTS} {unreleased:?}",
        unreleased.len()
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
