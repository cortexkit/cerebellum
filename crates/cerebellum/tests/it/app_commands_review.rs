//! The review keys of both Apple Mail abilities and Photoshop export: their forms, their lines in
//! release-build.sh and the files they cover. These call the code build.rs
//! uses, without Git. scripts/test-reader-review-key-cache.sh runs the build
//! script itself.

use std::path::Path;

use super::picture_text_review::review as picture_text_review;
use super::readers_review_binding::binding as readers_review_binding;
use super::readers_review_inventory::readers_review_paths;

#[path = "../../app_commands_review.rs"]
mod review;

use readers_review_binding::{without_bound_lines, Binding, READERS};
use review::{CommandsKey, Revision, ADDRESS, COMMANDS, PHOTOSHOP};

const RELEASE_SCRIPT: &str = include_str!("../../../../scripts/release-build.sh");
const REVISION: &str = "macos-app-commands-review/v1@012abcd";
const ADDRESS_REVISION: &str = "mail-address-review/v1@345abcd";
const PHOTOSHOP_REVISION: &str = "macos-photoshop-export-review/v1@456abcd";
/// Each command key with its line, and the value that other tests bind it with.
const MAIL_KEYS: [(CommandsKey, &str, &str); 3] = [
    (COMMANDS, REVISION, "app-commands-ci"),
    (ADDRESS, ADDRESS_REVISION, "mail-address-ci"),
    (PHOTOSHOP, PHOTOSHOP_REVISION, "photoshop-export-ci"),
];

#[test]
fn only_the_exact_form_binds_an_optimised_build() {
    let full = "0123456789abcdef0123456789abcdef01234567";
    for (key, revision, for_tests) in MAIL_KEYS {
        let name = key.binding.name;
        let short = revision.strip_prefix(name).unwrap();
        let named = |sha: &str| format!("{name}{sha}");
        for release in [false, true] {
            assert_eq!(key.parse("", release), Ok(Revision::Unbound));
            assert_eq!(key.parse(revision, release), Ok(Revision::Reviewed(short)));
            assert_eq!(
                key.parse(&named(full), release),
                Ok(Revision::Reviewed(full))
            );
            for refused in [
                " ".to_owned(),
                "x".to_owned(),
                short.to_owned(),
                format!("{for_tests} "),
                "mail-recordings-test".to_owned(),
                "macos-ability-readers-review/v1@012abcd".to_owned(),
                revision.replace("/v1@", "/v2@"),
                named(""),
                named("012abc"),
                named("012Abcd"),
                named("refs/heads/main"),
                named(&format!("{full}8")),
                format!(" {revision}"),
                format!("{revision} "),
                format!("{revision}\n"),
            ] {
                assert!(key.parse(&refused, release).is_err(), "{refused:?}");
            }
        }
        for unreviewed in [for_tests, "desk-check-only/x"] {
            assert_eq!(key.parse(unreviewed, false), Ok(Revision::Unreviewed));
            assert!(key.parse(unreviewed, true).is_err(), "{unreviewed}");
        }
        // One key's value never binds the other.
        for (other, revision, for_tests) in MAIL_KEYS {
            if other.binding.key != key.binding.key {
                assert!(key.parse(revision, false).is_err());
                assert!(key.parse(for_tests, false).is_err());
            }
        }
    }
}

