//! The repository needs no Cargo configuration. A config in the checkout
//! can change the compiler, linker or flags without changing reviewed code.
//! Both the crate build scripts and `scripts/release-build.sh` use this walk.
//! Only the release entry point constrains the build environment and checks
//! above the checkout; ordinary Cargo builds can use machine configuration.

use std::path::{Path, PathBuf};

/// Panics in a release build when the repository contains Cargo config.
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
    if let Err(error) = check_repository_cargo_config(&root) {
        panic!("{error}");
    }
}

pub fn check_repository_cargo_config(root: &Path) -> Result<(), String> {
    let mut found = Vec::new();
    cargo_configs(root, root, &mut found);
    found.sort_unstable();
    found.dedup();
    if found.is_empty() {
        return Ok(());
    }
    Err(format!(
        "release builds refuse repository Cargo config: {}",
        found
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    ))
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
        // Do not walk directory symlinks, but probe the literal Cargo lookup
        // paths even through a .cargo symlink, just as Cargo does.
        let kind = entry.file_type().expect("read repository entry type");
        let cargo_directory = name
            .to_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(".cargo"));
        if cargo_directory {
            direct_cargo_configs(root, directory, found);
            if kind.is_dir() {
                // Compare names too, so a case variant is refused even on a
                // filesystem where the literal lookup would not find it.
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
