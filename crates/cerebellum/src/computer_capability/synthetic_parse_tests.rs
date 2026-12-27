use super::*;

const ALL_SYNTHETIC_KEYS: [SyntheticKey; 101] = [
    SyntheticKey::A,
    SyntheticKey::S,
    SyntheticKey::D,
    SyntheticKey::F,
    SyntheticKey::H,
    SyntheticKey::G,
    SyntheticKey::Z,
    SyntheticKey::X,
    SyntheticKey::C,
    SyntheticKey::V,
    SyntheticKey::Section,
    SyntheticKey::B,
    SyntheticKey::Q,
    SyntheticKey::W,
    SyntheticKey::E,
    SyntheticKey::R,
    SyntheticKey::Y,
    SyntheticKey::T,
    SyntheticKey::Digit1,
    SyntheticKey::Digit2,
    SyntheticKey::Digit3,
    SyntheticKey::Digit4,
    SyntheticKey::Digit5,
    SyntheticKey::Digit6,
    SyntheticKey::Digit7,
    SyntheticKey::Digit8,
    SyntheticKey::Digit9,
    SyntheticKey::Digit0,
    SyntheticKey::Equal,
    SyntheticKey::Minus,
    SyntheticKey::RightBracket,
    SyntheticKey::O,
    SyntheticKey::U,
    SyntheticKey::LeftBracket,
    SyntheticKey::I,
    SyntheticKey::P,
    SyntheticKey::Return,
    SyntheticKey::L,
    SyntheticKey::J,
    SyntheticKey::Quote,
    SyntheticKey::K,
    SyntheticKey::Semicolon,
    SyntheticKey::Backslash,
    SyntheticKey::Comma,
    SyntheticKey::Slash,
    SyntheticKey::N,
    SyntheticKey::M,
    SyntheticKey::Period,
    SyntheticKey::Tab,
    SyntheticKey::Space,
    SyntheticKey::Grave,
    SyntheticKey::Backspace,
    SyntheticKey::Escape,
    SyntheticKey::F1,
    SyntheticKey::F2,
    SyntheticKey::F3,
    SyntheticKey::F4,
    SyntheticKey::F5,
    SyntheticKey::F6,
    SyntheticKey::F7,
    SyntheticKey::F8,
    SyntheticKey::F9,
    SyntheticKey::F10,
    SyntheticKey::F11,
    SyntheticKey::F12,
    SyntheticKey::F13,
    SyntheticKey::F14,
    SyntheticKey::F15,
    SyntheticKey::F16,
    SyntheticKey::F17,
    SyntheticKey::F18,
    SyntheticKey::F19,
    SyntheticKey::F20,
    SyntheticKey::KeypadDecimal,
    SyntheticKey::KeypadMultiply,
    SyntheticKey::KeypadPlus,
    SyntheticKey::KeypadClear,
    SyntheticKey::KeypadDivide,
    SyntheticKey::KeypadEnter,
    SyntheticKey::KeypadMinus,
    SyntheticKey::KeypadEqual,
    SyntheticKey::Keypad0,
    SyntheticKey::Keypad1,
    SyntheticKey::Keypad2,
    SyntheticKey::Keypad3,
    SyntheticKey::Keypad4,
    SyntheticKey::Keypad5,
    SyntheticKey::Keypad6,
    SyntheticKey::Keypad7,
    SyntheticKey::Keypad8,
    SyntheticKey::Keypad9,
    SyntheticKey::Help,
    SyntheticKey::Home,
    SyntheticKey::PageUp,
    SyntheticKey::ForwardDelete,
    SyntheticKey::End,
    SyntheticKey::PageDown,
    SyntheticKey::LeftArrow,
    SyntheticKey::RightArrow,
    SyntheticKey::DownArrow,
    SyntheticKey::UpArrow,
];

