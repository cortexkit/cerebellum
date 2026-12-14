//! Refuse a release build while the repository holds a Cargo configuration
//! file.
//!
//! Cargo reads `.cargo/config` and `.cargo/config.toml` from the directory it
//! runs in and every parent. Such a file can add `rustflags` (for example a
//! `--cfg 'feature="desk-probe"'` that no feature argument shows), `[env]`
//! values or a different linker, all without touching a reviewed source path.
//! The repository needs no Cargo configuration, so a release refuses any.
//! `scripts/release-build.sh` checks the same before it builds; checking here
//! too covers a release build that skips the script.

use std::path::{Path, PathBuf};

/// Panics in a release build when any `.cargo/config` or `.cargo/config.toml`
/// exists in the repository, two levels above the package directory.
pub fn refuse_repository_cargo_config() {
    if std::env::var("PROFILE").as_deref() != Ok("release") {
        return;
    }
    // Cargo cannot watch a glob, so a release reruns this check after any
    // change under the repository root.
    println!("cargo:rerun-if-changed=../..");
    let root = Path::new(&std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"))
        .join("../..");
    let mut found = Vec::new();
    cargo_configs(&root, &root, &mut found);
    assert!(
        found.is_empty(),
        "release builds refuse repository Cargo config: {}",
        found
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
}

fn cargo_configs(root: &Path, directory: &Path, found: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()));
    for entry in entries {
        let entry = entry.expect("read repository entry");
        let path = entry.path();
        let name = entry.file_name();
        // Symbolic links are not followed: a directory reached through one
        // lies outside the repository's own tree.
        let kind = entry.file_type().expect("read repository entry type");
        if name == ".cargo" {
            for config in ["config", "config.toml"] {
                let candidate = path.join(config);
                if candidate.symlink_metadata().is_ok() {
                    found.push(
                        candidate
                            .strip_prefix(root)
                            .unwrap_or(&candidate)
                            .to_owned(),
                    );
                }
            }
        }
        // Git's own data and Cargo's build directories (marked by
        // CACHEDIR.TAG) are not part of the source tree.
        if kind.is_dir() && name != ".git" && !path.join("CACHEDIR.TAG").exists() {
            cargo_configs(root, &path, found);
        }
    }
}
