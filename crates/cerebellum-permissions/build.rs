//! Bind the review keys that the permission rules consult, and the commit they
//! were built from. `cerebellum` validates the same keys with the same source, so
//! the two crates can't disagree about one.

#![forbid(unsafe_code)]

#[path = "../cerebellum/app_commands_review.rs"]
mod app_commands_review;
#[path = "../build-provenance.rs"]
mod build_provenance;
#[path = "../fixture-build.rs"]
mod fixture_build;
// The build script reads only the keys, not the package metadata.
#[allow(dead_code)]
#[path = "../cerebellum-ability/src/package/builtin/host.rs"]
mod host_builtins;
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
// Only cerebellum has code behind the keys of the readers, the picture text and
// the permission notice.
#[allow(dead_code)]
#[path = "../cerebellum/review_keys.rs"]
mod review_keys;
#[path = "../windows-agent-browser-review.rs"]
mod windows_agent_browser_review;

use review_keys::MacReviewRevisions;

fn main() {
    review_keys::refuse_release_desk_probe();
    release_cargo_config::refuse_repository_cargo_config();
    fixture_build::bind_fixtures(
        "cerebellum-permissions",
        "permission_fixtures",
        "CARGO_FEATURE_TEST_SUPPORT",
    );
    let module_test_support = std::env::var_os("CARGO_FEATURE_MODULE_TEST_SUPPORT").is_some();
    bind(
        "takeover_timed_approval_reviewed",
        review_keys::takeover_timed_approval_reviewed(&revision(
            review_keys::TAKEOVER_TIMED_APPROVAL_KEY,
        )),
    );
    bind(
        "ability_package_host_reviewed",
        review_keys::ability_package_host_reviewed(
            &revision(review_keys::ABILITY_PACKAGE_HOST_KEY),
            module_test_support,
        ),
    );
    bind(
        "windows_agent_browser_reviewed",
        windows_agent_browser_review::windows_agent_browser_reviewed(&revision(
            windows_agent_browser_review::WINDOWS_AGENT_BROWSER_KEY,
        )),
    );
    bind_mail_reviews(module_test_support);
    println!("cargo::rustc-check-cfg=cfg(mail_source_reviewed)");
    organizer_changes_review::bind();
    notes_review::bind();
    println!("cargo:rerun-if-changed=../cerebellum-ability/organizer-changes-review.rs");
    build_provenance::bind();
}

fn revision(key: &str) -> String {
    println!("cargo:rerun-if-env-changed={key}");
    std::env::var(key).unwrap_or_default()
}

fn bind(cfg: &str, on: bool) {
    println!("cargo:rustc-check-cfg=cfg({cfg})");
    if on {
        println!("cargo:rustc-cfg={cfg}");
    }
}

fn bind_mail_reviews(module_test_support: bool) {
    // Reads the keys of the readers and the picture text too: a reviewed Mail key
    // sets their lines in release-build.sh aside.
    let revisions = MacReviewRevisions::read();
    let reviews = review_keys::check_command_reviews(&revisions, module_test_support);
    bind("app_commands_test_support", reviews.fixture);
    // Integration tests run the same worker against fake Mail events on any host.
    let macos = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos");
    bind("mail_command_worker", reviews.fixture || macos);
    bind("app_commands_reviewed", reviews.commands);
    bind("mail_address_reviewed", reviews.address);
    bind("mail_reviewed", reviews.commands || reviews.address);
    bind("photoshop_export_reviewed", reviews.photoshop);
    bind(
        "any_app_commands_reviewed",
        reviews.commands || reviews.address || reviews.photoshop,
    );
    println!(
        "cargo:rustc-env=CEREBELLUM_BOUND_HOST_BUILTINS={}",
        reviews.bound_host_builtins()
    );
}
