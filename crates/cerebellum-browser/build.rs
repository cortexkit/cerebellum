//! Bind the browser's review input and the build's request for test fixtures.

#![forbid(unsafe_code)]

#[path = "../fixture-build.rs"]
mod fixture_build;
#[path = "../release-cargo-config.rs"]
mod release_cargo_config;
#[path = "../windows-agent-browser-review.rs"]
mod windows_agent_browser_review;

fn main() {
    use windows_agent_browser_review::{
        windows_agent_browser_reviewed, WINDOWS_AGENT_BROWSER_KEY as KEY,
    };

    release_cargo_config::refuse_repository_cargo_config();
    fixture_build::bind_fixtures(
        "cerebellum-browser",
        "browser_fixtures",
        "CARGO_FEATURE_TEST_SUPPORT",
    );
    println!("cargo:rerun-if-env-changed={KEY}");
    println!("cargo:rustc-check-cfg=cfg(windows_agent_browser_reviewed)");
    let revision = std::env::var(KEY).unwrap_or_default();
    if windows_agent_browser_reviewed(&revision) {
        println!("cargo:rustc-cfg=windows_agent_browser_reviewed");
    }
}
