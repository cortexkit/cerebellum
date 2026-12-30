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

mod app_commands_review;
#[path = "../build-provenance.rs"]
mod build_provenance;
// The build script reads only the keys, not the package metadata.
#[allow(dead_code)]
#[path = "../cerebellum-ability/src/package/builtin/host.rs"]
mod host_builtins;
#[path = "../cerebellum-macos/program_linking.rs"]
mod macos_program_linking;
mod picture_text_review;
mod readers_review_binding;
mod readers_review_paths;
#[path = "../release-cargo-config.rs"]
mod release_cargo_config;
mod review_copy_driver;
#[path = "../windows-program-linking.rs"]
mod windows_program_linking;

use std::collections::HashSet;

use cortexkit_windows_program_info::{embed, module_name, Program};
use readers_review_binding::Binding;

const READERS_REVIEW_KEY: &str = readers_review_binding::READERS.key;

/// The review keys whose reviewed commit is compared with the tree.
struct MacReviewRevisions {
    readers: Option<String>,
    picture: Option<String>,
    commands: Option<String>,
    mail_address: Option<String>,
}

impl MacReviewRevisions {
    /// The lines of all these keys that this build is bound with, but those of
    /// the keys `own`, whose check looks at its own line itself.
    fn others(&self, own: &[&str]) -> OtherBindings<'_> {
        let all = [
            (readers_review_binding::READERS, &self.readers),
            (picture_text_review::BINDING, &self.picture),
            (app_commands_review::COMMANDS.binding, &self.commands),
            (app_commands_review::ADDRESS.binding, &self.mail_address),
        ];
        all.into_iter()
            .filter(|(binding, _)| !own.contains(&binding.key))
            .filter_map(|(binding, revision)| {
                let revision = revision.as_deref()?;
                binding.reviewed_commit(revision)?;
                Some((binding, revision))
            })
            .collect()
    }
}

/// The lines of the other keys bound in this build, for
/// [`readers_review_binding::without_bound_lines`].
type OtherBindings<'a> = Vec<(Binding, &'a str)>;

fn main() {
    refuse_release_desk_probe();
    release_cargo_config::refuse_repository_cargo_config();
    macos_program_linking::sign_on_intel();
    for arg in windows_program_linking::program_link_args() {
        println!("cargo:rustc-link-arg-bins={arg}");
    }
    bind_windows_agent_browser_review();
    bind_takeover_timed_approval_review();
    bind_ability_package_host_review();
    bind_permission_notice_review();
    bind_review_copy_driver();
    let mac_reviews = MacReviewRevisions {
        readers: review_env(READERS_REVIEW_KEY),
        picture: review_env(picture_text_review::KEY),
        commands: review_env(app_commands_review::COMMANDS.binding.key),
        mail_address: review_env(app_commands_review::ADDRESS.binding.key),
    };
    bind_mail_reviews(&mac_reviews);
    bind_macos_ability_readers_review(&mac_reviews);
    bind_macos_picture_text_review(&mac_reviews);

    // The name that Windows shows in its Task Manager and the firewall's question.
    embed(&Program {
        file: "ck-cerebellum",
        description: module_name("cerebellum"),
        version: env!("CARGO_PKG_VERSION"),
    });
    build_provenance::bind();
}

