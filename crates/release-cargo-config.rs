//! Refuse a release build when the repository or Cargo's own lookup supplies
//! a Cargo configuration file.
//!
//! Cargo reads `.cargo/config` and `.cargo/config.toml` from the directory it
//! runs in and every parent, and `config` or `config.toml` from Cargo home.
//! Such a file can add `rustflags` (for example a
//! `--cfg 'feature="desk-probe"'` that no feature argument shows), `[env]`
//! values or a different linker, all without touching a reviewed source path.
//! The repository needs no Cargo configuration, so a release refuses any.
//! `scripts/release-build.sh` checks the same before it builds; checking here
//! too covers a release build that skips the script.

use std::path::{Path, PathBuf};

/// Panics in a release build when Cargo can see a configuration file through
/// its ancestor or Cargo-home lookup, or anywhere in the repository.
pub fn refuse_repository_cargo_config() {
    if std::env::var("PROFILE").as_deref() != Ok("release") {
        return;
    }
    // Cargo cannot watch a glob, so a release reruns this check after any
    // change under the repository root.
    println!("cargo:rerun-if-changed=../..");
    let root = Path::new(&std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize repository root");
    let mut found = Vec::new();
    cargo_configs(&root, &root, &mut found);

    // Cargo probes these literal paths with the filesystem. On a
    // case-insensitive filesystem this also catches case variants, exactly as
    // Cargo's own lookup does. The repository walk catches variants by name
    // even on a case-sensitive filesystem.
    let current = std::env::current_dir().expect("read build script directory");
    for directory in current.ancestors() {
        direct_cargo_configs(&root, directory, &mut found);
    }
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")));
    if let Some(cargo_home) = cargo_home {
        for config in ["config", "config.toml"] {
            record_config(&root, cargo_home.join(config), &mut found);
        }
    }

    found.sort_unstable();
    found.dedup();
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

fn record_config(root: &Path, candidate: PathBuf, found: &mut Vec<PathBuf>) {
    if candidate.symlink_metadata().is_ok() {
        found.push(
            candidate
                .strip_prefix(root)
                .unwrap_or(&candidate)
                .to_owned(),
        );
    }
}

fn direct_cargo_configs(root: &Path, directory: &Path, found: &mut Vec<PathBuf>) {
    for config in ["config", "config.toml"] {
        record_config(root, directory.join(".cargo").join(config), found);
    }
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
        let cargo_directory = name
            .to_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(".cargo"));
        if cargo_directory {
            direct_cargo_configs(root, directory, found);
            if kind.is_dir() {
                // Probe literally as Cargo does, and also compare names so a
                // committed case variant is refused on every filesystem.
                for config in std::fs::read_dir(&path)
                    .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
                {
                    let config = config.expect("read Cargo config entry");
                    let config_name = config.file_name();
                    if config_name.to_str().is_some_and(|name| {
                        ["config", "config.toml"]
                            .iter()
                            .any(|config| name.eq_ignore_ascii_case(config))
                    }) {
                        let path = config.path();
                        found.push(path.strip_prefix(root).unwrap_or(&path).to_owned());
                    }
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
