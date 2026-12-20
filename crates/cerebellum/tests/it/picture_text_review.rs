#[path = "../../picture_text_review.rs"]
mod review;

use review::{release_script_matches_review, reviewed_sha, ANCHOR, KEY, PROTECTED_PATHS};

const SHA: &str = "012abcd";
const REVISION: &str = "macos-picture-text-review/v1@012abcd";

#[test]
fn an_absent_key_or_non_mac_target_is_not_reviewed() {
    for os in ["macos", "linux", "windows"] {
        assert_eq!(reviewed_sha(None, os), Ok(None));
    }
    for os in ["linux", "windows"] {
        assert_eq!(reviewed_sha(Some(REVISION), os), Ok(None));
    }
    assert_eq!(reviewed_sha(Some(REVISION), "macos"), Ok(Some(SHA)));
    let full = "0123456789abcdef0123456789abcdef01234567";
    assert_eq!(
        reviewed_sha(
            Some(&format!("macos-picture-text-review/v1@{full}")),
            "macos"
        ),
        Ok(Some(full))
    );
}

#[test]
fn malformed_keys_fail_even_when_the_target_cannot_activate_picture_text() {
    for value in [
        "",
        "desk-check-only/012abcd",
        "macos-ability-readers-review/v1@012abcd",
        "macos-picture-text-review/v2@012abcd",
        "macos-picture-text-review/v1@012abc",
        "macos-picture-text-review/v1@0123456789abcdef0123456789abcdef012345678",
        "macos-picture-text-review/v1@012Abcd",
        "macos-picture-text-review/v1@012abcd ",
        "macos-picture-text-review/v1@012abcd\n",
        "macos-picture-text-review/v1@refs/heads/main",
    ] {
        for os in ["macos", "linux", "windows"] {
            assert!(reviewed_sha(Some(value), os).is_err(), "{os}: {value:?}");
        }
    }
}

#[test]
fn only_the_exact_export_after_the_unique_reviewed_anchor_may_be_added() {
    let reviewed = format!("#!/bin/bash\n{ANCHOR}release_main \"$@\"\n");
    let binding = format!("export {KEY}={REVISION}\n");
    let add_after_anchor = |text: &str| reviewed.replacen(ANCHOR, &format!("{ANCHOR}{text}"), 1);
    let bound = add_after_anchor(&binding);
    assert_eq!(
        release_script_matches_review(&reviewed, &reviewed, SHA),
        Ok(())
    );
    assert_eq!(
        release_script_matches_review(&reviewed, &bound, SHA),
        Ok(())
    );

    for changed in [
        reviewed.replacen(ANCHOR, &format!("{binding}{ANCHOR}"), 1),
        add_after_anchor(&format!("{binding}{binding}")),
        add_after_anchor(&binding.replace(SHA, "789abcd")),
        add_after_anchor(&binding.replace(REVISION, &format!("'{REVISION}'"))),
        add_after_anchor(&binding.replace('\n', "; echo unreviewed\n")),
        add_after_anchor(&binding.replace('\n', " # comment\n")),
        add_after_anchor(&format!(" {binding}")),
        format!("{bound}# extra line\n"),
        add_after_anchor("export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION=macos-ability-readers-review/v1@012abcd\n"),
    ] {
        assert!(release_script_matches_review(&reviewed, &changed, SHA).is_err(), "{changed:?}");
    }
    for invalid_review in [
        reviewed.replace(ANCHOR, ""),
        add_after_anchor(ANCHOR),
        bound,
    ] {
        assert!(release_script_matches_review(&invalid_review, &invalid_review, SHA).is_err());
    }
}

#[test]
fn release_wiring_and_build_inputs_are_in_the_picture_review_inventory() {
    let release = include_str!("../../../../scripts/release-build.sh");
    assert_eq!(
        release
            .lines()
            .filter(|line| *line == ANCHOR.trim_end())
            .count(),
        1
    );
    let clean_env = include_str!("../../../../scripts/release/clean-env.sh");
    assert!(clean_env.lines().any(|line| line.trim() == KEY));
    for path in [
        "Cargo.toml",
        "Cargo.lock",
        "crates/cerebellum/src/computer_capability/read_state/picture_text.rs",
        "crates/cerebellum-computer/src/app_state/picture_text",
        "crates/cerebellum-macos/src/vision_text.rs",
        "scripts/release-build.sh",
        "scripts/release/clean-env.sh",
        ".github/workflows/release.yml",
    ] {
        assert!(
            PROTECTED_PATHS
                .iter()
                .any(|input| std::path::Path::new(path).starts_with(input)),
            "{path}"
        );
    }
    assert!(PROTECTED_PATHS.contains(&":(top,icase,glob)rust-toolchain*"));
}
