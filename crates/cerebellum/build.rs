//! Bind the commit this binary was built from into the binary itself.
//!
//! Staging asks the artifact what it is and refuses to publish bytes that
//! disagree with the tree. That check is only worth anything if the answer
//! comes from the build rather than from the caller: a rev passed in as an
//! environment variable is a claim the staging script makes about itself, and
//! it stays true-looking when the build it describes did not run.
//!
//! Read here instead, so a reused target directory reports the commit it was
//! actually compiled from.

#[path = "../build-provenance.rs"]
mod build_provenance;
// The build script reads only the keys, not the package metadata.
#[allow(dead_code)]
#[path = "../cerebellum-ability/src/package/builtin/host.rs"]
mod host_builtins;
mod picture_text_review;
mod readers_review_binding;
mod readers_review_paths;
#[path = "../release-cargo-config.rs"]
mod release_cargo_config;
#[path = "../windows-program-linking.rs"]
mod windows_program_linking;

const READERS_REVIEW_KEY: &str = "CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION";

struct MacReviewRevisions {
    readers: Option<String>,
    picture: Option<String>,
}

fn main() {
    refuse_release_desk_probe();
    release_cargo_config::refuse_repository_cargo_config();
    for arg in windows_program_linking::program_link_args() {
        println!("cargo:rustc-link-arg-bins={arg}");
    }
    bind_windows_agent_browser_review();
    bind_takeover_timed_approval_review();
    bind_ability_package_host_review();
    bind_host_builtin_reviews();
    bind_app_commands_review();
    let mac_reviews = MacReviewRevisions {
        readers: review_env(READERS_REVIEW_KEY),
        picture: review_env(picture_text_review::KEY),
    };
    bind_macos_ability_readers_review(&mac_reviews);
    bind_macos_picture_text_review(&mac_reviews);

    build_provenance::bind();
}

fn bind_host_builtin_reviews() {
    let reviewed = host_builtins::HOST_BUILTINS
        .iter()
        .filter_map(|builtin| {
            let key = builtin.review_key;
            println!("cargo:rerun-if-env-changed={key}");
            std::env::var(key)
                .is_ok_and(|revision| !revision.trim().is_empty())
                .then_some(key)
        })
        .collect::<Vec<_>>();
    println!(
        "cargo:rustc-env=CEREBELLUM_BOUND_HOST_BUILTINS={}",
        reviewed.join(",")
    );
}

/// The review keys of the abilities that send commands to another app: Mail,
/// then Photoshop. Each comes with the value tests bind, which attests to no
/// review, so a release build refuses it.
const APP_COMMAND_KEYS: [(&str, &str); 2] = [
    ("CEREBELLUM_APP_COMMANDS_REVIEW_REVISION", "app-commands-ci"),
    (
        "CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION",
        "photoshop-export-ci",
    ),
];

/// Which abilities with app commands this build offers. They share one worker,
/// so its tests and the pretend-app fixture need only one of the keys.
#[derive(Debug, PartialEq, Eq)]
struct AppCommandReviews {
    mail: bool,
    photoshop: bool,
    fixture: bool,
}

fn bind_app_commands_review() {
    println!("cargo:rustc-check-cfg=cfg(app_commands_reviewed)");
    println!("cargo:rustc-check-cfg=cfg(photoshop_export_reviewed)");
    println!("cargo:rustc-check-cfg=cfg(any_app_commands_reviewed)");
    println!("cargo:rustc-check-cfg=cfg(app_commands_test_support)");
    println!("cargo:rustc-check-cfg=cfg(mail_command_worker)");
    let [mail, photoshop] = APP_COMMAND_KEYS.map(|(key, _)| std::env::var(key).unwrap_or_default());
    let reviews = app_command_reviews(
        [&mail, &photoshop],
        std::env::var_os("CARGO_FEATURE_TEST_SUPPORT").is_some(),
        std::env::var("PROFILE").as_deref() == Ok("release"),
    )
    .unwrap_or_else(|message| panic!("{message}"));
    if reviews.fixture {
        println!("cargo:rustc-cfg=app_commands_test_support");
    }
    // Integration tests run the same worker against fake app events on any host.
    if reviews.fixture || std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-cfg=mail_command_worker");
    }
    if reviews.mail {
        println!("cargo:rustc-cfg=app_commands_reviewed");
    }
    if reviews.photoshop {
        println!("cargo:rustc-cfg=photoshop_export_reviewed");
    }
    if reviews.mail || reviews.photoshop {
        println!("cargo:rustc-cfg=any_app_commands_reviewed");
    }
}

