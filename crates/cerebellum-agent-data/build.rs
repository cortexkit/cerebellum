//! Keep store fault injection and isolated fixtures out of release builds.

#![forbid(unsafe_code)]

#[path = "../fixture-build.rs"]
mod fixture_build;
#[path = "../release-cargo-config.rs"]
mod release_cargo_config;

fn main() {
    release_cargo_config::refuse_repository_cargo_config();
    fixture_build::bind_fixtures(
        "cerebellum-agent-data",
        "agent_data_fixtures",
        "CARGO_FEATURE_TEST_SUPPORT",
    );
}