/// Every key whose reviewed commit build.rs compares with the tree, with a value.
fn all_keys() -> [(Binding, &'static str); 5] {
    [
        (READERS, "macos-ability-readers-review/v1@789abcd"),
        (
            picture_text_review::BINDING,
            "macos-picture-text-review/v1@789abcd",
        ),
        (COMMANDS.binding, REVISION),
        (ADDRESS.binding, ADDRESS_REVISION),
        (PHOTOSHOP.binding, PHOTOSHOP_REVISION),
    ]
}

/// release-build.sh without the lines of the keys that these tests bind. A
/// release branch already has some of them.
///
/// So no test here judges the real key lines. build.rs compares the real script
/// with the reviewed commit and stops the build if anything else changed.
fn unbound_script() -> String {
    let keys = all_keys().map(|(binding, _)| binding.key);
    let bound = |line: &&str| {
        keys.iter()
            .any(|key| line.starts_with(&format!("export {key}=")))
    };
    let lines = RELEASE_SCRIPT.split_inclusive('\n');
    lines.filter(|line| !bound(line)).collect()
}

/// `script` with a line for `binding` directly below its anchor.
fn bound(script: &str, binding: &Binding, revision: &str) -> String {
    let anchor = format!("{}\n", binding.anchor);
    assert_eq!(script.matches(&anchor).count(), 1, "{}", binding.key);
    let line = format!("{anchor}export {}={revision}\n", binding.key);
    script.replacen(&anchor, &line, 1)
}

#[test]
fn the_release_script_may_gain_only_the_line_below_the_anchor() {
    let script = unbound_script();
    for (key, revision, for_tests) in MAIL_KEYS {
        let binding = key.binding;
        let check = |current: &str| binding.script_matches_review(&script, current);
        let with_key = bound(&script, &binding, revision);
        assert_eq!(check(&script), Ok(()));
        assert_eq!(check(&with_key), Ok(()));
        let line = format!("export {}={revision}", binding.key);
        for changed in [
            format!("{with_key}echo unreviewed\n"),
            format!("{script}{line}\n"),
            with_key.replace(&line, &format!("{line}; echo unreviewed")),
            with_key.replace(&line, &format!("{line}\n{line}")),
            with_key.replace(&line, &format!("export {}={for_tests}", binding.key)),
            with_key.replace(&line, &format!("export {}=\"{revision}\"", binding.key)),
            script.replace(binding.anchor, "# another anchor"),
        ] {
            assert!(check(&changed).is_err(), "{}", binding.key);
        }
    }
}

/// The keys can be bound in any order, also when each review saw a script that
/// already had the lines of some others.
#[test]
fn keys_bound_together_do_not_make_each_other_stale() {
    let all = all_keys();
    let bind = |script: String, keys: &[(Binding, &str)]| {
        keys.iter().fold(script, |script, (binding, revision)| {
            bound(&script, binding, revision)
        })
    };
    let unbound = unbound_script();
    let script = bind(unbound.clone(), &all);
    for &(binding, _) in &all[2..] {
        let others: Vec<_> = all
            .into_iter()
            .filter(|(other, _)| other.key != binding.key)
            .collect();
        let current = without_bound_lines(script.clone(), &others).unwrap();
        for already_bound in 0..=others.len() {
            let reviewed = bind(unbound.clone(), &others[..already_bound]);
            let reviewed = without_bound_lines(reviewed, &others).unwrap();
            assert_eq!(binding.script_matches_review(&reviewed, &current), Ok(()));
        }
    }
    // The readers and picture-text keys pass their common check with the Mail and
    // Photoshop lines set aside.
    let pair = without_bound_lines(script, &all[2..]).unwrap();
    let [(_, readers), (_, picture), ..] = all;
    assert_eq!(
        picture_text_review::paired_script_matches_review(&unbound, &pair, readers, picture),
        Ok(())
    );
}

/// The line of another key is set aside only in its place, only once, and only
/// with the value that this build is bound with.
#[test]
fn any_other_line_of_another_key_makes_the_review_stale() {
    let unbound = unbound_script();
    for mine in [COMMANDS.binding, ADDRESS.binding, PHOTOSHOP.binding] {
        for (other, revision) in all_keys() {
            if other.key == mine.key {
                continue;
            }
            let check = |current: String| {
                let others = [(other, revision)];
                let current = without_bound_lines(current, &others)?;
                mine.script_matches_review(&unbound, &current)
            };
            let right = bound(&unbound, &other, revision);
            assert_eq!(check(right.clone()), Ok(()));
            let line = format!("export {}={revision}\n", other.key);
            let elsewhere = format!("{unbound}{line}");
            let twice = right.replace(&line, &line.repeat(2));
            let another_value = bound(&unbound, &other, &format!("{}7654321", other.name));
            let command = bound(&unbound, &other, "$(echo unreviewed)");
            for changed in [elsewhere, twice, another_value, command] {
                assert!(check(changed).is_err(), "{} beside {}", other.key, mine.key);
            }
        }
    }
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
    "mail-events",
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
        "scripts/desk/run-notes-check.sh",
        "starts the attended check of Notes",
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
        "tests the pre-merge planner, including which suites an email rules change selects",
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
        "crates/cerebellum-permissions/src/email_rules.rs",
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
