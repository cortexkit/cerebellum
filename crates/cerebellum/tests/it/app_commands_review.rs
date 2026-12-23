//! The review keys of the Apple Mail commands and of Photoshop export: their
//! forms, their lines in release-build.sh and the files they cover. These call
//! the code build.rs uses, without Git. scripts/test-reader-review-key-cache.sh runs the build
//! script itself.

use std::path::Path;

use super::picture_text_review::review as picture_text_review;
use super::readers_review_binding::binding as readers_review_binding;
use super::readers_review_inventory::readers_review_paths;

#[path = "../../app_commands_review.rs"]
mod review;

use readers_review_binding::READERS;
use review::{CommandsKey, Revision, APP_COMMAND_KEYS, MAIL, PHOTOSHOP};

const RELEASE_SCRIPT: &str = include_str!("../../../../scripts/release-build.sh");

/// A value of the accepted form for this key.
fn reviewed(key: &CommandsKey) -> String {
    format!("{}012abcd", key.binding.name)
}

#[test]
fn only_the_exact_form_binds_an_optimised_build() {
    for (key, form, test_value, other) in [
        (
            MAIL,
            "macos-app-commands-review",
            "app-commands-ci",
            PHOTOSHOP,
        ),
        (
            PHOTOSHOP,
            "macos-photoshop-export-review",
            "photoshop-export-ci",
            MAIL,
        ),
    ] {
        for release in [false, true] {
            assert_eq!(key.parse("", release), Ok(Revision::Unbound));
            for sha in ["012abcd", "0123456789abcdef0123456789abcdef01234567"] {
                assert_eq!(
                    key.parse(&format!("{form}/v1@{sha}"), release),
                    Ok(Revision::Reviewed(sha))
                );
            }
            for refused in [
                " ",
                "x",
                "012abcd",
                "mail-recordings-test",
                "macos-ability-readers-review/v1@012abcd",
                other.test_value,
                &reviewed(&other),
                &format!("{test_value} "),
                &format!("{form}/v2@012abcd"),
                &format!("{form}/v1@"),
                &format!("{form}/v1@012abc"),
                &format!("{form}/v1@012Abcd"),
                &format!("{form}/v1@refs/heads/main"),
                &format!("{form}/v1@0123456789abcdef0123456789abcdef012345678"),
                &format!(" {form}/v1@012abcd"),
                &format!("{form}/v1@012abcd "),
                &format!("{form}/v1@012abcd\n"),
            ] {
                assert!(key.parse(refused, release).is_err(), "{refused:?}");
            }
        }
        for unreviewed in [test_value, "desk-check-only/x"] {
            assert_eq!(key.parse(unreviewed, false), Ok(Revision::Unreviewed));
            assert!(key.parse(unreviewed, true).is_err(), "{unreviewed}");
        }
    }
}

/// release-build.sh without the lines of the keys that these tests bind. A
/// release branch already has some of them.
///
/// So no test here judges the real key lines. build.rs compares the real script
/// with the reviewed commit and stops the build if anything else changed.
fn unbound_script() -> String {
    let keys = [
        READERS,
        picture_text_review::BINDING,
        MAIL.binding,
        PHOTOSHOP.binding,
    ]
    .map(|binding| binding.key);
    let bound = |line: &&str| {
        keys.iter()
            .any(|key| line.starts_with(&format!("export {key}=")))
    };
    let lines = RELEASE_SCRIPT.split_inclusive('\n');
    lines.filter(|line| !bound(line)).collect()
}

/// `script` with a line for `binding` directly below its anchor.
fn bound(script: &str, binding: &readers_review_binding::Binding, revision: &str) -> String {
    let anchor = format!("{}\n", binding.anchor);
    assert_eq!(script.matches(&anchor).count(), 1, "{}", binding.key);
    let line = format!("{anchor}export {}={revision}\n", binding.key);
    script.replacen(&anchor, &line, 1)
}

