//! Workspace paths bound by the macOS ability readers review revision.

/// Whole crate trees preserve build inputs outside `src`, including plist,
/// manifest and other data read by build scripts or compile-time includes.
/// The inventory test compares this list to Cargo's Darwin release graph.
pub(crate) const WORKSPACE_CRATES: &[&str] = &[
    "crates/cerebellum",
    "crates/cerebellum-ability",
    "crates/cerebellum-ability-fda",
    "crates/cerebellum-ability-host",
    "crates/cerebellum-ability-pim",
    "crates/cerebellum-bridge-protocol",
    "crates/cerebellum-computer",
    "crates/cerebellum-core",
    "crates/cerebellum-macos",
];

pub(crate) const OTHER_INPUTS: &[&str] = &[
    ".github/workflows/release.yml",
    "Cargo.toml",
    "Cargo.lock",
    "crates/build-provenance.rs",
    "crates/release-cargo-config.rs",
    "crates/cerebellum-linux/Cargo.toml",
    "crates/cerebellum-native-host/Cargo.toml",
    "crates/cerebellum-windows/Cargo.toml",
    "scripts/check-placed-hardening.sh",
    "scripts/check-repo-path-deps.sh",
    "scripts/desk-build-abilities.sh",
    "scripts/install-extension.sh",
    "scripts/lib/check-staged-native-host.sh",
    "scripts/lib/fail-closed-exit.sh",
    "scripts/lib/format-floor-gate.sh",
    "scripts/lib/release_ci.py",
    "scripts/lib/repo-path-deps.py",
    "scripts/release-build.sh",
    "scripts/release-ci-gate.sh",
    "scripts/release",
    "scripts/stage.sh",
];

pub(crate) const TOOLCHAIN_PREFIX: &str = "rust-toolchain";

/// Top-level directories under `crates/cerebellum/src`, with a reason for
/// each exclusion. None qualify: the shared crate root declares the other
/// planes, and even a native reader call uses BrowserPlane to journal reads.
pub(crate) const EXCLUDED: &[(&str, &str)] = &[];

pub(crate) fn reviewed_paths() -> impl Iterator<Item = &'static str> {
    WORKSPACE_CRATES.iter().chain(OTHER_INPUTS).copied()
}