/// `revisions` holds the values of `APP_COMMAND_KEYS`, in that order.
fn app_command_reviews(
    revisions: [&str; 2],
    test_support: bool,
    release: bool,
) -> Result<AppCommandReviews, String> {
    let revisions = revisions.map(str::trim);
    if release {
        for ((key, test_value), revision) in APP_COMMAND_KEYS.into_iter().zip(revisions) {
            if test_support && !revision.is_empty() {
                return Err(format!(
                    "{key}: test-support cannot expose the app-commands fixture in a release build"
                ));
            }
            if revision == test_value {
                return Err(format!(
                    "{key}={test_value} is for tests only and must not be used in a release build"
                ));
            }
        }
    }
    let [mail, photoshop] = revisions.map(|revision| !revision.is_empty());
    Ok(AppCommandReviews {
        mail,
        photoshop,
        fixture: test_support && (mail || photoshop),
    })
}

fn refuse_release_desk_probe() {
    let release = std::env::var("PROFILE").as_deref() == Ok("release");
    // Rust flags can set the same cfg without selecting a Cargo feature.
    let desk_probe = std::env::var_os("CARGO_FEATURE_DESK_PROBE").is_some()
        || std::env::var("CARGO_CFG_FEATURE")
            .is_ok_and(|features| features.split(',').any(|feature| feature == "desk-probe"));
    assert!(
        !release || !desk_probe,
        "desk-probe must not be used in a cerebellum release build"
    );
}

fn review_env(key: &str) -> Option<String> {
    println!("cargo:rerun-if-env-changed={key}");
    match std::env::var(key) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => panic!("{key} must be UTF-8"),
    }
}

fn bind_macos_picture_text_review(revisions: &MacReviewRevisions) {
    use picture_text_review::{review_for_target, Review, KEY};

    println!("cargo:rustc-check-cfg=cfg(macos_picture_text_reviewed)");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").expect("Cargo supplies the target OS");
    let Some(Review { sha, activate }) =
        review_for_target(revisions.picture.as_deref(), &target_os)
            .unwrap_or_else(|message| panic!("{KEY}: {message}"))
    else {
        return;
    };

    // Watch the workspace too: a new untracked toolchain file can affect the
    // build before it has an index entry. build_provenance::bind also watches
    // the Git index and HEAD.
    println!("cargo:rerun-if-changed=../..");
    let checked = (|| {
        let commit = reviewed_ancestor(sha)?;
        check_picture_review_index()?;
        check_reviewed_paths(
            &commit,
            picture_text_review::PROTECTED_PATHS,
            "picture-text",
        )?;
        check_reviewed_release_script(
            &commit,
            "picture-text binding line",
            revisions,
            |reviewed, current| {
                picture_text_review::release_script_matches_review(reviewed, current, sha)
            },
        )
    })();
    if let Err(message) = checked {
        panic!("{KEY} ({sha}): {message}");
    }
    if activate {
        println!("cargo:rustc-cfg=macos_picture_text_reviewed");
    }
}

