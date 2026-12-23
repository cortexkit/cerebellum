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

/// The layout of Apple's Pinyin input method without Command.
const PINYIN: Characters = [
    [
        "·1234567890-=",
        "qwertyuiop【】、",
        "asdfghjkl；'",
        "zxcvbnm，。/",
        "§",
    ],
    [
        "～！@#¥%…&*（）—+",
        "QWERTYUIOP「」｜",
        "ASDFGHJKL：\"",
        "ZXCVBNM《》？",
        "±",
    ],
];
/// And that of its two-set Korean one.
const HANGUL: Characters = [
    [
        "₩1234567890-=",
        "ㅂㅈㄷㄱㅅㅛㅕㅑㅐㅔ[]\\",
        "ㅁㄴㅇㄹㅎㅗㅓㅏㅣ;'",
        "ㅋㅌㅊㅍㅠㅜㅡ,./",
        "§",
    ],
    [
        "~!@#$%^&*()_+",
        "ㅃㅉㄸㄲㅆㅛㅕㅑㅒㅖ{}|",
        "ㅁㄴㅇㄹㅎㅗㅓㅏㅣ:\"",
        "ㅋㅌㅊㅍㅠㅜㅡ<>?",
        "±",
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

/// An input menu with only this layout.
fn only(layout: KeyboardLayout) -> KeyboardLayouts {
    KeyboardLayouts::new(layout, Vec::new(), None).unwrap()
}

/// An input menu with these layouts, the first of which is in use.
fn menu(names: &[&str], follows_document: Option<bool>) -> KeyboardLayouts {
    let all: Vec<_> = names.iter().map(|name| named(name).unwrap()).collect();
    KeyboardLayouts::new(all[0].clone(), all, follows_document).unwrap()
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
    sent_with(named(layout).map(only).as_ref(), modifiers, key)
}

fn sent_with(
    layouts: Option<&KeyboardLayouts>,
    modifiers: &str,
    key: SyntheticKey,
) -> Result<u16, &'static str> {
    key_code_to_send(layouts, key, held(modifiers), position(key)).map_err(KeyRefusal::reason)
}

/// Switching to a document's layout can come after the layout was read and
/// before the application reads its key, so the key may be no forbidden
/// shortcut in any layout of the menu, whatever is in use and whatever is set.
#[test]
fn a_key_that_is_a_forbidden_shortcut_in_another_layout_of_the_menu_is_refused() {
    for follows in [Some(false), Some(true), None] {
        let us_first = menu(&["US", "French", "Dvorak"], follows);
        for (modifiers, key, reason) in [
            // French has its Q where US has the A.
            ("command shift", A, "logout"),
            ("command option shift", A, "logout"),
            ("command control", A, "lock"),
            // And Dvorak where US has the X.
            ("command shift", X, "logout"),
            ("command control", X, "lock"),
        ] {
            assert_eq!(
                sent_with(Some(&us_first), modifiers, key),
                Err(reason),
                "{modifiers} {key:?}"
            );
        }
        // French types its A with the key that is Q in the US layout.
        let french_first = menu(&["French", "US"], follows);
        assert_eq!(
            sent_with(Some(&french_first), "command shift", A),
            Err("logout")
        );
        // The same key in every layout, with the same harmless meaning.
        assert_eq!(sent_with(Some(&french_first), "command shift", S), Ok(0x01));
    }
}

/// Command-A can quit the application when the layout changes under it.
#[test]
fn a_shortcut_whose_key_differs_is_refused_while_macos_switches_the_layout() {
    for follows in [Some(true), None] {
        let layouts = menu(&["US", "French"], follows);
        for modifiers in [
            "command",
            "option",
            "control",
            "command option",
            "command shift",
        ] {
            assert_eq!(
                sent_with(Some(&layouts), modifiers, Z),
                Err(LAYOUT_MAY_SWITCH),
                "{modifiers}"
            );
            assert_eq!(sent_with(Some(&layouts), modifiers, S), Ok(0x01));
        }
        assert_eq!(
            sent_with(Some(&layouts), "command", A),
            Err(LAYOUT_MAY_SWITCH)
        );
        // Text is not a shortcut, and an arrow is one key everywhere.
        for modifiers in ["", "shift"] {
            assert_eq!(sent_with(Some(&layouts), modifiers, A), Ok(0x00));
        }
        assert_eq!(
            key_code_to_send(Some(&layouts), LeftArrow, held("command"), 0x7b),
            Ok(0x7b)
        );
        // With Command, both of these type the same Latin letters.
        let agreeing = menu(&["US", "Dvorak - QWERTY ⌘", "Russian"], follows);
        assert_eq!(sent_with(Some(&agreeing), "command", A), Ok(0x00));
    }
    let person_switches = menu(&["US", "French"], Some(false));
    assert_eq!(sent_with(Some(&person_switches), "command", A), Ok(0x00));
}

/// A layout for another script that still gives Control its Latin letters.
#[test]
fn a_shortcut_with_control_is_compared_by_the_control_character() {
    let mut greek = layout(&RUSSIAN, &US);
    let us = layout(&US, &US);
    let control = 8 * KEY_CODES..9 * KEY_CODES;
    greek.characters[control.clone()].copy_from_slice(&us.characters[control]);
    let layouts = KeyboardLayouts::new(us.clone(), vec![us, greek], Some(true)).unwrap();
    assert_eq!(sent_with(Some(&layouts), "control", C), Ok(0x08));
    assert_eq!(
        sent_with(Some(&layouts), "option", C),
        Err(LAYOUT_MAY_SWITCH)
    );
}

#[test]
fn a_layout_outside_the_menu_counts_and_more_than_sixteen_are_not_read() {
    let numbered =
        |first: u16| KeyboardLayout::from_characters(vec![first; STATES * KEY_CODES]).unwrap();
    let us = named("US").unwrap();
    let french = named("French").unwrap();
    // An input method can use a layout that is not in the menu.
    let hidden = KeyboardLayouts::new(us, vec![french], Some(false)).unwrap();
    assert_eq!(sent_with(Some(&hidden), "command shift", A), Err("logout"));
    let sixteen: Vec<_> = (1..=16).map(numbered).collect();
    assert!(KeyboardLayouts::new(numbered(1), sixteen.clone(), None).is_some());
    assert!(KeyboardLayouts::new(numbered(17), sixteen, None).is_none());
}

/// What macOS ships for its input methods. Apple's own US layout ignores Shift
/// while Command is down, and those of the input methods don't.
fn input_method_layouts() -> Option<Vec<KeyboardLayout>> {
    Some(vec![
        layout(&US, &[US[0], US[0]]),
        layout(&PINYIN, &US),
        layout(&HANGUL, &[US[0], US[0]]),
    ])
}

/// macOS can give an application back its last input source as it comes to the
/// front. Pinyin types with a QWERTY layout, where the French A is the Q.
#[test]
fn a_shortcut_is_checked_in_the_layouts_of_an_input_method_in_the_menu() {
    for follows in [Some(false), Some(true), None] {
        let french = menu(&["French"], follows);
        assert_eq!(sent_with(Some(&french), "command shift", A), Ok(0x0c));
        assert_eq!(sent_with(Some(&french), "command", A), Ok(0x0c));
        // A menu that can't be read may have one.
        for in_menu in [Some(true), None] {
            let with_pinyin = french
                .clone()
                .with_input_methods(in_menu, input_method_layouts)
                .unwrap();
            let sent = |modifiers, key| sent_with(Some(&with_pinyin), modifiers, key);
            assert_eq!(sent("command shift", A), Err("logout"));
            assert_eq!(sent("command control", A), Err("lock"));
            // Command-Q would quit the application.
            let quits = if follows == Some(false) {
                Ok(0x0c)
            } else {
                Err(LAYOUT_MAY_SWITCH)
            };
            assert_eq!(sent("command", A), quits);
            assert_eq!(sent("command shift", S), Ok(0x01));
            assert_eq!(sent("", A), Ok(0x0c));
        }
    }
}

#[test]
fn an_input_method_whose_layouts_are_unreadable_leaves_no_layouts() {
    let numbered = |count: u16| -> Vec<_> {
        (0..count)
            .map(|first| KeyboardLayout::from_characters(vec![first; STATES * KEY_CODES]).unwrap())
            .collect()
    };
    let most = KeyboardLayouts::INPUT_METHOD_MAXIMUM as u16;
    for in_menu in [Some(true), None] {
        for (read, readable) in [
            (None, false),
            (Some(Vec::new()), false),
            (Some(numbered(most + 1)), false),
            (Some(numbered(most)), true),
        ] {
            let layouts = menu(&["French"], None).with_input_methods(in_menu, || read);
            assert_eq!(layouts.is_some(), readable);
        }
    }
}

#[test]
fn nobody_loses_a_shortcut_by_the_layouts_of_input_methods_that_agree() {
    let person = layout(&US, &[US[0], US[0]]);
    let person = KeyboardLayouts::new(person.clone(), vec![person], Some(true)).unwrap();
    let without = person
        .clone()
        .with_input_methods(Some(false), || panic!("there is nothing to read them for"))
        .unwrap();
    assert_eq!(without, person);
    let with = person
        .clone()
        .with_input_methods(Some(true), input_method_layouts)
        .unwrap();
    assert_eq!(with.layouts.len(), 3, "the US layout is there already");
    for (key, _) in CHARACTER_KEYS {
        for modifiers in [
            "",
            "shift",
            "command",
            "command shift",
            "command option",
            "command control",
            "option",
            "control",
            "control shift",
        ] {
            assert_eq!(
                sent_with(Some(&with), modifiers, *key),
                sent_with(Some(&person), modifiers, *key),
                "{modifiers} {key:?}"
            );
        }
    }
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
                    key_code_to_send(layout.clone().map(only).as_ref(), key, modifiers, 0x7f),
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
        let layouts = only(layout.clone());
        for (modifiers, listed) in listed_chords() {
            let Some(letter) = key_character(listed) else {
                continue;
            };
            for (key, _) in CHARACTER_KEYS {
                match key_code_to_send(Some(&layouts), *key, modifiers, position(*key)) {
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
    let layouts = only(layout(&without_a, &without_a));
    let sent = |modifiers| sent_with(Some(&layouts), modifiers, A);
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
    let custom = only(custom);
    let sent = |modifiers, key| sent_with(Some(&custom), modifiers, key);
    assert_eq!(sent("command option", Grave), Err("force_quit"));
    assert_eq!(sent("command shift", Section), Err("empty_trash"));
    assert_eq!(sent("command", Grave), Ok(position(Grave)));
}

#[test]
fn the_layouts_survive_their_wire_form_and_nothing_else_is_read_as_them() {
    for (names, follows, stored) in [
        (&["French"][..], Some(false), 0),
        (&["Dvorak", "US", "French"], Some(true), 1),
        // A setting that can't be read counts as on.
        (&["US", "French"], None, 1),
    ] {
        for layouts in [
            menu(names, follows),
            menu(names, follows)
                .with_input_methods(Some(true), || Some(vec![layout(&HANGUL, &US)]))
                .unwrap(),
        ] {
            let bytes = layouts.encode();
            let start = &bytes[..KeyboardLayouts::START_LENGTH];
            assert_eq!(
                start[HEADER.len()..],
                [layouts.layouts.len() as u8, names.len() as u8, 0, stored]
            );
            assert_eq!(KeyboardLayouts::encoded_length(start), Some(bytes.len()));
            assert_eq!(KeyboardLayouts::decode(&bytes), Some(layouts));
            for damaged in [
                &bytes[..bytes.len() - 2],
                &bytes[..bytes.len() - 1],
                &bytes[1..],
                &[bytes.clone(), vec![0]].concat(),
                b"",
            ] {
                assert_eq!(KeyboardLayouts::decode(damaged), None);
            }
        }
    }
    let start = |rest: [u8; 4]| KeyboardLayouts::encoded_length(&[&HEADER[..], &rest].concat());
    assert_eq!(start([16, 16, 15, 1]), Some(8 + 16 * 4096));
    assert_eq!(start([64, 16, 0, 0]), Some(8 + 64 * 4096));
    // No layout, too many of the menu, too many for input methods, more in the
    // menu than there are, a current one that isn't in the menu, and no yes or no.
    for wrong in [
        [0, 0, 0, 0],
        [17, 17, 0, 0],
        [50, 1, 0, 0],
        [1, 2, 0, 0],
        [3, 2, 2, 0],
        [2, 2, 1, 2],
    ] {
        assert_eq!(start(wrong), None, "{wrong:?}");
    }
}
