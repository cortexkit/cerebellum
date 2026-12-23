//! The review key of the Apple Mail commands: its forms, its line in
//! release-build.sh and the files it covers. These call the code build.rs
//! uses, without Git. scripts/test-reader-review-key-cache.sh runs the build
//! script itself.

use std::path::Path;

use super::picture_text_review::review as picture_text_review;
use super::readers_review_binding::binding as readers_review_binding;
use super::readers_review_inventory::readers_review_paths;

#[path = "../../app_commands_review.rs"]
mod review;

use readers_review_binding::READERS;
use review::{parse, Revision, BINDING};

const RELEASE_SCRIPT: &str = include_str!("../../../../scripts/release-build.sh");
const REVISION: &str = "macos-app-commands-review/v1@012abcd";

#[test]
fn only_the_exact_form_binds_an_optimised_build() {
    for release in [false, true] {
        assert_eq!(parse("", release), Ok(Revision::Unbound));
        assert_eq!(parse(REVISION, release), Ok(Revision::Reviewed("012abcd")));
        let full = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            parse(&format!("macos-app-commands-review/v1@{full}"), release),
            Ok(Revision::Reviewed(full))
        );
        for refused in [
            " ",
            "x",
            "012abcd",
            "app-commands-ci ",
            "mail-recordings-test",
            "macos-ability-readers-review/v1@012abcd",
            "macos-app-commands-review/v2@012abcd",
            "macos-app-commands-review/v1@",
            "macos-app-commands-review/v1@012abc",
            "macos-app-commands-review/v1@012Abcd",
            "macos-app-commands-review/v1@refs/heads/main",
            "macos-app-commands-review/v1@0123456789abcdef0123456789abcdef012345678",
            " macos-app-commands-review/v1@012abcd",
            "macos-app-commands-review/v1@012abcd ",
            "macos-app-commands-review/v1@012abcd\n",
        ] {
            assert!(parse(refused, release).is_err(), "{refused:?}");
        }
    }
    for unreviewed in ["app-commands-ci", "desk-check-only/x"] {
        assert_eq!(parse(unreviewed, false), Ok(Revision::Unreviewed));
        assert!(parse(unreviewed, true).is_err(), "{unreviewed}");
    }
}

/// release-build.sh without the lines of the keys that these tests bind. A
/// release branch already has some of them.
///
/// So no test here judges the real key lines. build.rs compares the real script
/// with the reviewed commit and stops the build if anything else changed.
fn unbound_script() -> String {
    let keys = [READERS, picture_text_review::BINDING, BINDING].map(|binding| binding.key);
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
    let check = |current: &str| BINDING.script_matches_review(&script, current);
    let with_key = bound(&script, &BINDING, REVISION);
    assert_eq!(check(&script), Ok(()));
    assert_eq!(check(&with_key), Ok(()));
    let line = format!("export {}={REVISION}", BINDING.key);
    for changed in [
        format!("{with_key}echo unreviewed\n"),
        format!("{script}{line}\n"),
        with_key.replace(&line, &format!("{line}; echo unreviewed")),
        with_key.replace(&line, &format!("{line}\n{line}")),
        with_key.replace(&line, &format!("export {}=app-commands-ci", BINDING.key)),
        with_key.replace(&line, &format!("export {}=\"{REVISION}\"", BINDING.key)),
        script.replace(BINDING.anchor, "# another anchor"),
    ] {
        assert!(check(&changed).is_err());
    }
}

#[test]
fn keys_bound_together_do_not_make_each_other_stale() {
    let readers = "macos-ability-readers-review/v1@789abcd";
    let picture = "macos-picture-text-review/v1@789abcd";
    let all = [
        (READERS, readers),
        (picture_text_review::BINDING, picture),
        (BINDING, REVISION),
    ];
    let unbound = unbound_script();
    let script = all
        .iter()
        .fold(unbound.clone(), |script, (binding, revision)| {
            bound(&script, binding, revision)
        });
    // The Mail commands were reviewed before the other two keys were bound.
    let alone = all[..2]
        .iter()
        .try_fold(script.clone(), |script, (binding, revision)| {
            binding.without_bound_line(&script, revision)
        })
        .unwrap();
    assert_eq!(BINDING.script_matches_review(&unbound, &alone), Ok(()));
    // And the other two pass their common check with the Mail line set aside.
    let pair = BINDING.without_bound_line(&script, REVISION).unwrap();
    assert_eq!(
        picture_text_review::paired_script_matches_review(&unbound, &pair, readers, picture),
        Ok(())
    );

    // Only the line this build is bound with is set aside, only in its place.
    let other = "macos-app-commands-review/v1@7654321";
    assert_eq!(BINDING.without_bound_line(&script, other).unwrap(), script);
    let moved = format!("{unbound}export {}={REVISION}\n", BINDING.key);
    assert_eq!(BINDING.without_bound_line(&moved, REVISION).unwrap(), moved);
    let tampered = bound(&unbound, &BINDING, "$(echo unreviewed)");
    let kept = BINDING.without_bound_line(&tampered, "$(echo unreviewed)");
    assert_eq!(kept.unwrap(), tampered);
}