fn check_picture_review_index() -> Result<(), String> {
    let mut args = vec!["ls-files", "-v", "-z", "--"];
    args.extend_from_slice(picture_text_review::PROTECTED_PATHS);
    let output = git_capture(&args)
        .ok()
        .filter(|out| out.status.success())
        .ok_or("Git could not inspect the picture-text index")?;
    // Git status can hide edits to paths marked assume-unchanged or
    // skip-worktree. Accept only ordinary tracked entries in this inventory.
    if output
        .stdout
        .split(|&byte| byte == 0)
        .all(|entry| entry.is_empty() || entry.starts_with(b"H "))
    {
        Ok(())
    } else {
        Err("the picture-text index has entries Git cannot treat as ordinary tracked files".into())
    }
}

fn bind_macos_ability_readers_review(revisions: &MacReviewRevisions) {
    println!("cargo:rustc-check-cfg=cfg(macos_ability_readers_reviewed)");
    let revision = revisions.readers.as_deref().unwrap_or_default().trim();
    let release = std::env::var("PROFILE").as_deref() == Ok("release");
    assert!(
        !revision.starts_with("desk-check-only/") || !release,
        "{READERS_REVIEW_KEY}: desk-check-only/ values must not be used in a release build"
    );
    if !revision.is_empty() && !revision.starts_with("desk-check-only/") {
        // Cargo runs in crates/cerebellum, while the review paths below are
        // relative to the workspace root, just as they are for Git.
        for path in readers_review_paths::reviewed_paths() {
            println!("cargo:rerun-if-changed=../../{path}");
        }
        if release {
            // Cargo cannot watch a glob. An untracked toolchain file can
            // appear at the root, so releases watch the directory as well.
            println!("cargo:rerun-if-changed=../..");
        } else {
            // Keep incremental development builds cacheable. Git's index and
            // HEAD watches below catch newly staged/committed toolchain files.
            for entry in std::fs::read_dir("../..").expect("read workspace root") {
                let entry = entry.expect("read workspace entry");
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with(readers_review_paths::TOOLCHAIN_PREFIX))
                {
                    println!("cargo:rerun-if-changed={}", entry.path().display());
                }
            }
        }
        if let Err(message) = check_reviewed_readers_commit(revision, revisions) {
            panic!("{READERS_REVIEW_KEY} ({revision}): {message}");
        }
    }
    if !revision.is_empty() {
        println!("cargo:rustc-cfg=macos_ability_readers_reviewed");
    }
}