/// Every neutral key is reachable from the wire.
///
/// synthetic_key_from_wire matches on a string, so it needs a catch-all and
/// a key added to the enum compiles fine while being unreachable by any
/// caller. The exhaustive match BELOW is the fence the parser cannot be:
/// a new variant fails to compile here, which is what the parser's own doc
/// promises and cannot deliver on its own.
#[test]
fn every_neutral_key_is_reachable_from_a_wire_name() {
    fn wire_name(key: SyntheticKey) -> &'static str {
        match key {
            SyntheticKey::A => "a",
            SyntheticKey::S => "s",
            SyntheticKey::D => "d",
            SyntheticKey::F => "f",
            SyntheticKey::H => "h",
            SyntheticKey::G => "g",
            SyntheticKey::Z => "z",
            SyntheticKey::X => "x",
            SyntheticKey::C => "c",
            SyntheticKey::V => "v",
            SyntheticKey::Section => "section",
            SyntheticKey::B => "b",
            SyntheticKey::Q => "q",
            SyntheticKey::W => "w",
            SyntheticKey::E => "e",
            SyntheticKey::R => "r",
            SyntheticKey::Y => "y",
            SyntheticKey::T => "t",
            SyntheticKey::Digit1 => "digit1",
            SyntheticKey::Digit2 => "digit2",
            SyntheticKey::Digit3 => "digit3",
            SyntheticKey::Digit4 => "digit4",
            SyntheticKey::Digit5 => "digit5",
            SyntheticKey::Digit6 => "digit6",
            SyntheticKey::Digit7 => "digit7",
            SyntheticKey::Digit8 => "digit8",
            SyntheticKey::Digit9 => "digit9",
            SyntheticKey::Digit0 => "digit0",
            SyntheticKey::Equal => "equal",
            SyntheticKey::Minus => "minus",
            SyntheticKey::RightBracket => "right_bracket",
            SyntheticKey::O => "o",
            SyntheticKey::U => "u",
            SyntheticKey::LeftBracket => "left_bracket",
            SyntheticKey::I => "i",
            SyntheticKey::P => "p",
            SyntheticKey::Return => "return",
            SyntheticKey::L => "l",
            SyntheticKey::J => "j",
            SyntheticKey::Quote => "quote",
            SyntheticKey::K => "k",
            SyntheticKey::Semicolon => "semicolon",
            SyntheticKey::Backslash => "backslash",
            SyntheticKey::Comma => "comma",
            SyntheticKey::Slash => "slash",
            SyntheticKey::N => "n",
            SyntheticKey::M => "m",
            SyntheticKey::Period => "period",
            SyntheticKey::Tab => "tab",
            SyntheticKey::Space => "space",
            SyntheticKey::Grave => "grave",
            SyntheticKey::Backspace => "backspace",
            SyntheticKey::Escape => "escape",
            SyntheticKey::F1 => "f1",
            SyntheticKey::F2 => "f2",
            SyntheticKey::F3 => "f3",
            SyntheticKey::F4 => "f4",
            SyntheticKey::F5 => "f5",
            SyntheticKey::F6 => "f6",
            SyntheticKey::F7 => "f7",
            SyntheticKey::F8 => "f8",
            SyntheticKey::F9 => "f9",
            SyntheticKey::F10 => "f10",
            SyntheticKey::F11 => "f11",
            SyntheticKey::F12 => "f12",
            SyntheticKey::F13 => "f13",
            SyntheticKey::F14 => "f14",
            SyntheticKey::F15 => "f15",
            SyntheticKey::F16 => "f16",
            SyntheticKey::F17 => "f17",
            SyntheticKey::F18 => "f18",
            SyntheticKey::F19 => "f19",
            SyntheticKey::F20 => "f20",
            SyntheticKey::KeypadDecimal => "keypad_decimal",
            SyntheticKey::KeypadMultiply => "keypad_multiply",
            SyntheticKey::KeypadPlus => "keypad_plus",
            SyntheticKey::KeypadClear => "keypad_clear",
            SyntheticKey::KeypadDivide => "keypad_divide",
            SyntheticKey::KeypadEnter => "keypad_enter",
            SyntheticKey::KeypadMinus => "keypad_minus",
            SyntheticKey::KeypadEqual => "keypad_equal",
            SyntheticKey::Keypad0 => "keypad0",
            SyntheticKey::Keypad1 => "keypad1",
            SyntheticKey::Keypad2 => "keypad2",
            SyntheticKey::Keypad3 => "keypad3",
            SyntheticKey::Keypad4 => "keypad4",
            SyntheticKey::Keypad5 => "keypad5",
            SyntheticKey::Keypad6 => "keypad6",
            SyntheticKey::Keypad7 => "keypad7",
            SyntheticKey::Keypad8 => "keypad8",
            SyntheticKey::Keypad9 => "keypad9",
            SyntheticKey::Help => "help",
            SyntheticKey::Home => "home",
            SyntheticKey::PageUp => "page_up",
            SyntheticKey::ForwardDelete => "forward_delete",
            SyntheticKey::End => "end",
            SyntheticKey::PageDown => "page_down",
            SyntheticKey::LeftArrow => "left_arrow",
            SyntheticKey::RightArrow => "right_arrow",
            SyntheticKey::DownArrow => "down_arrow",
            SyntheticKey::UpArrow => "up_arrow",
        }
    }

    for key in ALL_SYNTHETIC_KEYS {
        let name = wire_name(key);
        assert_eq!(
            super::synthetic_key_from_wire(name),
            Some(key),
            "{name} does not round-trip to the key it names"
        );
    }
}