/// The keys of the two Mail abilities. Either brings the code that hands an email
/// to Mail.
fn bind_mail_reviews(revisions: &MacReviewRevisions) {
    use app_commands_review::{ADDRESS, COMMANDS};

    for cfg in [
        "mail_address_reviewed",
        "mail_reviewed",
        "app_commands_reviewed",
        "app_commands_test_support",
        "mail_command_worker",
    ] {
        println!("cargo:rustc-check-cfg=cfg({cfg})");
    }
    let release = std::env::var("PROFILE").as_deref() == Ok("release");
    let commands = mail_key_is_bound(&COMMANDS, &revisions.commands, revisions, release);
    let address = mail_key_is_bound(&ADDRESS, &revisions.mail_address, revisions, release);

    let fixture = app_commands_fixture(
        revisions.commands.as_deref().unwrap_or_default(),
        std::env::var_os("CARGO_FEATURE_TEST_SUPPORT").is_some(),
        release,
    )
    .unwrap_or_else(|message| panic!("{}: {message}", COMMANDS.binding.key));
    if fixture {
        println!("cargo:rustc-cfg=app_commands_test_support");
    }
    // Integration tests run the same worker against fake Mail events on any host.
    if fixture || std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-cfg=mail_command_worker");
    }
    if commands {
        println!("cargo:rustc-cfg=app_commands_reviewed");
    }
    if address {
        println!("cargo:rustc-cfg=mail_address_reviewed");
    }
    if commands || address {
        println!("cargo:rustc-cfg=mail_reviewed");
    }

    let bound = [(COMMANDS, commands), (ADDRESS, address)];
    let builtins = host_builtins::HOST_BUILTINS.iter().filter_map(|builtin| {
        let key = bound
            .iter()
            .find(|(key, _)| key.binding.key == builtin.review_key);
        let (key, bound) = key.expect("each ability that the host runs has one of the Mail keys");
        bound.then_some(key.binding.key)
    });
    println!(
        "cargo:rustc-env=CEREBELLUM_BOUND_HOST_BUILTINS={}",
        builtins.collect::<Vec<_>>().join(",")
    );
}

/// Whether the build carries this key. A key that names a reviewed commit stops
/// the build unless the reviewed code is still the code being built.
fn mail_key_is_bound(
    mail: &app_commands_review::MailKey,
    revision: &Option<String>,
    revisions: &MacReviewRevisions,
    release: bool,
) -> bool {
    use app_commands_review::Revision;

    let key = mail.binding.key;
    let revision = revision.as_deref().unwrap_or_default();
    let bound = mail
        .parse(revision, release)
        .unwrap_or_else(|message| panic!("{key}: {message}"));
    if let Revision::Reviewed(sha) = bound {
        watch_reviewed_tree(release);
        if let Err(message) = check_reviewed_mail_commit(&mail.binding, sha, revisions) {
            panic!("{key} ({revision}): {message}");
        }
    }
    bound != Revision::Unbound
}

/// The rules are those of the readers key: the reviewed commit must be an
/// ancestor of the commit being built, and none of the reviewed paths may
/// differ from it apart from the binding lines in release-build.sh.
fn check_reviewed_mail_commit(
    binding: &Binding,
    sha: &str,
    revisions: &MacReviewRevisions,
) -> Result<(), String> {
    let commit = reviewed_ancestor(sha)?;
    let paths = reviewed_pathspecs();
    let paths: Vec<_> = paths.iter().map(String::as_str).collect();
    check_index(&paths, "Mail")?;
    check_reviewed_paths(&commit, &paths, "Mail")?;
    check_reviewed_release_script(
        &commit,
        "Mail binding line",
        &revisions.others(&[binding.key]),
        |reviewed, current| binding.script_matches_review(reviewed, current),
    )
}