/// A reviewed readers key names the reviewed commit as `<name>@<sha>`. That
/// commit must be an ancestor of the commit being built, and none of the
/// reviewed paths may differ from it, committed or not, except for the one
/// binding line in release-build.sh (see `check_reviewed_release_script`).
/// release-build.sh checks the ancestry too; checking here as well means a
/// build that skips the script cannot carry a stale key either.
fn check_reviewed_readers_commit(
    revision: &str,
    revisions: &MacReviewRevisions,
) -> Result<(), String> {
    let sha = revision
        .rsplit_once('@')
        .filter(|(name, sha)| {
            !name.is_empty()
                && !name.contains('@')
                && (4..=64).contains(&sha.len())
                && sha
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
        .map(|(_, sha)| sha)
        .ok_or("must have the form <name>@<commit sha>")?;
    let commit = reviewed_ancestor(sha)?;
    let toolchain = format!(":(top,glob){}*", readers_review_paths::TOOLCHAIN_PREFIX);
    let exclusions: Vec<_> = readers_review_paths::EXCLUDED
        .iter()
        .map(|(path, _)| format!(":(top,exclude,literal){path}"))
        .collect();
    let mut paths = vec![toolchain.as_str()];
    paths.extend(exclusions.iter().map(String::as_str));
    for path in readers_review_paths::reviewed_paths() {
        paths.push(path);
    }
    check_reviewed_paths(&commit, &paths, "reader")?;
    check_reviewed_release_script(
        &commit,
        "readers binding line",
        revisions,
        readers_review_binding::release_script_matches_review,
    )
}

fn reviewed_ancestor(sha: &str) -> Result<String, String> {
    let commit = git_output(&[
        "rev-parse",
        "--verify",
        "--quiet",
        &format!("{sha}^{{commit}}"),
    ])
    .filter(|commit| commit.starts_with(sha))
    .ok_or("names an unknown or ambiguous commit, or Git is unavailable")?;
    if !git_succeeds(&["merge-base", "--is-ancestor", &commit, "HEAD"]) {
        return Err(format!(
            "{commit} is not an ancestor of the commit being built"
        ));
    }
    Ok(commit)
}

fn check_reviewed_paths(commit: &str, paths: &[&str], subject: &str) -> Result<(), String> {
    // Compare release-build.sh separately so only the relevant binding line can differ.
    let release_script = format!(
        ":(top,exclude,literal){}",
        readers_review_binding::RELEASE_SCRIPT
    );
    let mut diff = vec!["diff", "--quiet", "--no-ext-diff", commit, "HEAD", "--"];
    diff.extend_from_slice(paths);
    diff.push(&release_script);
    // A diff of two commits does not see staged, unstaged or new files. Even
    // ignored additions under these source paths can be inputs to the build.
    let mut status = vec![
        "status",
        "--porcelain",
        "--untracked-files=all",
        "--ignored=matching",
        "--ignore-submodules=none",
        "--",
    ];
    status.extend_from_slice(paths);
    status.push(&release_script);
    let uncommitted = git_capture(&status)
        .ok()
        .filter(|out| out.status.success())
        .ok_or_else(|| format!("Git could not inspect the reviewed {subject} paths"))?
        .stdout;
    if !uncommitted.is_empty() {
        // Usually leftovers of a script or test, so name them: without the
        // names this reads like a source change that needs a new review.
        let listing = String::from_utf8_lossy(&uncommitted);
        let names: Vec<_> = listing.lines().take(5).collect();
        return Err(format!(
            "the reviewed {subject} paths hold files that differ from the commit, and the key is stale while they do: {}",
            names.join(", ")
        ));
    }
    if !git_succeeds(&diff) {
        return Err(format!(
            "the reviewed {subject} paths changed after {commit}; the key is stale until they are reviewed again"
        ));
    }
    Ok(())
}

/// Every copy of the release script (HEAD, index and working tree) must keep
/// the reviewed file mode and match the reviewed text. A combined build must
/// pass the same two-line comparison under each review's own path checks.
fn check_reviewed_release_script(
    commit: &str,
    exception: &str,
    revisions: &MacReviewRevisions,
    matches_review: impl Fn(&str, &str) -> Result<(), &'static str>,
) -> Result<(), String> {
    let script = readers_review_binding::RELEASE_SCRIPT;
    let stale = |detail: &str| {
        format!(
            "{script} changed after {commit} beyond the {exception} ({detail}); the key is stale until it is reviewed again"
        )
    };
    let pathspec = format!(":(top,literal){script}");
    // `git diff --raw` lists a mode change, deletion or type change as well
    // as a content change; only a content change in the same mode may pass
    // on to the text comparison.
    let sides: [&[&str]; 3] = [&[commit, "HEAD"], &["--cached", commit], &[commit]];
    for side in sides {
        let mut args = vec!["diff", "--raw", "--no-renames", "--no-ext-diff"];
        args.extend_from_slice(side);
        args.extend(["--", pathspec.as_str()]);
        let raw = git_capture(&args)
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| String::from_utf8(out.stdout).ok())
            .ok_or_else(|| stale("Git could not compare it"))?;
        for line in raw.lines() {
            let fields: Vec<_> = line
                .split('\t')
                .next()
                .unwrap_or_default()
                .split_whitespace()
                .collect();
            let same_mode_edit = matches!(
                fields.as_slice(),
                [old, new, _, _, "M"] if old.strip_prefix(':') == Some(*new)
            );
            if !same_mode_edit {
                return Err(stale("its mode or type changed, or it was removed"));
            }
        }
    }
    let reviewed = git_blob(&format!("{commit}:{script}"))
        .ok_or_else(|| stale("it cannot be read at the reviewed commit"))?;
    let head =
        git_blob(&format!("HEAD:{script}")).ok_or_else(|| stale("it cannot be read at HEAD"))?;
    let index = git_blob(&format!(":0:{script}"))
        .ok_or_else(|| stale("it cannot be read from the index"))?;
    let root = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(|manifest| std::path::Path::new(&manifest).join("../.."))
        .unwrap_or_else(|| std::path::PathBuf::from("../.."));
    let path = root.join(script);
    let working = std::fs::symlink_metadata(&path)
        .ok()
        .filter(std::fs::Metadata::is_file)
        .and_then(|_| std::fs::read_to_string(&path).ok())
        .ok_or_else(|| stale("the working tree copy is not a readable regular file"))?;
    for current in [head, index, working] {
        if let (Some(reader), Some(picture)) = (&revisions.readers, &revisions.picture) {
            picture_text_review::paired_script_matches_review(&reviewed, &current, reader, picture)
                .map_err(stale)?;
        } else {
            matches_review(&reviewed, &current).map_err(stale)?;
        }
    }
    Ok(())
}

/// The exact bytes of a Git object, without the trimming `git_output` does.
fn git_blob(object: &str) -> Option<String> {
    let output = git_capture(&["cat-file", "blob", object]).ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn git_command(args: &[&str]) -> std::process::Command {
    let mut command = std::process::Command::new("git");
    // Build scripts start in the package directory; the reviewed paths are
    // relative to the workspace root.
    if let Some(manifest) = std::env::var_os("CARGO_MANIFEST_DIR") {
        command.current_dir(std::path::Path::new(&manifest).join("../.."));
    }
    command.args(["--no-optional-locks"]).args(args);
    command
}

#[allow(
    clippy::disallowed_methods,
    reason = "Cargo runs this Git check at build time, outside the browser process and its spawn lock"
)]
fn git_capture(args: &[&str]) -> std::io::Result<std::process::Output> {
    git_command(args).output()
}

