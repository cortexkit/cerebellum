//! Bind test fixtures and rebuild the bridge when either platform's review environment variable changes.

#![forbid(unsafe_code)]

#[path = "../fixture-build.rs"]
mod fixture_build;
#[path = "../release-cargo-config.rs"]
mod release_cargo_config;

fn main() {
    release_cargo_config::refuse_repository_cargo_config();
    fixture_build::bind_fixtures(
        "cerebellum-chrome",
        "chrome_fixtures",
        "CARGO_FEATURE_TEST_SUPPORT",
    );
    for key in [
        "CEREBELLUM_LINUX_USER_BROWSER_REVIEW_REVISION",
        "CEREBELLUM_WINDOWS_USER_BROWSER_REVIEW_REVISION",
    ] {
        println!("cargo:rerun-if-env-changed={key}");
    }
}