fn parse(capability: ComputerCapability, arguments: Value) -> Result<ParsedSynthetic, Value> {
    parse_synthetic_request(capability, &arguments)
}

/// Every name in the wire table maps back to a distinct key, and the
/// table itself has no duplicates: two names for one key would be a
/// request either spelling could make with no way to tell them apart.
#[test]
fn the_wire_key_table_is_total_and_duplicate_free() {
    let names = [
        "a",
        "s",
        "d",
        "f",
        "h",
        "g",
        "z",
        "x",
        "c",
        "v",
        "section",
        "b",
        "q",
        "w",
        "e",
        "r",
        "y",
        "t",
        "digit1",
        "digit2",
        "digit3",
        "digit4",
        "digit5",
        "digit6",
        "digit7",
        "digit8",
        "digit9",
        "digit0",
        "equal",
        "minus",
        "right_bracket",
        "o",
        "u",
        "left_bracket",
        "i",
        "p",
        "return",
        "l",
        "j",
        "quote",
        "k",
        "semicolon",
        "backslash",
        "comma",
        "slash",
        "n",
        "m",
        "period",
        "tab",
        "space",
        "grave",
        "backspace",
        "escape",
        "f1",
        "f2",
        "f3",
        "f4",
        "f5",
        "f6",
        "f7",
        "f8",
        "f9",
        "f10",
        "f11",
        "f12",
        "f13",
        "f14",
        "f15",
        "f16",
        "f17",
        "f18",
        "f19",
        "f20",
        "keypad_decimal",
        "keypad_multiply",
        "keypad_plus",
        "keypad_clear",
        "keypad_divide",
        "keypad_enter",
        "keypad_minus",
        "keypad_equal",
        "keypad0",
        "keypad1",
        "keypad2",
        "keypad3",
        "keypad4",
        "keypad5",
        "keypad6",
        "keypad7",
        "keypad8",
        "keypad9",
        "help",
        "home",
        "page_up",
        "forward_delete",
        "end",
        "page_down",
        "left_arrow",
        "right_arrow",
        "down_arrow",
        "up_arrow",
    ];
    let keys: Vec<SyntheticKey> = names
        .iter()
        .map(|name| synthetic_key_from_wire(name).expect("every listed name maps"))
        .collect();
    let mut deduped = keys.clone();
    deduped.sort_by_key(|key| format!("{key:?}"));
    deduped.dedup();
    assert_eq!(keys.len(), deduped.len(), "the table has a duplicate");
    assert_eq!(synthetic_key_from_wire("cmd"), None);
    assert_eq!(synthetic_key_from_wire("S"), None);
}