fn git_output(args: &[&str]) -> Option<String> {
    let output = git_capture(args).ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

#[allow(
    clippy::disallowed_methods,
    reason = "Cargo runs this Git check at build time, outside the browser process and its spawn lock"
)]
fn git_succeeds(args: &[&str]) -> bool {
    git_command(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn bind_ability_package_host_review() {
    const KEY: &str = "CEREBELLUM_ABILITY_PACKAGE_HOST_REVIEW_REVISION";
    println!("cargo:rerun-if-env-changed={KEY}");
    println!("cargo:rustc-check-cfg=cfg(ability_package_host_reviewed)");
    let revision = std::env::var(KEY).unwrap_or_default();
    if let Err(message) = check_ability_package_host_review(
        &revision,
        std::env::var_os("CARGO_FEATURE_TEST_SUPPORT").is_some(),
        std::env::var("PROFILE").as_deref() == Ok("release"),
    ) {
        panic!("{KEY}: {message}");
    }
    if !revision.trim().is_empty() {
        println!("cargo:rustc-cfg=ability_package_host_reviewed");
    }
}

fn check_ability_package_host_review(
    revision: &str,
    test_support: bool,
    release: bool,
) -> Result<(), &'static str> {
    match revision.trim() {
        "" => Ok(()),
        "ability-package-host-ci" if release => {
            Err("ability-package-host-ci is for tests only and must not be used in a release build")
        }
        "ability-package-host-ci" => Ok(()),
        _ if test_support => {
            Err("test-support cannot be combined with a reviewed ability package host")
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::check_ability_package_host_review as check;
    use super::host_builtins::{HostReach, HOST_BUILTINS};
    use super::{app_command_reviews, AppCommandReviews, APP_COMMAND_KEYS};

    #[test]
    fn app_commands_fixture_is_disabled_in_release() {
        for revision in ["app-commands-ci", " arbitrary-review-revision "] {
            for revisions in [[revision, ""], ["", revision], [revision, revision]] {
                assert!(
                    app_command_reviews(revisions, true, true).is_err(),
                    "release allowed the fixture with revisions {revisions:?}"
                );
                assert!(app_command_reviews(revisions, true, false).unwrap().fixture);
                assert!(
                    !app_command_reviews(revisions, false, false)
                        .unwrap()
                        .fixture
                );
            }
        }
        for release in [false, true] {
            let none = app_command_reviews([" \t", ""], true, release).unwrap();
            assert!(!none.fixture && !none.mail && !none.photoshop);
        }
    }

    #[test]
    fn each_app_command_key_offers_only_its_own_ability() {
        let review = " some-review/v1@0123abcd ";
        for release in [false, true] {
            for (mail, photoshop) in [(false, false), (true, false), (false, true), (true, true)] {
                let value = |bound| if bound { review } else { "" };
                assert_eq!(
                    app_command_reviews([value(mail), value(photoshop)], false, release),
                    Ok(AppCommandReviews {
                        mail,
                        photoshop,
                        fixture: false
                    })
                );
            }
        }
    }

    #[test]
    fn a_release_build_refuses_each_app_command_test_value() {
        let review = "some-review/v1@0123abcd";
        for revisions in [
            ["app-commands-ci", ""],
            ["app-commands-ci", review],
            [" app-commands-ci ", ""],
            ["", "photoshop-export-ci"],
            [review, "photoshop-export-ci"],
            ["", " photoshop-export-ci "],
        ] {
            assert!(
                app_command_reviews(revisions, false, true).is_err(),
                "release accepted {revisions:?}"
            );
            assert!(app_command_reviews(revisions, false, false).is_ok());
        }
    }

    #[test]
    fn the_app_command_keys_are_those_of_the_built_ins_that_declare_commands() {
        let declared: Vec<_> = HOST_BUILTINS
            .iter()
            .filter(|builtin| builtin.reach == HostReach::AppCommands)
            .map(|builtin| builtin.review_key)
            .collect();
        assert_eq!(declared, APP_COMMAND_KEYS.map(|(key, _)| key));
    }

    #[test]
    fn reviewed_ability_package_host_cannot_compile_test_support() {
        for release in [false, true] {
            assert!(check("ability-package-host-review/v1@reviewed", true, release).is_err());
            assert!(check("ability-package-host-review/v1@reviewed", false, release).is_ok());
            assert!(check("", true, release).is_ok());
        }
        assert!(check("ability-package-host-ci", true, false).is_ok());
        assert!(check(" ability-package-host-ci ", false, true).is_err());
    }
}

fn bind_takeover_timed_approval_review() {
    const KEY: &str = "CEREBELLUM_TAKEOVER_TIMED_APPROVAL_REVIEW_REVISION";
    println!("cargo:rerun-if-env-changed={KEY}");
    println!("cargo:rustc-check-cfg=cfg(takeover_timed_approval_reviewed)");
    let revision = std::env::var(KEY).unwrap_or_default();
    if !revision.trim().is_empty() {
        assert!(
            revision != "takeover-timed-approval-ci"
                || std::env::var("PROFILE").as_deref() != Ok("release"),
            "{KEY}=takeover-timed-approval-ci is for CI tests only and must not be used in a release build"
        );
        println!("cargo:rustc-cfg=takeover_timed_approval_reviewed");
    }
}

fn bind_windows_agent_browser_review() {
    const KEY: &str = "CEREBELLUM_WINDOWS_AGENT_BROWSER_REVIEW_REVISION";
    println!("cargo:rerun-if-env-changed={KEY}");
    println!("cargo:rustc-check-cfg=cfg(windows_agent_browser_reviewed)");
    // Keep the Windows launcher and its test hooks out of builds without a review.
    let revision = std::env::var(KEY).unwrap_or_default();
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() && !revision.trim().is_empty() {
        assert!(
            revision != "windows-browser-ci" || std::env::var("PROFILE").as_deref() != Ok("release"),
            "{KEY}=windows-browser-ci is for CI tests only and must not be used in a Windows release build"
        );
        println!("cargo:rustc-cfg=windows_agent_browser_reviewed");
    }
}