fn app_commands_fixture(
    revision: &str,
    test_support: bool,
    release: bool,
) -> Result<bool, &'static str> {
    let fixture = test_support && !revision.trim().is_empty();
    if fixture && release {
        return Err("test-support cannot expose the app-commands fixture in a release build");
    }
    Ok(fixture)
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
        check_index(picture_text_review::PROTECTED_PATHS, "picture-text")?;
        check_reviewed_paths(
            &commit,
            picture_text_review::PROTECTED_PATHS,
            "picture-text",
        )?;
        check_reviewed_release_script(
            &commit,
            "picture-text binding line",
            &beside_readers_and_picture(revisions),
            |reviewed, current| {
                paired_or(revisions, reviewed, current, |reviewed, current| {
                    picture_text_review::release_script_matches_review(reviewed, current, sha)
                })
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

fn check_index(paths: &[&str], subject: &str) -> Result<(), String> {
    let mut args = vec!["ls-files", "-v", "-z", "--"];
    args.extend_from_slice(paths);
    let output = git_capture(&args)
        .ok()
        .filter(|out| out.status.success())
        .ok_or_else(|| format!("Git could not inspect the {subject} index"))?;
    // Git status can hide edits to paths marked assume-unchanged or
    // skip-worktree. Accept only ordinary tracked entries in this inventory.
    if output
        .stdout
        .split(|&byte| byte == 0)
        .all(|entry| entry.is_empty() || entry.starts_with(b"H "))
    {
        Ok(())
    } else {
        Err(format!(
            "the {subject} index has entries Git cannot treat as ordinary tracked files"
        ))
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
        watch_reviewed_tree(release);
        if let Err(message) = check_reviewed_readers_commit(revision, revisions) {
            panic!("{READERS_REVIEW_KEY} ({revision}): {message}");
        }
    }
    if !revision.is_empty() {
        println!("cargo:rustc-cfg=macos_ability_readers_reviewed");
    }
}

/// Rerun the build script when a path covered by a review changes.
fn watch_reviewed_tree(release: bool) {
    // Cargo runs in crates/cerebellum, while the review paths below are
    // relative to the workspace root, just as they are for Git.
    for path in readers_review_paths::reviewed_paths() {
        println!("cargo:rerun-if-changed=../../{path}");
    }
    if release {
        // Cargo cannot watch a glob. An untracked toolchain file can
        // appear at the root, so releases watch the directory as well.
        println!("cargo:rerun-if-changed=../..");
        return;
    }
    // Keep incremental development builds cacheable. Git's index and
    // HEAD watches catch newly staged/committed toolchain files.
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
    let paths = reviewed_pathspecs();
    let paths: Vec<_> = paths.iter().map(String::as_str).collect();
    check_index(&paths, "reader")?;
    check_reviewed_paths(&commit, &paths, "reader")?;
    check_reviewed_release_script(
        &commit,
        "readers binding line",
        &beside_readers_and_picture(revisions),
        |reviewed, current| {
            paired_or(
                revisions,
                reviewed,
                current,
                readers_review_binding::release_script_matches_review,
            )
        },
    )
}

/// The readers and picture-text checks know each other's line already
/// ([`paired_or`]).
fn beside_readers_and_picture(revisions: &MacReviewRevisions) -> OtherBindings<'_> {
    revisions.others(&[READERS_REVIEW_KEY, picture_text_review::KEY])
}

/// A build with both the readers and the picture-text key must pass their
/// common comparison. With one of them, `matches_review` decides.
fn paired_or(
    revisions: &MacReviewRevisions,
    reviewed: &str,
    current: &str,
    matches_review: impl Fn(&str, &str) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    if let (Some(reader), Some(picture)) = (&revisions.readers, &revisions.picture) {
        picture_text_review::paired_script_matches_review(reviewed, current, reader, picture)
    } else {
        matches_review(reviewed, current)
    }
}

/// The paths of `readers_review_paths` as Git takes them.
fn reviewed_pathspecs() -> Vec<String> {
    let toolchain = format!(":(top,glob){}*", readers_review_paths::TOOLCHAIN_PREFIX);
    let exclusions = readers_review_paths::EXCLUDED
        .iter()
        .map(|(path, _)| format!(":(top,exclude,literal){path}"));
    std::iter::once(toolchain)
        .chain(exclusions)
        .chain(readers_review_paths::reviewed_paths().map(str::to_owned))
        .collect()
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
    let mut diff = vec![
        "diff",
        "--quiet",
        "--no-ext-diff",
        // Otherwise .gitmodules, which nobody reviews, could hide a submodule.
        "--ignore-submodules=none",
        commit,
        "HEAD",
        "--",
    ];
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
    let unreadable = || format!("Git could not inspect the reviewed {subject} paths");
    let differ = |names: &[&str]| {
        // Usually leftovers of a script or test, so name them: without the
        // names this reads like a source change that needs a new review.
        let names = names.iter().take(5).copied().collect::<Vec<_>>();
        format!(
            "the reviewed {subject} paths hold files that differ from the commit, and the key is stale while they do: {}",
            names.join(", ")
        )
    };
    let uncommitted = git_capture(&status)
        .ok()
        .filter(|out| out.status.success())
        .ok_or_else(unreadable)?
        .stdout;
    if !uncommitted.is_empty() {
        let listing = String::from_utf8_lossy(&uncommitted);
        return Err(differ(&listing.lines().collect::<Vec<_>>()));
    }
    if !git_succeeds(&diff) {
        return Err(format!(
            "the reviewed {subject} paths changed after {commit}; the key is stale until they are reviewed again"
        ));
    }
    // Status can still be told by a local filter that a changed file is the
    // committed one. So compare the bytes too.
    let mut listed = vec!["ls-files", "-z", "--"];
    listed.extend_from_slice(paths);
    listed.push(&release_script);
    let listed = git_paths(&listed).ok_or_else(unreadable)?;
    let changed = FILES_UNLIKE_HEAD
        .get_or_init(files_unlike_head)
        .as_ref()
        .ok_or_else(unreadable)?;
    let changed: Vec<_> = listed
        .iter()
        .filter(|path| changed.contains(*path))
        .map(String::as_str)
        .collect();
    if !changed.is_empty() {
        return Err(differ(&changed));
    }
    Ok(())
}

/// Read once for all keys: this takes about half a second.
static FILES_UNLIKE_HEAD: std::sync::OnceLock<Option<HashSet<String>>> = std::sync::OnceLock::new();

/// Every file of HEAD whose bytes in the folder that Cargo compiles are others, or
/// that isn't a regular file there. `None` if that can't be read.
#[allow(
    clippy::disallowed_methods,
    reason = "Cargo runs this Git check at build time, outside the browser process and its spawn lock"
)]
fn files_unlike_head() -> Option<HashSet<String>> {
    let root = workspace_root();
    let tree = git_paths(&["ls-tree", "-r", "-z", "--full-tree", "HEAD"])?;
    let mut unlike = HashSet::new();
    let (mut committed, mut names) = (Vec::new(), String::new());
    for entry in &tree {
        // "<mode> <type> <object>\t<path>"
        let (object, path) = entry.split_once('\t')?;
        let object = object.rsplit(' ').next()?;
        let file = root.join(path);
        let regular = std::fs::symlink_metadata(&file).is_ok_and(|found| found.is_file());
        // A line for each file is what Git reads below.
        match file.to_str().filter(|name| regular && !name.contains('\n')) {
            Some(name) => {
                names.push_str(name);
                names.push('\n');
                committed.push((object, path));
            }
            None => {
                unlike.insert(path.to_owned());
            }
        }
    }
    let list = std::path::Path::new(&std::env::var_os("OUT_DIR")?).join("files-of-head");
    std::fs::write(&list, names).ok()?;
    let hashed = git_command(&["hash-object", "--no-filters", "--stdin-paths"])
        .ok()?
        .stdin(std::fs::File::open(&list).ok()?)
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    let hashed = String::from_utf8(hashed.stdout).ok()?;
    let hashed: Vec<_> = hashed.lines().collect();
    if hashed.len() != committed.len() {
        return None;
    }
    for ((object, path), hashed) in committed.into_iter().zip(hashed) {
        if object != hashed {
            unlike.insert(path.to_owned());
        }
    }
    Some(unlike)
}