/// An unknown key name is refused with a remedy naming the accepted
/// spelling when a fixed lookup knows the likely intent, and otherwise
/// saying the name is not a key name and pointing at the tool
/// description's key names. The outcome, field and reason are unchanged,
/// and the reply with its remedy still validates against the
/// `computer.keys` result schema.
#[test]
fn unknown_key_names_get_a_remedy_naming_the_accepted_spelling() {
    for (name, remedy) in [
        ("enter", r#"unknown key "enter"; use "return" instead."#),
        ("down", r#"unknown key "down"; use "down_arrow" instead."#),
        ("up", r#"unknown key "up"; use "up_arrow" instead."#),
        ("left", r#"unknown key "left"; use "left_arrow" instead."#),
        (
            "right",
            r#"unknown key "right"; use "right_arrow" instead."#,
        ),
        ("esc", r#"unknown key "esc"; use "escape" instead."#),
        ("cmd", r#"unknown key "cmd"; use "command" instead."#),
        ("ctrl", r#"unknown key "ctrl"; use "control" instead."#),
        ("alt", r#"unknown key "alt"; use "option" instead."#),
        ("opt", r#"unknown key "opt"; use "option" instead."#),
        (
            "win",
            r#"unknown key "win"; use "windows" instead (Windows only)."#,
        ),
        ("pageup", r#"unknown key "pageup"; use "page_up" instead."#),
        (
            "pagedown",
            r#"unknown key "pagedown"; use "page_down" instead."#,
        ),
        ("del", r#"unknown key "del"; use "forward_delete" instead."#),
        (
            "delete",
            r#"unknown key "delete"; use "forward_delete" instead."#,
        ),
    ] {
        let refusal = parse(
            ComputerCapability::Keys,
            json!({"keys": [name], "target": "editor"}),
        )
        .expect_err("an unknown key name is refused");
        assert_eq!(refusal["outcome"], "invalid_request", "{name}");
        assert_eq!(refusal["field"], "keys", "{name}");
        assert_eq!(refusal["reason"], "unknown_key", "{name}");
        assert_eq!(refusal["remedy"], remedy, "{name}");
        let reply = synthetic_wire_envelope(keystrokes::refused_before_posting(refusal));
        assert_eq!(
            validate_capability_result("computer.keys", &reply),
            Ok(()),
            "{name}: {reply}"
        );
    }
}

/// A name no lookup knows is refused as not a key name, pointing at the
/// tool description's key names rather than guessing.
#[test]
fn unknown_key_names_without_a_suggestion_say_so() {
    for name in ["frobnicate", "page-up"] {
        let refusal = parse(
            ComputerCapability::Keys,
            json!({"keys": [name], "target": "editor"}),
        )
        .expect_err("an unknown key name is refused");
        assert_eq!(refusal["outcome"], "invalid_request", "{name}");
        assert_eq!(refusal["field"], "keys", "{name}");
        assert_eq!(refusal["reason"], "unknown_key", "{name}");
        assert_eq!(
            refusal["remedy"],
            format!(
                r#"unknown key "{name}" is not a key name; use one of the key names in the tool description."#
            ),
            "{name}"
        );
        let reply = synthetic_wire_envelope(keystrokes::refused_before_posting(refusal));
        assert_eq!(
            validate_capability_result("computer.keys", &reply),
            Ok(()),
            "{name}: {reply}"
        );
    }
}

/// The Windows modifier has a neutral representation for Windows lock,
/// but macOS must refuse its wire spelling rather than dropping it.
#[cfg(target_os = "macos")]
#[test]
fn macos_refuses_the_windows_modifier_as_an_unknown_key() {
    let refusal = parse(
        ComputerCapability::Keys,
        json!({"keys": ["windows", "l"], "target": "editor"}),
    )
    .expect_err("macOS has no Windows modifier");
    assert_eq!(refusal["field"], "keys");
    assert_eq!(refusal["reason"], "unknown_key");
}

/// The durable_chord override, asserted at the classification itself:
/// Command escalates, everything else stays compose.
#[test]
fn only_a_command_chord_escalates_to_mutate_durable() {
    let command = SyntheticKeyModifiers {
        command: true,
        ..SyntheticKeyModifiers::NONE
    };
    assert_eq!(chord_action_kind(command), ActionKind::MutateDurable);
    for modifiers in [
        SyntheticKeyModifiers::NONE,
        SyntheticKeyModifiers {
            shift: true,
            ..SyntheticKeyModifiers::NONE
        },
        SyntheticKeyModifiers {
            option: true,
            ..SyntheticKeyModifiers::NONE
        },
        SyntheticKeyModifiers {
            control: true,
            ..SyntheticKeyModifiers::NONE
        },
        SyntheticKeyModifiers {
            shift: true,
            option: true,
            control: true,
            windows: false,
            command: false,
        },
    ] {
        assert_eq!(
            chord_action_kind(modifiers),
            ActionKind::Compose,
            "{modifiers:?} must not escalate"
        );
    }
}

/// A well-formed chord parses into the one key and its modifiers; two
/// named keys are refused rather than served as one chord.
#[test]
fn a_chord_is_modifiers_around_exactly_one_key() {
    let parsed = parse(
        ComputerCapability::Keys,
        json!({"keys": ["command", "shift", "z"], "target": "editor"}),
    )
    .expect("a well-formed chord parses");
    assert_eq!(
        parsed.action,
        SyntheticAction::key_combination(
            SyntheticKey::Z,
            SyntheticKeyModifiers {
                command: true,
                shift: true,
                ..SyntheticKeyModifiers::NONE
            },
        )
    );

    for keys in [
        json!(["a", "b"]),
        json!(["command"]),
        json!([]),
        json!(["not-a-key"]),
    ] {
        assert!(
            parse(
                ComputerCapability::Keys,
                json!({"keys": keys, "target": "editor"})
            )
            .is_err(),
            "{keys} parsed as a chord"
        );
    }
}

/// Text beyond the frozen schema bound and empty text are both refused.
#[test]
fn the_frozen_request_bounds_are_enforced() {
    let long = "a".repeat(4_097);
    assert!(parse(
        ComputerCapability::Type,
        json!({"target": "editor", "text": long}),
    )
    .is_err());
    assert!(
        parse(
            ComputerCapability::Type,
            json!({"target": "editor", "text": ""}),
        )
        .is_err(),
        "an empty type plans no events and must not report success"
    );
}

#[test]
fn paced_type_runtime_limit_counts_unicode_characters() {
    let limit = crate::computer_capability::budgets::TYPE_MAX_CHARACTERS;
    let accepted = "🦀".repeat(limit);
    assert!(parse(
        ComputerCapability::Type,
        json!({"target": "editor", "text": accepted})
    )
    .is_ok());
    let refused = parse(
        ComputerCapability::Type,
        json!({"target": "editor", "text": "🦀".repeat(limit + 1)}),
    )
    .unwrap_err();
    assert_eq!(refused["outcome"], "invalid_request");
    assert_eq!(refused["field"], "text");
    assert_eq!(refused["reason"], "exceeds_maximum");
    assert!(refused["remedy"]
        .as_str()
        .unwrap()
        .contains(&limit.to_string()));
    let reply = synthetic_wire_envelope(refused);
    assert!(
        cerebellum_computer::platform::vocabulary::validate_capability_result(
            "computer.type",
            &reply
        )
        .is_ok()
    );
}

/// An undeclared field is refused as unknown rather than silently
/// dropped: the frozen schemas are closed.
#[test]
fn an_undeclared_field_is_refused_for_each_keystroke_row() {
    for (capability, mut request) in [
        (
            ComputerCapability::Type,
            json!({"target": "editor", "text": "hi"}),
        ),
        (
            ComputerCapability::Keys,
            json!({"keys": ["s"], "target": "editor"}),
        ),
    ] {
        request["speed"] = json!("fast");
        let refusal = parse(capability, request).expect_err("an unknown field must refuse");
        assert_eq!(refusal["field"], "speed");
        assert_eq!(refusal["reason"], "unknown_field");
    }
}
