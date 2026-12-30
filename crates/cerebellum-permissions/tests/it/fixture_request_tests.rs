use std::ffi::{OsStr, OsString};
use std::path::Path;

use crate::fixture_request::{allowed, review_inputs, REVIEW_INPUTS, TEST_INPUTS};

const COMMANDS: &str = "CEREBELLUM_APP_COMMANDS_REVIEW_REVISION";
const MAIL: &str = "CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION";
const PRIVATE_INPUT: &str = "CEREBELLUM_PRIVATE_INPUT_ROUTE_REVIEW_REVISION";

fn script() -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(REVIEW_INPUTS)).unwrap()
}

fn debug_with(inputs: &[(&str, &str)]) -> bool {
    let inputs = inputs
        .iter()
        .map(|(name, value)| (*name, Some(OsStr::new(value))));
    allowed(Some("debug"), Some("0"), inputs).is_ok()
}

#[test]
fn only_an_unoptimized_development_build_gets_the_fixtures() {
    for (profile, level, expected) in [
        (Some("debug"), Some("0"), true),
        (Some("debug"), Some("1"), false),
        (Some("debug"), Some("s"), false),
        (Some("release"), Some("0"), false),
        (Some("release"), Some("3"), false),
        (None, Some("0"), false),
        (Some("debug"), None, false),
        (Some("test"), Some("0"), false),
    ] {
        let unset = [(COMMANDS, None), (MAIL, Some(OsStr::new("")))];
        let decision = allowed(profile, level, unset);
        assert_eq!(decision.is_ok(), expected, "{profile:?} {level:?}");
    }
}

#[test]
fn only_the_exact_test_values_leave_the_fixtures_on() {
    assert!(debug_with(&[]));
    for (key, value) in TEST_INPUTS {
        assert!(debug_with(&[(key, value)]), "{key}={value}");
        assert!(allowed(Some("release"), Some("0"), [(key, Some(OsStr::new(value)))]).is_err());
        assert!(
            !debug_with(&[
                (key, value),
                (PRIVATE_INPUT, "private-input-route-review/v1@b3f42392")
            ]),
            "{key} beside a real review"
        );
        for wrong in [
            format!("{value} "),
            format!("{value}x"),
            value[1..].to_owned(),
            value.to_uppercase(),
            " ".to_owned(),
            "x-review/v1@0123abc".to_owned(),
        ] {
            assert!(!debug_with(&[(key, &wrong)]), "{key}={wrong:?}");
        }
        assert!(!debug_with(&[(PRIVATE_INPUT, value)]), "{value}");
    }
    assert!(debug_with(&[
        (COMMANDS, "app-commands-ci"),
        (MAIL, "mail-address-ci")
    ]));
    for (key, value) in [
        (COMMANDS, "mail-address-ci"),
        (MAIL, "app-commands-ci"),
        (COMMANDS, "desk-check-only/ci"),
        (
            "CEREBELLUM_LINUX_USER_BROWSER_REVIEW_REVISION",
            "windows-user-browser-review-test",
        ),
        // The check programs for a real desk name their commit here.
        (
            "CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION",
            "desk-check-only/12345678",
        ),
        ("CEREBELLUM_REVIEW_COPY_DRIVER", "agent"),
    ] {
        assert!(!debug_with(&[(key, value)]), "{key}={value}");
    }
}

#[test]
fn a_value_that_is_no_text_turns_the_fixtures_off() {
    #[cfg(unix)]
    let broken: OsString = std::os::unix::ffi::OsStringExt::from_vec(vec![0xff]);
    #[cfg(windows)]
    let broken: OsString = std::os::windows::ffi::OsStringExt::from_wide(&[0xd800]);
    let inputs = [(COMMANDS, Some(broken.as_os_str()))];
    assert!(allowed(Some("debug"), Some("0"), inputs).is_err());
}

#[test]
fn the_release_script_names_every_input_once() {
    let script = script();
    let names = review_inputs(&script).unwrap();
    for key in [
        COMMANDS,
        MAIL,
        PRIVATE_INPUT,
        "CEREBELLUM_REVIEW_COPY_DRIVER",
    ] {
        assert!(names.contains(&key), "{key}");
    }
    for (key, _) in TEST_INPUTS {
        assert!(names.contains(&key), "{key}");
    }

    let line = format!("  {COMMANDS}\n");
    assert!(script.contains(&line));
    for (case, changed) in [
        (
            "no declaration",
            script.replace("readonly ATTESTATIONS=(", "readonly OTHER=("),
        ),
        (
            "a second declaration",
            format!("{script}\nATTESTATIONS+=(CEREBELLUM_X)\n"),
        ),
        (
            "another form",
            script.replace("readonly ATTESTATIONS=(", "ATTESTATIONS=("),
        ),
        ("a name twice", script.replace(&line, &line.repeat(2))),
        ("a name missing", script.replace(&line, "")),
        ("an expansion", script.replace(&line, "  $(cat names)\n")),
        (
            "two on a line",
            script.replace(&line, "  CEREBELLUM_A CEREBELLUM_B\n"),
        ),
        (
            "a comment after a name",
            script.replace(&line, "  CEREBELLUM_A # why\n"),
        ),
        ("an empty list", "readonly ATTESTATIONS=(\n)\n".to_owned()),
        (
            "no end",
            "readonly ATTESTATIONS=(\n  CEREBELLUM_A\n".to_owned(),
        ),
    ] {
        assert!(review_inputs(&changed).is_err(), "{case}");
    }
}
