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

fn main() {
    bind_windows_agent_browser_review();
    bind_takeover_timed_approval_review();
    bind_ability_package_host_review();
    bind_macos_ability_readers_review();

    build_provenance::bind();
}

fn bind_macos_ability_readers_review() {
    const KEY: &str = "CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION";
    println!("cargo:rerun-if-env-changed={KEY}");
    println!("cargo:rustc-check-cfg=cfg(macos_ability_readers_reviewed)");
    let revision = std::env::var(KEY).unwrap_or_default();
    let revision = revision.trim();
    assert!(
        !revision.starts_with("desk-check-only/")
            || std::env::var("PROFILE").as_deref() != Ok("release"),
        "{KEY}: desk-check-only/ values must not be used in a release build"
    );
    if !revision.is_empty() && !revision.starts_with("desk-check-only/") {
        // Cargo runs in crates/cerebellum, while the review paths below are
        // relative to the workspace root, just as they are for Git.
        for path in READERS_REVIEWED_PATHS {
            println!("cargo:rerun-if-changed=../../{path}");
        }
        if let Err(message) = check_reviewed_readers_commit(revision) {
            panic!("{KEY} ({revision}): {message}");
        }
    }
    if !revision.is_empty() {
        println!("cargo:rustc-cfg=macos_ability_readers_reviewed");
    }
}

/// The paths the macOS readers review covers. A change to any of them after
/// the reviewed commit makes the key stale: the build refuses it until the
/// changed code is reviewed and a new key is minted. The cerebellum
/// integration test `readers_review_inventory` derives the files that can
/// change the readers from the code and fails unless each is listed here or
/// exempted there with a reason.
const READERS_REVIEWED_PATHS: &[&str] = &[
    ".github/workflows/release.yml",
    "Cargo.toml",
    "Cargo.lock",
    "crates/build-provenance.rs",
    "crates/cerebellum-ability-fda",
    "crates/cerebellum-ability-pim",
    "crates/cerebellum-ability",
    "crates/cerebellum-ability-host/Cargo.toml",
    "crates/cerebellum-bridge-protocol/Cargo.toml",
    "crates/cerebellum-computer/Cargo.toml",
    "crates/cerebellum-core/Cargo.toml",
    "crates/cerebellum-linux/Cargo.toml",
    "crates/cerebellum-macos/Cargo.toml",
    "crates/cerebellum-macos/src",
    "crates/cerebellum-native-host/Cargo.toml",
    "crates/cerebellum-windows/Cargo.toml",
    "crates/cerebellum/Cargo.toml",
    "crates/cerebellum/build.rs",
    "crates/cerebellum/src/ability.rs",
    "crates/cerebellum/src/ability",
    "crates/cerebellum/src/ability_grants",
    "crates/cerebellum/src/ability_helper.rs",
    "crates/cerebellum/src/ability_helper",
    "crates/cerebellum/src/ability_source.rs",
    "crates/cerebellum/src/ability_use.rs",
    "crates/cerebellum/src/ability_use",
    "crates/cerebellum/src/grant_enforcement.rs",
    "crates/cerebellum/src/management_dispatch/ability_access.rs",
    "crates/cerebellum/src/management_dispatch/ability_access",
    "crates/cerebellum/src/planes.rs",
    "crates/cerebellum/src/terminal_arbiter.rs",
    "crates/cerebellum/src/terminal_arbiter",
    "scripts/check-placed-hardening.sh",
    "scripts/desk-build-abilities.sh",
    "scripts/release-build.sh",
    "scripts/release/check-helper-image.sh",
    "scripts/release/helper-cargo-tree-fda.txt",
    "scripts/release/helper-cargo-tree-pim.txt",
    "scripts/release/macos-sign-notarize.sh",
    "scripts/release/verify-assets.sh",
    "scripts/stage.sh",
];

/// A reviewed readers key names the reviewed commit as `<name>@<sha>`. That
/// commit must be an ancestor of the commit being built, and none of the
/// reviewed paths may differ from it, committed or not. release-build.sh
/// checks the ancestry too; checking here as well means a build that skips
/// the script cannot carry a stale key either.
fn check_reviewed_readers_commit(revision: &str) -> Result<(), String> {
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
    let mut diff = vec![
        "diff",
        "--quiet",
        "--no-ext-diff",
        commit.as_str(),
        "HEAD",
        "--",
    ];
    diff.extend_from_slice(READERS_REVIEWED_PATHS);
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
    status.extend_from_slice(READERS_REVIEWED_PATHS);
    let clean = git_capture(&status).is_ok_and(|out| out.status.success() && out.stdout.is_empty());
    if !clean || !git_succeeds(&diff) {
        return Err(format!(
            "the reviewed reader paths changed after {commit}; the key is stale until they are reviewed again"
        ));
    }
    Ok(())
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
