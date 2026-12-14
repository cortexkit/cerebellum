//! Embed Git provenance at build time so an old artifact cannot claim the
//! revision of the checkout that happens to run it.

use std::path::Path;
use std::process::Command;

pub fn bind() {
    // Worktrees have a .git file, not directory. Resolve the real paths to
    // invalidate cached provenance when HEAD moves or the index is updated.
    let mut watched = Vec::new();
    for name in ["HEAD", "packed-refs", "index"] {
        watched.extend(git_path(name));
    }
    if let Some(branch) = git(["symbolic-ref", "-q", "HEAD"]) {
        watched.extend(git_path(&branch));
    }
    for path in watched {
        if Path::new(&path).exists() {
            println!("cargo:rerun-if-changed={path}");
        }
    }

    // Source archives can build without Git, but cannot claim a revision.
    let rev = git(["rev-parse", "HEAD"]).unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=CEREBELLUM_BUILD_REV={rev}");

    // A plain status command refreshes the watched index, invalidating every
    // subsequent build. A failed status check cannot certify a clean tree.
    #[allow(
        clippy::disallowed_methods,
        reason = "this standalone build script runs Git and never links the browser launcher"
    )]
    let clean = Command::new("git")
        .args(["--no-optional-locks", "status", "--porcelain"])
        .output()
        .is_ok_and(|out| out.status.success() && out.stdout.is_empty());
    println!(
        "cargo:rustc-env=CEREBELLUM_BUILD_TREE={}",
        if clean { "clean" } else { "dirty" }
    );
}

/// One trimmed line of git output, or `None` when git fails or prints nothing.
fn git<const N: usize>(args: [&str; N]) -> Option<String> {
    #[allow(
        clippy::disallowed_methods,
        reason = "this standalone build script runs Git and never links the browser launcher"
    )]
    let output = Command::new("git").args(args).output();
    output
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

fn git_path(name: &str) -> Option<String> {
    git(["rev-parse", "--path-format=absolute", "--git-path", name])
}