#[test]
fn the_release_script_may_gain_only_the_line_below_the_anchor() {
    let script = unbound_script();
    for key in APP_COMMAND_KEYS {
        let CommandsKey {
            binding,
            test_value,
            ..
        } = key;
        let revision = reviewed(&key);
        let check = |current: &str| binding.script_matches_review(&script, current);
        let with_key = bound(&script, &binding, &revision);
        assert_eq!(check(&script), Ok(()));
        assert_eq!(check(&with_key), Ok(()));
        let line = format!("export {}={revision}", binding.key);
        for changed in [
            format!("{with_key}echo unreviewed\n"),
            format!("{script}{line}\n"),
            with_key.replace(&line, &format!("{line}; echo unreviewed")),
            with_key.replace(&line, &format!("{line}\n{line}")),
            with_key.replace(&line, &format!("export {}={test_value}", binding.key)),
            with_key.replace(&line, &format!("export {}=\"{revision}\"", binding.key)),
            script.replace(binding.anchor, "# another anchor"),
        ] {
            assert!(check(&changed).is_err());
        }
    }
}

#[test]
fn keys_bound_together_do_not_make_each_other_stale() {
    let readers = "macos-ability-readers-review/v1@789abcd";
    let picture = "macos-picture-text-review/v1@789abcd";
    let mail = reviewed(&MAIL);
    let photoshop = reviewed(&PHOTOSHOP);
    let all = [
        (READERS, readers),
        (picture_text_review::BINDING, picture),
        (MAIL.binding, mail.as_str()),
        (PHOTOSHOP.binding, photoshop.as_str()),
    ];
    let unbound = unbound_script();
    let script = all
        .iter()
        .fold(unbound.clone(), |script, (binding, revision)| {
            bound(&script, binding, revision)
        });
    let without = |set_aside: &dyn Fn(&str) -> bool| {
        all.iter()
            .filter(|(binding, _)| set_aside(binding.key))
            .try_fold(script.clone(), |script, (binding, revision)| {
                binding.without_bound_line(&script, revision)
            })
            .unwrap()
    };
    for key in APP_COMMAND_KEYS {
        // The commands were reviewed before the other keys were bound.
        let binding = key.binding;
        let alone = without(&|other| other != binding.key);
        assert_eq!(binding.script_matches_review(&unbound, &alone), Ok(()));

        // Only the line this build is bound with is set aside, only in its place.
        let other = format!("{}7654321", binding.name);
        assert_eq!(binding.without_bound_line(&script, &other).unwrap(), script);
        let revision = reviewed(&key);
        let moved = format!("{unbound}export {}={revision}\n", binding.key);
        assert_eq!(
            binding.without_bound_line(&moved, &revision).unwrap(),
            moved
        );
        let tampered = bound(&unbound, &binding, "$(echo unreviewed)");
        let kept = binding.without_bound_line(&tampered, "$(echo unreviewed)");
        assert_eq!(kept.unwrap(), tampered);
    }
    // And the readers and picture-text keys pass their common check with the
    // lines of the app commands set aside.
    let pair = without(&|key| APP_COMMAND_KEYS.iter().any(|own| own.binding.key == key));
    assert_eq!(
        picture_text_review::paired_script_matches_review(&unbound, &pair, readers, picture),
        Ok(())
    );
}

/// What a file that takes part in the Mail commands or in Photoshop export
/// names. Text is compared in lower case.
const MARKERS: &[&str] = &[
    "com.apple.mail",
    "apple_mail",
    "apple_events",
    "appcommand",
    "app_command",
    "app-commands",
    "maildraft",
    "mail_drafts",
    "mail_handoffs",
    "email_rules",
    "photoshop",
];

