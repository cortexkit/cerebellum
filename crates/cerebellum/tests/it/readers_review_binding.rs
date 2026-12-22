//! The readers binding line is the only difference release-build.sh may carry
//! after the commit named by the macOS readers review key, and only directly
//! below the anchor comment. These cases call the comparison build.rs uses,
//! without Git.

#[path = "../../readers_review_binding.rs"]
pub(super) mod binding;

use binding::{release_script_matches_review, ANCHOR};

/// A reviewed script with the shapes a misplaced binding line could change
/// the meaning of: a `\` continuation and a multi-line `if`.
fn reviewed() -> String {
    [
        "#!/usr/bin/env bash",
        "set -Eeuo pipefail",
        "export CEREBELLUM_CAPTURE_REVIEW_REVISION=\"cerebellum-capture-review/v1@cb1f669\"",
        "# The readers key is bound only on a readers release branch.",
        ANCHOR,
        "",
        "readonly REVIEWED_RUST_VERSION=1.100.0",
        "run_build \\",
        "  --locked",
        "if [[ -n ${CI:-} ]]; then",
        "  echo ci",
        "fi",
        "release_main \"$@\"",
        "",
    ]
    .join("\n")
}

const BINDING: &str =
    "export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION=macos-ability-readers-review/v1@eee514ae";

/// The reviewed script with `line` inserted directly after the first line
/// equal to `after`.
fn with_line_after(after: &str, line: &str) -> String {
    let mut lines: Vec<String> = reviewed().split('\n').map(str::to_owned).collect();
    let at = lines
        .iter()
        .position(|candidate| candidate == after)
        .unwrap_or_else(|| panic!("the reviewed fixture has no line {after:?}"));
    lines.insert(at + 1, line.to_owned());
    lines.join("\n")
}

/// The reviewed script with `line` directly below the anchor, where a release
/// branch writes its binding line.
fn with_line(line: &str) -> String {
    with_line_after(ANCHOR, line)
}

#[test]
fn only_the_binding_line_directly_below_the_anchor_passes() {
    assert_eq!(
        release_script_matches_review(&reviewed(), &with_line(BINDING)),
        Ok(())
    );
}

#[test]
fn the_real_key_value_written_unquoted_passes_on_either_side() {
    let bound = with_line(BINDING);
    assert_eq!(release_script_matches_review(&bound, &reviewed()), Ok(()));
    assert_eq!(release_script_matches_review(&bound, &bound), Ok(()));
    // A different reviewed commit in the same key name is still only the
    // binding line changing.
    let rebound =
        with_line(&BINDING.replace("eee514ae", "0123456789abcdef0123456789abcdef01234567"));
    assert_eq!(release_script_matches_review(&bound, &rebound), Ok(()));
}

#[test]
fn a_binding_line_after_a_continuation_refuses() {
    let script = with_line_after("run_build \\", BINDING);
    assert!(release_script_matches_review(&reviewed(), &script).is_err());
    assert!(release_script_matches_review(&script, &reviewed()).is_err());
}

#[test]
fn a_binding_line_inside_a_multi_line_if_refuses() {
    let script = with_line_after("if [[ -n ${CI:-} ]]; then", BINDING);
    assert!(release_script_matches_review(&reviewed(), &script).is_err());
    assert!(release_script_matches_review(&script, &reviewed()).is_err());
}

#[test]
fn a_binding_line_anywhere_else_in_the_file_refuses() {
    let reviewed = reviewed();
    let mut elsewhere = vec![
        // Directly above the anchor instead of below it.
        with_line_after(
            "# The readers key is bound only on a readers release branch.",
            BINDING,
        ),
        // One line further down, after the blank line below the anchor.
        with_line_after("", BINDING),
        // At the very top and at the very end.
        format!("{BINDING}\n{reviewed}"),
        format!("{reviewed}{BINDING}\n"),
    ];
    // Indented below the anchor is not the exact line either.
    elsewhere.push(with_line(&format!("  {BINDING}")));
    for script in elsewhere {
        assert!(
            release_script_matches_review(&reviewed, &script).is_err(),
            "accepted a misplaced binding line:\n{script}"
        );
    }
}

#[test]
fn a_moved_or_doubled_anchor_refuses() {
    let reviewed = reviewed();
    // The anchor moved into the `if`, with the binding line below it.
    let moved = reviewed.replacen(&format!("{ANCHOR}\n"), "", 1).replacen(
        "if [[ -n ${CI:-} ]]; then\n",
        &format!("if [[ -n ${{CI:-}} ]]; then\n{ANCHOR}\n{BINDING}\n"),
        1,
    );
    assert!(release_script_matches_review(&reviewed, &moved).is_err());
    // A second anchor, so a second accepted position.
    let doubled = with_line_after("  --locked", &format!("{ANCHOR}\n{BINDING}"));
    assert!(release_script_matches_review(&doubled, &doubled).is_err());
    // No anchor at all.
    let without = reviewed.replacen(&format!("{ANCHOR}\n"), "", 1);
    assert!(release_script_matches_review(&without, &without).is_err());
}

#[test]
fn any_other_differing_line_refuses() {
    let changed = with_line(BINDING).replace("1.100.0", "1.101.0");
    assert!(release_script_matches_review(&reviewed(), &changed).is_err());
    let added = with_line(&format!("{BINDING}\necho unreviewed"));
    assert!(release_script_matches_review(&reviewed(), &added).is_err());
}

#[test]
fn a_binding_line_with_a_command_appended_refuses() {
    for tail in [
        "; something",
        " && something",
        " # comment",
        "$(something)",
        "`something`",
        " trailing",
        " \\",
    ] {
        let script = with_line(&format!("{BINDING}{tail}"));
        assert!(
            release_script_matches_review(&reviewed(), &script).is_err(),
            "accepted a binding line ending in {tail:?}"
        );
    }
}

#[test]
fn a_second_binding_line_refuses() {
    let twice = with_line(&format!("{BINDING}\n{BINDING}"));
    assert!(release_script_matches_review(&reviewed(), &twice).is_err());
    assert!(release_script_matches_review(&twice, &reviewed()).is_err());
}

#[test]
fn a_quoted_binding_value_refuses() {
    let quoted = with_line(
        "export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION=\"macos-ability-readers-review/v1@eee514ae\"",
    );
    assert!(release_script_matches_review(&reviewed(), &quoted).is_err());
}

#[test]
fn a_well_formed_binding_of_another_key_name_refuses() {
    let other = with_line(
        "export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION=macos-ability-readers-review/v2@eee514ae",
    );
    assert!(release_script_matches_review(&reviewed(), &other).is_err());
}

/// The anchor these cases use is the line the real script carries, so a
/// reworded anchor cannot leave every release build refusing the key.
#[test]
fn the_real_release_script_carries_the_anchor_once() {
    let script = include_str!("../../../../scripts/release-build.sh");
    let anchors = script.split('\n').filter(|line| *line == ANCHOR).count();
    assert_eq!(
        anchors, 1,
        "release-build.sh carries the anchor {anchors} times"
    );
    assert_eq!(release_script_matches_review(script, script), Ok(()));
}
