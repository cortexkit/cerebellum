//! The readers binding line is the only difference release-build.sh may carry
//! after the commit named by the macOS readers review key. These cases call
//! the comparison build.rs uses, without Git.

#[path = "../../readers_review_binding.rs"]
mod binding;

use binding::release_script_matches_review;

const REVIEWED: &str = "#!/usr/bin/env bash\n\
set -Eeuo pipefail\n\
export CEREBELLUM_CAPTURE_REVIEW_REVISION=\"cerebellum-capture-review/v1@cb1f669\"\n\
# The readers key is bound only on a readers release branch.\n\
readonly REVIEWED_RUST_VERSION=1.100.0\n\
release_main \"$@\"\n";

const BINDING: &str =
    "export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION=macos-ability-readers-review/v1@eee514ae";

/// The reviewed script with `line` inserted after the readers comment, where a
/// release branch writes its binding line.
fn with_line(line: &str) -> String {
    REVIEWED.replacen(
        "readonly REVIEWED_RUST_VERSION",
        &format!("{line}\nreadonly REVIEWED_RUST_VERSION"),
        1,
    )
}

#[test]
fn only_the_binding_line_differing_passes() {
    assert_eq!(
        release_script_matches_review(REVIEWED, &with_line(BINDING)),
        Ok(())
    );
}

#[test]
fn the_real_key_value_written_unquoted_passes_on_either_side() {
    let bound = with_line(BINDING);
    assert_eq!(release_script_matches_review(&bound, REVIEWED), Ok(()));
    assert_eq!(release_script_matches_review(&bound, &bound), Ok(()));
    // A different reviewed commit in the same key name is still only the
    // binding line changing.
    let rebound =
        with_line(&BINDING.replace("eee514ae", "0123456789abcdef0123456789abcdef01234567"));
    assert_eq!(release_script_matches_review(&bound, &rebound), Ok(()));
}

#[test]
fn any_other_differing_line_refuses() {
    let changed = with_line(BINDING).replace("1.100.0", "1.101.0");
    assert!(release_script_matches_review(REVIEWED, &changed).is_err());
    let added = with_line(&format!("{BINDING}\necho unreviewed"));
    assert!(release_script_matches_review(REVIEWED, &added).is_err());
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
    ] {
        let script = with_line(&format!("{BINDING}{tail}"));
        assert!(
            release_script_matches_review(REVIEWED, &script).is_err(),
            "accepted a binding line ending in {tail:?}"
        );
    }
}

#[test]
fn a_second_binding_line_refuses() {
    let twice = with_line(&format!("{BINDING}\n{BINDING}"));
    assert!(release_script_matches_review(REVIEWED, &twice).is_err());
    assert!(release_script_matches_review(&twice, REVIEWED).is_err());
}

#[test]
fn a_quoted_binding_value_refuses() {
    let quoted = with_line(
        "export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION=\"macos-ability-readers-review/v1@eee514ae\"",
    );
    assert!(release_script_matches_review(REVIEWED, &quoted).is_err());
}

#[test]
fn a_well_formed_binding_of_another_key_name_refuses() {
    let other = with_line(
        "export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION=macos-ability-readers-review/v2@eee514ae",
    );
    assert!(release_script_matches_review(REVIEWED, &other).is_err());
}
