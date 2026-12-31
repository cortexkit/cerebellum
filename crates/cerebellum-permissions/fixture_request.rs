//! Decide whether another crate's tests get this crate's fixtures.
//!
//! The feature `test-support` only asks for them. Cargo turns it on for every
//! example and release check of `cerebellum` as well, because it takes features
//! from development dependencies there too. So a build has the fixtures only if
//! it is an unoptimized development build that no real review key enters.

use std::ffi::OsStr;

/// Lists the names of all review inputs.
pub const REVIEW_INPUTS: &str = "../../scripts/release/clean-env.sh";

/// The only values of a review input that leave the fixtures on: those that the
/// test workflows set, each for its own input alone.
pub const TEST_INPUTS: [(&str, &str); 21] = [
    (
        "CEREBELLUM_TAKEOVER_TIMED_APPROVAL_REVIEW_REVISION",
        "takeover-timed-approval-ci",
    ),
    (
        "CEREBELLUM_PERMISSION_NOTICE_REVIEW_REVISION",
        "permission-notice-ci",
    ),
    (
        "CEREBELLUM_ABILITY_PACKAGE_HOST_REVIEW_REVISION",
        "ability-package-host-ci",
    ),
    ("CEREBELLUM_APP_COMMANDS_REVIEW_REVISION", "app-commands-ci"),
    ("CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION", "mail-address-ci"),
    ("CEREBELLUM_NOTES_REVIEW_REVISION", "desk-check-only/ci"),
    (
        "CEREBELLUM_ORGANIZER_CHANGES_REVIEW_REVISION",
        "organizer-changes-ci",
    ),
    (
        "CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION",
        "desk-check-only/ci",
    ),
    (
        "CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION",
        "photoshop-export-ci",
    ),
    (
        "CEREBELLUM_WINDOWS_AGENT_BROWSER_REVIEW_REVISION",
        "windows-browser-ci",
    ),
    // Windows desktop actions, in the tests on a hosted Windows machine.
    (
        "CEREBELLUM_WINDOWS_APP_IDENTITY_REVIEW_REVISION",
        "desk-check-only/ci",
    ),
    (
        "CEREBELLUM_WINDOWS_APP_LAUNCH_REVIEW_REVISION",
        "desk-check-only/ci",
    ),
    (
        "CEREBELLUM_WINDOWS_APP_STATE_REVIEW_REVISION",
        "desk-check-only/ci",
    ),
    (
        "CEREBELLUM_WINDOWS_CAPTURE_REVIEW_REVISION",
        "desk-check-only/ci",
    ),
    (
        "CEREBELLUM_WINDOWS_ELEMENT_ADDRESSED_REVIEW_REVISION",
        "desk-check-only/ci",
    ),
    (
        "CEREBELLUM_WINDOWS_FRONTING_REVIEW_REVISION",
        "desk-check-only/ci",
    ),
    (
        "CEREBELLUM_WINDOWS_INPUT_BRACKET_REVIEW_REVISION",
        "desk-check-only/ci",
    ),
    (
        "CEREBELLUM_WINDOWS_TAKEOVER_REVIEW_REVISION",
        "desk-check-only/ci",
    ),
    // The handoff of the person's own Chrome, in the tests on hosted machines.
    (
        "CEREBELLUM_WINDOWS_USER_BROWSER_REVIEW_REVISION",
        "windows-user-browser-review-test",
    ),
    (
        "CEREBELLUM_WINDOWS_USER_BROWSER_REVIEW_REVISION",
        "ci-unreviewed",
    ),
    (
        "CEREBELLUM_LINUX_USER_BROWSER_REVIEW_REVISION",
        "ci-unreviewed",
    ),
];

/// The names in the script's `ATTESTATIONS` list. The script is read, never run:
/// anything but names, blank lines and whole-line comments is refused.
pub fn review_inputs(script: &str) -> Result<Vec<&str>, String> {
    const OPEN: &str = "readonly ATTESTATIONS=(";

    let declared = script
        .lines()
        .filter(|line| line.contains("ATTESTATIONS=") || line.contains("ATTESTATIONS+="))
        .count();
    if declared != 1 {
        return Err(format!(
            "expected one ATTESTATIONS declaration, found {declared}"
        ));
    }
    let mut lines = script.lines().skip_while(|line| *line != OPEN);
    if lines.next().is_none() {
        return Err(format!("ATTESTATIONS isn't declared as `{OPEN}`"));
    }
    let mut names = Vec::new();
    loop {
        let line = lines.next().ok_or("ATTESTATIONS has no closing line")?;
        let entry = line.trim();
        match entry {
            ")" => break,
            "" => continue,
            _ if entry.starts_with('#') => continue,
            _ => {}
        }
        let is_name = entry.starts_with("CEREBELLUM_")
            && entry
                .bytes()
                .all(|byte| matches!(byte, b'A'..=b'Z' | b'0'..=b'9' | b'_'));
        if !is_name {
            return Err(format!("ATTESTATIONS has an unknown entry: {entry}"));
        }
        if names.contains(&entry) {
            return Err(format!("ATTESTATIONS names {entry} twice"));
        }
        names.push(entry);
    }
    if names.is_empty() {
        return Err("ATTESTATIONS is empty".to_owned());
    }
    if let Some((missing, _)) = TEST_INPUTS.iter().find(|(key, _)| !names.contains(key)) {
        return Err(format!("ATTESTATIONS doesn't name {missing}"));
    }
    Ok(names)
}

/// Why this build gets no fixtures, or `Ok`.
pub fn allowed<'a>(
    profile: Option<&str>,
    opt_level: Option<&str>,
    inputs: impl IntoIterator<Item = (&'a str, Option<&'a OsStr>)>,
) -> Result<(), String> {
    if profile != Some("debug") || opt_level != Some("0") {
        return Err("this isn't an unoptimized development build".to_owned());
    }
    for (name, value) in inputs {
        let Some(value) = value.filter(|value| !value.is_empty()) else {
            continue;
        };
        let for_tests = value
            .to_str()
            .is_some_and(|value| TEST_INPUTS.contains(&(name, value)));
        if !for_tests {
            return Err(format!("{name} is set to a value that isn't for tests"));
        }
    }
    Ok(())
}
