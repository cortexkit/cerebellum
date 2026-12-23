use super::*;
use crate::platform::blocked_chord::{BlockedKey, BLOCKED_CHORDS};
use SyntheticKey::*;

/// The key codes of the four rows of a keyboard, left to right, and the extra
/// key of a European one.
const ROWS: [&[u16]; 5] = [
    &[
        0x32, 0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1a, 0x1c, 0x19, 0x1d, 0x1b, 0x18,
    ],
    &[
        0x0c, 0x0d, 0x0e, 0x0f, 0x11, 0x10, 0x20, 0x22, 0x1f, 0x23, 0x21, 0x1e, 0x2a,
    ],
    &[
        0x00, 0x01, 0x02, 0x03, 0x05, 0x04, 0x26, 0x28, 0x25, 0x29, 0x27,
    ],
    &[0x06, 0x07, 0x08, 0x09, 0x0b, 0x2d, 0x2e, 0x2b, 0x2f, 0x2c],
    &[0x0a],
];

/// What the rows of [`ROWS`] type, without and with Shift.
type Characters = [[&'static str; 5]; 2];

const US: Characters = [
    [
        "`1234567890-=",
        "qwertyuiop[]\\",
        "asdfghjkl;'",
        "zxcvbnm,./",
        "§",
    ],
    [
        "~!@#$%^&*()_+",
        "QWERTYUIOP{}|",
        "ASDFGHJKL:\"",
        "ZXCVBNM<>?",
        "±",
    ],
];
const FRENCH: Characters = [
    [
        "<&é\"'(§è!çà)-",
        "azertyuiop^$`",
        "qsdfghjklmù",
        "wxcvbn,;:=",
        "@",
    ],
    [
        ">1234567890°_",
        "AZERTYUIOP¨*£",
        "QSDFGHJKLM%",
        "WXCVBN?./+",
        "#",
    ],
];
const BELGIAN: Characters = [
    [
        "@&é\"'(§è!çà)-",
        "azertyuiop^$`",
        "qsdfghjklmù",
        "wxcvbn,;:=",
        "<",
    ],
    [
        "#1234567890°_",
        "AZERTYUIOP¨*£",
        "QSDFGHJKLM%",
        "WXCVBN?./+",
        ">",
    ],
];
const DVORAK: Characters = [
    [
        "`1234567890[]",
        "',.pyfgcrl/=\\",
        "aoeuidhtns-",
        ";qjkxbmwvz",
        "§",
    ],
    [
        "~!@#$%^&*(){}",
        "\"<>PYFGCRL?+|",
        "AOEUIDHTNS_",
        ":QJKXBMWVZ",
        "±",
    ],
];
const RUSSIAN: Characters = [
    [
        "]1234567890-=",
        "йцукенгшщзхъё",
        "фывапролджэ",
        "ячсмитьбю/",
        ">",
    ],
    [
        "[!\"№%:,.;()_+",
        "ЙЦУКЕНГШЩЗХЪЁ",
        "ФЫВАПРОЛДЖЭ",
        "ЯЧСМИТЬБЮ?",
        "<",
    ],
];

/// A layout that types `plain` and, while Command is down, `command`. Option
/// types a sign that no key is named by, and Control a control character.
fn layout(plain: &Characters, command: &Characters) -> KeyboardLayout {
    let mut characters = vec![0; STATES * KEY_CODES];
    for state in 0..STATES {
        let table = if state & 1 != 0 { command } else { plain };
        for (keys, typed) in ROWS.iter().zip(table[state >> 1 & 1]) {
            assert_eq!(keys.len(), typed.chars().count(), "{typed}");
            for (key_code, typed) in keys.iter().zip(typed.chars()) {
                let unit = if state & 4 != 0 {
                    '•' as u16
                } else if state & 8 != 0 && typed.is_ascii_alphabetic() {
                    typed as u16 & 0x1f
                } else {
                    typed as u16
                };
                characters[state * KEY_CODES + usize::from(*key_code)] = unit;
            }
        }
    }
    KeyboardLayout::from_characters(characters).unwrap()
}

fn layouts() -> [(&'static str, Option<KeyboardLayout>); 7] {
    [
        ("US", Some(layout(&US, &US))),
        ("French", Some(layout(&FRENCH, &FRENCH))),
        ("Belgian", Some(layout(&BELGIAN, &BELGIAN))),
        ("Dvorak", Some(layout(&DVORAK, &DVORAK))),
        ("Dvorak - QWERTY ⌘", Some(layout(&DVORAK, &US))),
        ("Russian", Some(layout(&RUSSIAN, &US))),
        ("unreadable", None),
    ]
}

fn named(name: &str) -> Option<KeyboardLayout> {
    let [found] = layouts()
        .into_iter()
        .filter(|(layout, _)| *layout == name)
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    found.1
}

/// Where the key is on a US keyboard.
fn position(key: SyntheticKey) -> u16 {
    let character = key_character(key).expect("a character key");
    ROWS.iter()
        .zip(US[0])
        .find_map(|(keys, typed)| {
            typed
                .chars()
                .position(|typed| typed == character)
                .map(|index| keys[index])
        })
        .unwrap_or_else(|| panic!("{key:?} is on a US keyboard"))
}

fn held(names: &str) -> SyntheticKeyModifiers {
    SyntheticKeyModifiers {
        command: names.contains("command"),
        shift: names.contains("shift"),
        option: names.contains("option"),
        control: names.contains("control"),
        windows: false,
    }
}

fn sent(layout: &str, modifiers: &str, key: SyntheticKey) -> Result<u16, &'static str> {
    key_code_to_send(named(layout).as_ref(), key, held(modifiers), position(key))
        .map_err(KeyRefusal::reason)
}

#[test]
fn command_a_is_sent_with_the_key_that_types_an_a_in_each_layout() {
    for (layout, key_code) in [
        ("US", 0x00),
        ("French", 0x0c),
        ("Belgian", 0x0c),
        ("Dvorak", 0x00),
        ("Dvorak - QWERTY ⌘", 0x00),
        ("Russian", 0x00),
    ] {
        for modifiers in ["command", "command option", "control", "option"] {
            assert_eq!(
                sent(layout, modifiers, A),
                Ok(key_code),
                "{layout} {modifiers}"
            );
        }
    }
}

/// Command changes these two layouts to QWERTY, so the same letter is on
/// another key without it.
#[test]
fn a_letter_is_looked_up_with_the_modifiers_that_are_sent() {
    assert_eq!(sent("Dvorak", "command", C), Ok(0x22));
    assert_eq!(sent("Dvorak - QWERTY ⌘", "", C), Ok(0x22));
    assert_eq!(sent("Dvorak - QWERTY ⌘", "command", C), Ok(0x08));
    assert_eq!(sent("Dvorak - QWERTY ⌘", "command option", C), Ok(0x08));
    // No key types a Latin letter without Command: the position stays.
    assert_eq!(sent("Russian", "", C), Ok(0x08));
    assert_eq!(sent("Russian", "command shift", C), Ok(0x08));
    assert_eq!(sent("French", "command shift", W), Ok(0x06));
}

/// A French keyboard types its digits with Shift. No modifier is added to
/// reach one: the key that has the digit printed is sent.
#[test]
fn a_digit_or_sign_that_needs_shift_keeps_its_position_and_its_modifiers() {
    for layout in ["French", "Belgian"] {
        for modifiers in ["", "command", "shift", "command shift", "command option"] {
            assert_eq!(
                sent(layout, modifiers, Digit1),
                Ok(0x12),
                "{layout} {modifiers}"
            );
        }
        // The slash is typed with Shift on the colon's key.
        assert_eq!(sent(layout, "command", Slash), Ok(0x2c), "{layout}");
        assert_eq!(sent(layout, "command shift", Slash), Ok(0x2f), "{layout}");
    }
    assert_eq!(sent("US", "shift", Digit1), Ok(0x12));
}

fn listed_chords() -> Vec<(SyntheticKeyModifiers, SyntheticKey)> {
    BLOCKED_CHORDS
        .iter()
        .filter(|blocked| blocked.platform == BlockedChordPlatform::MacOs)
        .map(|blocked| {
            let BlockedKey::Synthetic(key) = blocked.key else {
                panic!("a macOS chord names a key");
            };
            (blocked.modifiers, key)
        })
        .collect()
}

#[test]
fn every_listed_shortcut_is_refused_by_name_in_every_layout() {
    for (name, layout) in layouts() {
        for (modifiers, key) in listed_chords() {
            assert!(
                matches!(
                    key_code_to_send(layout.as_ref(), key, modifiers, 0x7f),
                    Err(KeyRefusal::Blocked(_))
                ),
                "{name}: {modifiers:?}+{key:?}"
            );
        }
    }
}

/// Whatever is asked for with the modifiers of a listed shortcut, the key that
/// is sent never types that shortcut's letter.
#[test]
fn no_character_key_is_sent_where_it_types_a_listed_letter() {
    let mut refused_by_position = Vec::new();
    for (name, layout) in layouts() {
        let Some(layout) = layout else { continue };
        for (modifiers, listed) in listed_chords() {
            let Some(letter) = key_character(listed) else {
                continue;
            };
            for (key, _) in CHARACTER_KEYS {
                match key_code_to_send(Some(&layout), *key, modifiers, position(*key)) {
                    Err(_) if *key != listed => refused_by_position.push((name, *key)),
                    Err(_) => {}
                    Ok(key_code) => {
                        for state in [
                            SyntheticKeyModifiers::NONE,
                            held(if modifiers.shift {
                                "command shift"
                            } else {
                                "command"
                            }),
                        ] {
                            assert_ne!(
                                layout
                                    .typed(key_code, state)
                                    .map(|typed| typed.to_ascii_lowercase()),
                                Some(letter),
                                "{name}: {modifiers:?}+{key:?} is sent as key {key_code}"
                            );
                        }
                    }
                }
            }
        }
    }
    // Command turns this layout's Q key into X, and both are checked.
    refused_by_position.dedup();
    assert_eq!(refused_by_position, [("Dvorak - QWERTY ⌘", X)]);
}

/// No key types an A here, so its US position is all there is, and a French
/// keyboard has Q there.
#[test]
fn a_position_that_types_a_listed_letter_is_refused_and_otherwise_sent() {
    let without_a: Characters = FRENCH.map(|rows| {
        rows.map(|row| match row {
            "azertyuiop^$`" => "æzertyuiop^$`",
            "AZERTYUIOP¨*£" => "ÆZERTYUIOP¨*£",
            row => row,
        })
    });
    let layout = layout(&without_a, &without_a);
    let sent = |modifiers| {
        key_code_to_send(Some(&layout), A, held(modifiers), position(A)).map_err(KeyRefusal::reason)
    };
    assert_eq!(sent("command shift"), Err("logout"));
    assert_eq!(sent("command shift option"), Err("logout"));
    assert_eq!(sent("command control"), Err("lock"));
    assert_eq!(sent("command"), Ok(0x00));
}

/// Without a layout the US position could be the key of any other shortcut, so
/// no character is sent with a modifier that makes one.
#[test]
fn an_unreadable_layout_refuses_every_shortcut_with_a_character_key() {
    for (key, _) in CHARACTER_KEYS {
        for modifiers in [
            "command",
            "option",
            "control",
            "control shift",
            "command control",
            "command shift",
            "command option",
            "command option shift",
        ] {
            let refused = sent("unreadable", modifiers, *key).unwrap_err();
            let listed_by_name =
                blocked_chord(held(modifiers), *key, BlockedChordPlatform::MacOs).is_some();
            assert_eq!(
                refused == LAYOUT_UNREADABLE,
                !listed_by_name,
                "{modifiers} {key:?}"
            );
        }
        for modifiers in ["", "shift"] {
            assert_eq!(sent("unreadable", modifiers, *key), Ok(position(*key)));
        }
    }
    // A key that has the same position in every layout needs none.
    for (key, position) in [
        (LeftArrow, 0x7b),
        (Return, 0x24),
        (Escape, 0x35),
        (Tab, 0x30),
        (F5, 0x60),
    ] {
        for modifiers in ["", "command", "command shift", "option", "control"] {
            assert_eq!(
                key_code_to_send(None, key, held(modifiers), position),
                Ok(position),
                "{modifiers} {key:?}"
            );
        }
    }
}

/// A layout somebody made can put Escape or Delete on a character key.
#[test]
fn a_character_key_that_types_escape_or_delete_is_checked_as_that_key() {
    let mut custom = layout(&US, &US);
    for state in 0..STATES {
        custom.characters[state * KEY_CODES + usize::from(position(Grave))] = 0x1b;
        custom.characters[state * KEY_CODES + usize::from(position(Section))] = 0x7f;
    }
    let sent = |modifiers, key| {
        key_code_to_send(Some(&custom), key, held(modifiers), position(key))
            .map_err(KeyRefusal::reason)
    };
    assert_eq!(sent("command option", Grave), Err("force_quit"));
    assert_eq!(sent("command shift", Section), Err("empty_trash"));
    assert_eq!(sent("command", Grave), Ok(position(Grave)));
}

#[test]
fn a_layout_survives_its_wire_form_and_nothing_else_is_read_as_one() {
    let french = named("French").unwrap();
    let bytes = french.encode();
    assert_eq!(bytes.len(), KeyboardLayout::ENCODED_LENGTH);
    assert_eq!(KeyboardLayout::decode(&bytes), Some(french));
    assert_eq!(KeyboardLayout::decode(&bytes[..bytes.len() - 2]), None);
    assert_eq!(KeyboardLayout::decode(&bytes[..bytes.len() - 1]), None);
    assert_eq!(KeyboardLayout::decode(&bytes[1..]), None);
    assert_eq!(KeyboardLayout::decode(b""), None);
}