/// Files that name either ability but can't change what a build does.
const NOT_IN_A_BUILD: &[(&str, &str)] = &[
    (
        "scripts/desk-build-mail-speed.sh",
        "builds the programs that measure Mail",
    ),
    (
        "scripts/desk/mail-speed/mail-kit.sh",
        "measures Mail on a test computer",
    ),
    (
        "scripts/desk/mail-speed/mail_lab.py",
        "the made-up mail server for that",
    ),
    (
        "scripts/desk/mail-speed/run-mail-reply.sh",
        "measures Mail on a test computer",
    ),
    (
        "scripts/desk/mail-speed/run-mail-speed.sh",
        "measures Mail on a test computer",
    ),
    (
        "scripts/desk/mail-speed/test_mail_lab.py",
        "tests the made-up mail server",
    ),
    (
        "scripts/desk/run-photoshop-check.sh",
        "starts the attended check of Photoshop",
    ),
    (
        "scripts/desk/test-photoshop-check.sh",
        "tests that script with pretend programs",
    ),
    (
        "scripts/desk/test-photoshop-scripts.mjs",
        "runs the scripts of that check in a pretend Photoshop",
    ),
    (
        "scripts/lib/fast-gate-plan.sh",
        "chooses the tests to run before a merge",
    ),
    (
        "scripts/lib/fast-gate.test.sh",
        "tests how the tests before a merge are chosen",
    ),
    (
        "scripts/lib/test-support-gate.sh",
        "runs tests with the key for tests",
    ),
    ("scripts/rust-test-gate.sh", "runs the tests"),
    (
        "scripts/test-app-commands-signing.sh",
        "tests the signing scripts",
    ),
    (
        "scripts/test-reader-review-key-cache.sh",
        "tests the build script",
    ),
    (
        "scripts/test-release-review-keys.sh",
        "tests the release script",
    ),
    (
        "scripts/test-stage-release-output.sh",
        "tests the staging script",
    ),
];

fn is_command_source(path: &str, text: &str) -> bool {
    let path = path.to_lowercase();
    let text = text.to_lowercase();
    path.contains("mail")
        || path.contains("photoshop")
        || path.contains("apple_events")
        || MARKERS.iter().any(|name| text.contains(name))
}

fn is_reviewed(path: &str) -> bool {
    readers_review_paths::reviewed_paths().any(|reviewed| Path::new(path).starts_with(reviewed))
}

fn command_sources(root: &Path, directory: &Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(directory).expect("list sources") {
        let path = entry.expect("source entry").path();
        if path.is_dir() {
            // Build output and installed packages are not in the repository.
            if !path.ends_with("target") && !path.ends_with("node_modules") {
                command_sources(root, &path, found);
            }
            continue;
        }
        let bytes = std::fs::read(&path).expect("read source");
        let relative = path.strip_prefix(root).expect("workspace file");
        let relative = relative.to_string_lossy().replace('\\', "/");
        if is_command_source(&relative, &String::from_utf8_lossy(&bytes)) {
            found.push(relative);
        }
    }
}

/// A new source file of either ability outside the reviewed paths could change
/// after the review without making its key stale. Both keys cover the same paths.
#[test]
fn every_app_command_source_file_is_covered_by_the_reviews() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let root = root.canonicalize().unwrap();
    let mut sources = Vec::new();
    for directory in ["crates", "scripts", "extension", "abilities", ".github"] {
        command_sources(&root, &root.join(directory), &mut sources);
    }
    for known in [
        "crates/cerebellum-ability/src/app_command/mod.rs",
        "crates/cerebellum-macos/src/apple_events/native.rs",
        "crates/cerebellum-macos/src/apple_mail/mod.rs",
        "crates/cerebellum-macos/src/photoshop/requests.rs",
        "crates/cerebellum/src/ability_use/host_command/mail/send.rs",
        "crates/cerebellum/src/email_rules.rs",
        "crates/cerebellum/src/photoshop_export/command.rs",
        "scripts/desk-build-mail.sh",
        "scripts/release/signing-inputs.sh",
    ] {
        assert!(sources.iter().any(|path| path == known), "missed {known}");
        assert!(is_reviewed(known), "{known}");
    }
    let mut uncovered: Vec<_> = sources.iter().filter(|path| !is_reviewed(path)).collect();
    uncovered.sort();
    let allowed: Vec<_> = NOT_IN_A_BUILD.iter().map(|(path, _)| *path).collect();
    assert_eq!(
        uncovered, allowed,
        "add new Mail or Photoshop files to readers_review_paths.rs, or say here why a build never uses them"
    );

    // A crate of its own, or a script beside the listed ones, is found.
    for (path, text) in [
        ("crates/cerebellum-mail/src/lib.rs", ""),
        (
            "crates/cerebellum-send/src/lib.rs",
            "use crate::email_rules;",
        ),
        ("scripts/build-mail.sh", ""),
        ("crates/cerebellum-photoshop/src/lib.rs", ""),
        ("scripts/pictures.sh", "open -a \"Adobe Photoshop\""),
    ] {
        assert!(
            is_command_source(path, text) && !is_reviewed(path),
            "{path}"
        );
    }
}
