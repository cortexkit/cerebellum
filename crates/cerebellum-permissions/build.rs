//! Bind the review keys that the permission rules consult, and the commit they
//! were built from. `cerebellum` validates the same keys with the same source, so
//! the two crates can't disagree about one.

#![forbid(unsafe_code)]

#[path = "../cerebellum/app_commands_review.rs"]
mod app_commands_review;
#[path = "../build-provenance.rs"]
mod build_provenance;
mod fixture_request;
// The build script reads only the keys, not the package metadata.
#[allow(dead_code)]
#[path = "../cerebellum-ability/src/package/builtin/host.rs"]
mod host_builtins;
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

use std::ffi::OsString;

use review_keys::MacReviewRevisions;

fn main() {
    review_keys::refuse_release_desk_probe();
    release_cargo_config::refuse_repository_cargo_config();
    bind_fixtures();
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
        review_keys::windows_agent_browser_reviewed(&revision(
            review_keys::WINDOWS_AGENT_BROWSER_KEY,
        )),
    );
    bind_mail_reviews(module_test_support);
    organizer_changes_review::bind();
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

/// The cfg `permission_fixtures` gives the tests of another crate this crate's
/// fixtures. No feature does that by itself.
fn bind_fixtures() {
    println!("cargo:rustc-check-cfg=cfg(permission_fixtures)");
    if std::env::var_os("CARGO_FEATURE_TEST_SUPPORT").is_none() {
        return;
    }
    let script = fixture_request::REVIEW_INPUTS;
    println!("cargo:rerun-if-changed={script}");
    let text = std::fs::read_to_string(script)
        .unwrap_or_else(|error| panic!("{script} can't be read: {error}"));
    let names =
        fixture_request::review_inputs(&text).unwrap_or_else(|error| panic!("{script}: {error}"));
    // Watch every input before looking at one, so that a warm build sees a key
    // that is set later.
    for name in &names {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let values: Vec<Option<OsString>> = names.iter().map(std::env::var_os).collect();
    let decision = fixture_request::allowed(
        std::env::var("PROFILE").ok().as_deref(),
        std::env::var("OPT_LEVEL").ok().as_deref(),
        names
            .iter()
            .copied()
            .zip(values.iter().map(Option::as_deref)),
    );
    match decision {
        Ok(()) => println!("cargo:rustc-cfg=permission_fixtures"),
        Err(reason) => {
            println!("cargo:warning=the fixtures of cerebellum-permissions are left out: {reason}")
        }
    }
}
