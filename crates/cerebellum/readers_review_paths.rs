//! Workspace paths bound by the macOS ability readers review revision and by
//! the review revisions of the Apple Mail commands and of Photoshop export. All
//! three use this one list.

/// Whole crate trees preserve build inputs outside `src`, including plist,
/// manifest and other data read by build scripts or compile-time includes.
/// The inventory test compares this list to Cargo's Darwin release graph.
pub(crate) const WORKSPACE_CRATES: &[&str] = &[
    "crates/cerebellum",
    "crates/cerebellum-ability",
    "crates/cerebellum-ability-fda",
    "crates/cerebellum-ability-host",
    "crates/cerebellum-ability-pim",
    "crates/cerebellum-ability-service",
    "crates/cerebellum-agent-data",
    "crates/cerebellum-bridge-protocol",
    "crates/cerebellum-browser",
    "crates/cerebellum-chrome",
    "crates/cerebellum-computer",
    // Includes src/launch_nonce.rs, the startup nonce reader shared by the planes.
    "crates/cerebellum-core",
    "crates/cerebellum-desktop",
    "crates/cerebellum-macos",
    "crates/cerebellum-permissions",
];

/// Release inputs outside the crate trees. `engram-catalog.json` is compiled
/// into cerebellum-core and decides which stores a backup may carry off the
/// machine, reader grants and call records included. The test workflow and
/// required-checks list decide which CI evidence a release requires.
pub(crate) const OTHER_INPUTS: &[&str] = &[
    ".github/required-checks.txt",
    ".github/workflows/release-publish.yml",
    ".github/workflows/release.yml",
    ".github/workflows/tests.yml",
    "Cargo.toml",
    "Cargo.lock",
    "crates/build-provenance.rs",
    "crates/fixture-build.rs",
    "crates/release-cargo-config.rs",
    "crates/windows-agent-browser-review.rs",
    "crates/cerebellum-linux/Cargo.toml",
    "crates/cerebellum-native-host/Cargo.toml",
    "crates/cerebellum-windows/Cargo.toml",
    "crates/windows-program-linking.rs",
    "engram-catalog.json",
    "scripts/build-for-stage.sh",
    "scripts/check-placed-hardening.sh",
    "scripts/check-repo-path-deps.sh",
    "scripts/desk-build-abilities.sh",
    "scripts/desk-build-mail.sh",
    "scripts/install-extension.sh",
    "scripts/lib/check-staged-native-host.sh",
    "scripts/lib/desk-apple-events.sh",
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

/// Files outside the bound paths that the release packages compile in, with
/// the reason each one is not reader policy. The inventory test reads rustc's
/// dependency files for a Darwin release check and refuses any other
/// in-repository input outside the bound paths.
#[allow(dead_code, reason = "read by the inventory test, not by build.rs")]
pub(crate) const NON_READER_INPUTS: &[(&str, &str)] = &[
    (
        "extension/terminal-read-only-methods.json",
        "user_browser.rs embeds the browser's read-only CDP method set for timeout replies; no reader decision reads it",
    ),
    (
        "extension/type-clear.mjs",
        "browser typing injects this script into a web page to check that a field is empty; no reader decision reads it",
    ),
];

pub(crate) fn reviewed_paths() -> impl Iterator<Item = &'static str> {
    WORKSPACE_CRATES.iter().chain(OTHER_INPUTS).copied()
}
