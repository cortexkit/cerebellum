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
    let ask = |arguments: &[&str]| {
        git_command()
            .and_then(|mut command| command.args(arguments).output().ok())
            .filter(|out| out.status.success())
            .map(|out| out.stdout)
    };
    let changed = ask(&[
        "status",
        "--porcelain",
        "--untracked-files=all",
        "--ignore-submodules=none",
    ]);
    // Status says nothing about a file that is marked in the index as not to be
    // looked at. Without such a mark, each line begins with "H ".
    let marked = ask(&["ls-files", "-v"]);
    let clean = changed.is_some_and(|out| out.is_empty())
        && marked.is_some_and(|out| {
            out.split(|byte| *byte == b'\n')
                .all(|line| line.is_empty() || line.starts_with(b"H "))
        });
    println!(
        "cargo:rustc-env=CEREBELLUM_BUILD_TREE={}",
        if clean { "clean" } else { "dirty" }
    );
}

/// Git at the root of the workspace that Cargo compiles, for checks that must not
/// believe what the local repository is set to: `core.worktree` makes Git look at
/// another folder, a replaced commit shows another tree, and a program named as
/// fsmonitor says which files changed. Variables such as `GIT_DIR` are left out for
/// the same reason. `None` if Git finds no repository.
#[allow(
    clippy::disallowed_methods,
    reason = "this standalone build script runs Git and never links the browser launcher"
)]
pub fn git_command() -> Option<Command> {
    // Build scripts start in the package directory, two levels below the root.
    let root = Path::new(&std::env::var_os("CARGO_MANIFEST_DIR")?).join("../..");
    let plain = || {
        let mut command = Command::new("git");
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("GIT_") {
                command.env_remove(name);
            }
        }
        command.current_dir(&root);
        command
    };
    // Git looks for this directory from the current one upwards, also through the
    // .git file of a linked worktree. No setting changes that.
    let found = plain()
        .args(["rev-parse", "--absolute-git-dir"])
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    let git_dir = String::from_utf8(found.stdout).ok()?;
    let mut command = plain();
    command
        .args(["--git-dir", git_dir.trim(), "--work-tree", "."])
        .args(["--no-optional-locks", "--no-replace-objects"])
        .args(["-c", "core.fsmonitor=false"]);
    Some(command)
}

/// One trimmed line of git output, or `None` when git fails or prints nothing.
fn git<const N: usize>(args: [&str; N]) -> Option<String> {
    #[allow(
        clippy::disallowed_methods,
        reason = "this standalone build script runs Git and never links the browser launcher"
    )]
    let output = git_command()?.args(args).output();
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