/// Every copy of the release script (HEAD, index and working tree) must keep
/// the reviewed file mode and match the reviewed text. The lines of `others`
/// are set aside in both texts first.
fn check_reviewed_release_script(
    commit: &str,
    exception: &str,
    others: &OtherBindings<'_>,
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
    let path = workspace_root().join(script);
    let working = std::fs::symlink_metadata(&path)
        .ok()
        .filter(std::fs::Metadata::is_file)
        .and_then(|_| std::fs::read_to_string(&path).ok())
        .ok_or_else(|| stale("the working tree copy is not a readable regular file"))?;
    let alone = |text| readers_review_binding::without_bound_lines(text, others);
    let reviewed = alone(reviewed).map_err(stale)?;
    for current in [head, index, working] {
        let current = alone(current).map_err(stale)?;
        matches_review(&reviewed, &current).map_err(stale)?;
    }
    Ok(())
}

fn workspace_root() -> std::path::PathBuf {
    std::env::var_os("CARGO_MANIFEST_DIR")
        .map(|manifest| std::path::Path::new(&manifest).join("../.."))
        .unwrap_or_else(|| std::path::PathBuf::from("../.."))
}

/// The entries of a Git answer that ends each one with a zero byte.
fn git_paths(args: &[&str]) -> Option<Vec<String>> {
    let output = git_capture(args).ok()?;
    if !output.status.success() {
        return None;
    }
    let entries = String::from_utf8(output.stdout).ok()?;
    let entries = entries.split('\0').filter(|entry| !entry.is_empty());
    Some(entries.map(str::to_owned).collect())
}

