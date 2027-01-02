//! Bind the same ability reviews as the module, and gate test-only fixtures.

#![forbid(unsafe_code)]

#[path = "../cerebellum/ability_reviews.rs"]
mod ability_reviews;
#[path = "../cerebellum/app_commands_review.rs"]
mod app_commands_review;
#[path = "../build-provenance.rs"]
mod build_provenance;
#[path = "../fixture-build.rs"]
mod fixture_build;
#[allow(dead_code)]
#[path = "../cerebellum-ability/src/package/builtin/host.rs"]
mod host_builtins;
#[path = "../cerebellum-macos/program_linking.rs"]
mod macos_program_linking;
#[path = "../cerebellum-ability/notes-review.rs"]
mod notes_review;
#[path = "../cerebellum-ability/organizer-changes-review.rs"]
mod organizer_changes_review;
#[path = "../cerebellum/picture_text_review.rs"]
mod picture_text_review;
#[path = "../cerebellum/readers_review_binding.rs"]
mod readers_review_binding;
#[path = "../cerebellum/readers_review_paths.rs"]
mod readers_review_paths;
#[path = "../release-cargo-config.rs"]
mod release_cargo_config;
#[allow(
    dead_code,
    reason = "the module uses these validators for other services too"
)]
#[path = "../cerebellum/review_keys.rs"]
mod review_keys;
#[path = "../windows-agent-browser-review.rs"]
mod windows_agent_browser_review;

fn main() {
    macos_program_linking::sign_on_intel();
    review_keys::refuse_release_desk_probe();
    release_cargo_config::refuse_repository_cargo_config();
    fixture_build::bind_fixtures(
        "cerebellum-ability-service",
        "ability_fixtures",
        "CARGO_FEATURE_TEST_SUPPORT",
    );
    ability_reviews::bind("CARGO_FEATURE_MODULE_TEST_SUPPORT");
    build_provenance::bind();
}
