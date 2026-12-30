#[path = "../../picture_text_review.rs"]
pub(super) mod review;

use super::readers_review_binding::binding as readers_review_binding;
use review::{
    release_script_matches_review, review_for_target, Review, ANCHOR, KEY, PROTECTED_PATHS,
};

const SHA: &str = "012abcd";
const REVISION: &str = "macos-picture-text-review/v1@012abcd";

#[test]
fn both_mac_reviews_require_the_same_tip_and_two_exact_insertions() {
    let readers = "macos-ability-readers-review/v1@012abcd";
    let anchor = format!("{}\n", readers_review_binding::ANCHOR);
    let first = format!("export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION={readers}\n");
    let second = format!("export {KEY}={REVISION}\n");
    let base = format!("{anchor}# between\n{ANCHOR}run\n");
    let script = format!("{anchor}{first}# between\n{ANCHOR}{second}run\n");
    let check = |original: &str, candidate: &str| {
        review::paired_script_matches_review(original, candidate, readers, REVISION)
    };
    assert_eq!(check(&base, &script), Ok(()));
    let reader_only = script.replace(&second, "");
    let picture_only = script.replace(&first, "");
    assert_eq!(
        readers_review_binding::release_script_matches_review(&base, &reader_only),
        Ok(())
    );
    assert_eq!(
        release_script_matches_review(&base, &picture_only, SHA),
        Ok(())
    );
    for candidate in [
        base.clone(),
        reader_only,
        picture_only,
        script.replace(&first, &first.repeat(2)),
        script.replace(&second, &second.repeat(2)),
        script.replacen(SHA, "789abcd", 1),
        script.replace(REVISION, "macos-picture-text-review/v1@789abcd"),
        script.replace(&first, &second),
        script.replace(&second, &first),
        script.replace("# between", "# changed"),
        format!("{script}\n"),
    ] {
        assert!(check(&base, &candidate).is_err(), "{candidate:?}");
    }
    assert!(check(
        &format!("{ANCHOR}{anchor}"),
        &format!("{ANCHOR}{second}{anchor}{first}")
    )
    .is_err());
    for (r, p) in [
        ("macos-ability-readers-review/v1@789abcd", REVISION),
        ("macos-ability-readers-review/v2@012abcd", REVISION),
        (readers, "macos-picture-text-review/v1@012abcG"),
        (readers, readers),
    ] {
        assert!(review::paired_script_matches_review(&base, &script, r, p).is_err());
    }
}

#[test]
fn paired_bindings_preserve_the_anchor_order_and_every_other_byte() {
    let reader = "macos-ability-readers-review/v1@012abcd";
    let a = format!("{}\n", readers_review_binding::ANCHOR);
    let b = ANCHOR;
    let first = format!("export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION={reader}\n");
    let second = format!("export {KEY}={REVISION}\n");
    let base = format!("{a}# gap\n{b}");
    let pair = format!("{a}{first}# gap\n{b}{second}");
    let check = |original: &str, candidate: &str| {
        review::paired_script_matches_review(original, candidate, reader, REVISION)
    };
    assert_eq!(check(&base, &pair), Ok(()));
    for changed in [
        format!("{a}{second}# gap\n{b}{first}"),
        format!("{a}# gap\n{first}{b}{second}"),
        format!("{a}{first}{second}# gap\n{b}"),
        pair.replace('\n', "\r\n"),
    ] {
        assert!(check(&base, &changed).is_err(), "{changed:?}");
    }
    for anchor in [a.as_str(), b] {
        for replacement in [String::new(), anchor.repeat(2), "# another anchor\n".into()] {
            let changed = pair.replace(anchor, &replacement);
            assert!(check(&base, &changed).is_err());
            assert!(check(&base.replace(anchor, &replacement), &changed).is_err());
        }
    }
    for binding in [&first, &second] {
        for malformed in [
            format!(" {binding}"),
            binding.replace('\n', " \n"),
            binding.replace('\n', "\r\n"),
            binding.replace('\n', "; echo extra\n"),
            binding.replace('\n', " # comment\n"),
            binding.replace('\n', ""),
            binding.replace(SHA, "012abcd0"),
            binding.replace('=', "='"),
        ] {
            assert!(
                check(&base, &pair.replace(binding, &malformed)).is_err(),
                "{malformed:?}"
            );
        }
    }
}

#[test]
fn every_target_checks_supplied_keys_but_only_mac_can_activate() {
    for os in ["macos", "linux", "windows"] {
        assert_eq!(review_for_target(None, os), Ok(None));
    }
    for os in ["linux", "windows"] {
        assert_eq!(
            review_for_target(Some(REVISION), os),
            Ok(Some(Review {
                sha: SHA,
                activate: false
            }))
        );
    }
    assert_eq!(
        review_for_target(Some(REVISION), "macos"),
        Ok(Some(Review {
            sha: SHA,
            activate: true
        }))
    );
    let full = "0123456789abcdef0123456789abcdef01234567";
    assert_eq!(
        review_for_target(
            Some(&format!("macos-picture-text-review/v1@{full}")),
            "macos"
        ),
        Ok(Some(Review {
            sha: full,
            activate: true
        }))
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
            assert!(
                review_for_target(Some(value), os).is_err(),
                "{os}: {value:?}"
            );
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
        "crates/cerebellum-desktop/src/computer_capability/read_state/picture_text.rs",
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