/// What a file that takes part in the Mail commands names.
const MARKERS: &[&str] = &[
    "com.apple.mail",
    "apple_mail",
    "AppCommand",
    "app_command",
    "APP_COMMANDS",
    "app-commands",
    "MailDraft",
    "MAIL_DRAFTS",
    "mail_handoffs",
    "email_rules",
];

/// Files that name the Mail commands but can't change what a build does.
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
        "scripts/desk/mail-speed/mail_answers.py",
        "judges the replies on a test computer",
    ),
    (
        "scripts/desk/mail-speed/mail_lab.py",
        "the made-up mail server for that",
    ),
    (
        "scripts/desk/mail-speed/mail_signatures.py",
        "judges the signatures on a test computer",
    ),
    (
        "scripts/desk/mail-speed/mail_source.py",
        "judges the reader for one address on a test computer",
    ),
    (
        "scripts/desk/mail-speed/run-mail-answers.sh",
        "checks the replies on a test computer",
    ),
    (
        "scripts/desk/mail-speed/run-mail-limit.sh",
        "fills Mail up to its limit on a test computer",
    ),
    (
        "scripts/desk/mail-speed/run-mail-reply.sh",
        "measures Mail on a test computer",
    ),
    (
        "scripts/desk/mail-speed/run-mail-restart.sh",
        "checks the restart of Mail on a test computer",
    ),
    (
        "scripts/desk/mail-speed/run-mail-signatures.sh",
        "checks the signatures on a test computer",
    ),
    (
        "scripts/desk/mail-speed/run-mail-source.sh",
        "checks the reader for one address on a test computer",
    ),
    (
        "scripts/desk/mail-speed/run-mail-speed.sh",
        "measures Mail on a test computer",
    ),
    (
        "scripts/desk/mail-speed/test_mail_answers.py",
        "tests the judge of the replies",
    ),
    (
        "scripts/desk/mail-speed/test_mail_lab.py",
        "tests the made-up mail server",
    ),
    (
        "scripts/desk/mail-speed/test_mail_limit.py",
        "tests the script for that limit",
    ),
    (
        "scripts/desk/mail-speed/test_mail_restart.py",
        "tests the script for the restart",
    ),
    (
        "scripts/desk/mail-speed/test_mail_signatures.py",
        "tests the judge of the signatures",
    ),
    (
        "scripts/desk/mail-speed/test_mail_source.py",
        "tests the judge of that reader",
    ),
    (
        "scripts/lib/fast-gate-plan.sh",
        "chooses the tests to run before a merge",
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

fn is_mail_source(path: &str, text: &str) -> bool {
    path.to_lowercase().contains("mail") || MARKERS.iter().any(|name| text.contains(name))
}

fn is_reviewed(path: &str) -> bool {
    readers_review_paths::reviewed_paths().any(|reviewed| Path::new(path).starts_with(reviewed))
}

fn mail_sources(root: &Path, directory: &Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(directory).expect("list sources") {
        let path = entry.expect("source entry").path();
        if path.is_dir() {
            // Build output and installed packages are not in the repository.
            if !path.ends_with("target") && !path.ends_with("node_modules") {
                mail_sources(root, &path, found);
            }
            continue;
        }
        let bytes = std::fs::read(&path).expect("read source");
        let relative = path.strip_prefix(root).expect("workspace file");
        let relative = relative.to_string_lossy().replace('\\', "/");
        if is_mail_source(&relative, &String::from_utf8_lossy(&bytes)) {
            found.push(relative);
        }
    }
}

/// A new Mail source file outside the reviewed paths could change after the
/// review without making the key stale.
#[test]
fn every_mail_source_file_is_covered_by_the_review() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let root = root.canonicalize().unwrap();
    let mut sources = Vec::new();
    for directory in ["crates", "scripts", "extension", "abilities", ".github"] {
        mail_sources(&root, &root.join(directory), &mut sources);
    }
    for known in [
        "crates/cerebellum-ability/src/app_command/mod.rs",
        "crates/cerebellum-macos/src/apple_mail/native.rs",
        "crates/cerebellum/src/ability_use/host_command/mail/send.rs",
        "crates/cerebellum/src/email_rules.rs",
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
        "add new Mail files to readers_review_paths.rs, or say here why a build never uses them"
    );

    // A crate of its own, or a script beside the listed ones, is found.
    for (path, text) in [
        ("crates/cerebellum-mail/src/lib.rs", ""),
        (
            "crates/cerebellum-send/src/lib.rs",
            "use crate::email_rules;",
        ),
        ("scripts/build-mail.sh", ""),
    ] {
        assert!(is_mail_source(path, text) && !is_reviewed(path), "{path}");
    }
}