/// The exact bytes of a Git object, without the trimming `git_output` does.
fn git_blob(object: &str) -> Option<String> {
    let output = git_capture(&["cat-file", "blob", object]).ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn git_command(args: &[&str]) -> std::io::Result<std::process::Command> {
    let mut command = build_provenance::git_command()
        .ok_or_else(|| std::io::Error::other("Git finds no repository at the workspace root"))?;
    command.args(args);
    Ok(command)
}

#[allow(
    clippy::disallowed_methods,
    reason = "Cargo runs this Git check at build time, outside the browser process and its spawn lock"
)]
fn git_capture(args: &[&str]) -> std::io::Result<std::process::Output> {
    git_command(args)?.output()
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
        .and_then(|mut command| {
            command
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
        })
        .is_ok_and(|status| status.success())
}

/// Compile in the agent that may drive the desktop app's review copy. The
/// crate reads `CEREBELLUM_BUILD_REVIEW_COPY_DRIVER`, which is always set and
/// is empty when the build names no agent.
fn bind_review_copy_driver() {
    use review_copy_driver::{parse, KEY};

    let value = review_env(KEY).unwrap_or_default();
    let driver = parse(&value).unwrap_or_else(|message| panic!("{KEY}: {message}"));
    println!(
        "cargo:rustc-env=CEREBELLUM_BUILD_REVIEW_COPY_DRIVER={}",
        driver.unwrap_or_default()
    );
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
    use super::app_commands_fixture;
    use super::check_ability_package_host_review as check;
    use super::permission_notice_reviewed;

    #[test]
    fn only_a_well_formed_key_switches_the_permission_notices_on() {
        let reviewed = "permission-notice-review/v1@0123abc";
        for release in [false, true] {
            assert_eq!(permission_notice_reviewed("", release), Ok(false));
            assert_eq!(permission_notice_reviewed(reviewed, release), Ok(true));
            for mistyped in [
                "x",
                "permission-notice-review/v1@",
                "permission-notice-review/v2@0123abc",
                " ",
            ] {
                assert!(permission_notice_reviewed(mistyped, release).is_err());
            }
        }
        assert_eq!(
            permission_notice_reviewed("permission-notice-ci", false),
            Ok(true)
        );
        assert!(permission_notice_reviewed("permission-notice-ci", true).is_err());
    }

    #[test]
    fn app_commands_fixture_is_disabled_in_release() {
        for revision in ["app-commands-ci", " arbitrary-review-revision "] {
            assert!(
                app_commands_fixture(revision, true, true).is_err(),
                "release allowed the fixture with revision {revision:?}"
            );
            assert_eq!(app_commands_fixture(revision, true, false), Ok(true));
            assert_eq!(app_commands_fixture(revision, false, true), Ok(false));
        }
        assert_eq!(app_commands_fixture(" \t", true, true), Ok(false));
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

/// The watch for macOS's permission windows. Without the key a build has no
/// observer, setting or operation for it.
fn bind_permission_notice_review() {
    const KEY: &str = "CEREBELLUM_PERMISSION_NOTICE_REVIEW_REVISION";
    println!("cargo:rustc-check-cfg=cfg(permission_notice_reviewed)");
    let revision = review_env(KEY).unwrap_or_default();
    match permission_notice_reviewed(
        &revision,
        std::env::var("PROFILE").as_deref() == Ok("release"),
    ) {
        Ok(true) => println!("cargo:rustc-cfg=permission_notice_reviewed"),
        Ok(false) => {}
        Err(message) => panic!("{KEY}: {message}"),
    }
}

/// A mistyped key must stop the build, not quietly ship without the part it
/// was meant to switch on. release-build.sh checks that the commit exists and
/// is an ancestor of the build.
fn permission_notice_reviewed(revision: &str, release: bool) -> Result<bool, &'static str> {
    match revision {
        "" => Ok(false),
        "permission-notice-ci" if release => {
            Err("permission-notice-ci is for tests only and must not be used in a release build")
        }
        "permission-notice-ci" => Ok(true),
        _ => revision
            .strip_prefix("permission-notice-review/v1@")
            .filter(|sha| {
                (7..=40).contains(&sha.len())
                    && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
            .map(|_| true)
            .ok_or("must have the form permission-notice-review/v1@<7–40 lowercase hex digits>"),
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
