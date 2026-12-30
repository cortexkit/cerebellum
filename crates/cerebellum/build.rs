//! Bind the commit this binary was built from into the binary itself.
//!
//! Staging asks the artifact what it is and refuses to publish bytes that
//! disagree with the tree. That check is only worth anything if the answer
//! comes from the build rather than from the caller: a rev passed in as an
//! environment variable is a claim the staging script makes about itself, and
//! it stays true-looking when the build it describes did not run.
//!
//! Read here instead, so a reused target directory reports the commit it was
//! actually compiled from.

mod app_commands_review;
#[path = "../build-provenance.rs"]
mod build_provenance;
// The build script reads only the keys, not the package metadata.
#[allow(dead_code)]
#[path = "../cerebellum-ability/src/package/builtin/host.rs"]
mod host_builtins;
#[path = "../cerebellum-macos/program_linking.rs"]
mod macos_program_linking;
#[path = "../cerebellum-ability/organizer-changes-review.rs"]
mod organizer_changes_review;
mod picture_text_review;
mod readers_review_binding;
mod readers_review_paths;
#[path = "../release-cargo-config.rs"]
mod release_cargo_config;
mod review_copy_driver;
mod review_keys;
#[path = "../windows-program-linking.rs"]
mod windows_program_linking;

use cortexkit_windows_program_info::{embed, module_name, Program};
use review_keys::{review_env, MacReviewRevisions};

fn main() {
    review_keys::refuse_release_desk_probe();
    release_cargo_config::refuse_repository_cargo_config();
    macos_program_linking::sign_on_intel();
    for arg in windows_program_linking::program_link_args() {
        println!("cargo:rustc-link-arg-bins={arg}");
    }
    bind_windows_agent_browser_review();
    bind_takeover_timed_approval_review();
    bind_ability_package_host_review();
    bind_permission_notice_review();
    bind_review_copy_driver();
    let mac_reviews = MacReviewRevisions::read();
    bind_mail_reviews(&mac_reviews);
    println!("cargo:rustc-check-cfg=cfg(macos_ability_readers_reviewed)");
    if review_keys::check_macos_ability_readers_review(&mac_reviews) {
        println!("cargo:rustc-cfg=macos_ability_readers_reviewed");
    }
    println!("cargo:rustc-check-cfg=cfg(macos_picture_text_reviewed)");
    if review_keys::check_macos_picture_text_review(&mac_reviews) {
        println!("cargo:rustc-cfg=macos_picture_text_reviewed");
    }
    organizer_changes_review::bind();

    // The name that Windows shows in its Task Manager and the firewall's question.
    embed(&Program {
        file: "ck-cerebellum",
        description: module_name("cerebellum"),
        version: env!("CARGO_PKG_VERSION"),
    });
    build_provenance::bind();
}

fn bind_mail_reviews(revisions: &MacReviewRevisions) {
    for cfg in [
        "mail_address_reviewed",
        "mail_reviewed",
        "app_commands_reviewed",
        "app_commands_test_support",
        "mail_command_worker",
        "photoshop_export_reviewed",
        "any_app_commands_reviewed",
    ] {
        println!("cargo:rustc-check-cfg=cfg({cfg})");
    }
    let reviews = review_keys::check_command_reviews(
        revisions,
        std::env::var_os("CARGO_FEATURE_TEST_SUPPORT").is_some(),
    );
    if reviews.fixture {
        println!("cargo:rustc-cfg=app_commands_test_support");
    }
    // Integration tests run the same worker against fake Mail events on any host.
    if reviews.fixture || std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-cfg=mail_command_worker");
    }
    if reviews.commands {
        println!("cargo:rustc-cfg=app_commands_reviewed");
    }
    if reviews.address {
        println!("cargo:rustc-cfg=mail_address_reviewed");
    }
    if reviews.commands || reviews.address {
        println!("cargo:rustc-cfg=mail_reviewed");
    }
    if reviews.photoshop {
        println!("cargo:rustc-cfg=photoshop_export_reviewed");
    }
    if reviews.commands || reviews.address || reviews.photoshop {
        println!("cargo:rustc-cfg=any_app_commands_reviewed");
    }

    println!(
        "cargo:rustc-env=CEREBELLUM_BOUND_HOST_BUILTINS={}",
        reviews.bound_host_builtins()
    );
}

/// Compile in the agent that may drive the desktop app's review copy. The
/// crate reads `CEREBELLUM_BUILD_REVIEW_COPY_DRIVER`, which is always set and
/// is empty when the build names no agent.
fn bind_review_copy_driver() {
    use review_copy_driver::{parse, KEY};

    let value = review_env(KEY).unwrap_or_default();
    let driver = parse(&value).unwrap_or_else(|message| panic!("{KEY}: {message}"));
    println!(
        "cargo:rustc-env=CEREBELLUM_BUILD_REVIEW_COPY_DRIVER={}",
        driver.unwrap_or_default()
    );
}

fn bind_ability_package_host_review() {
    use review_keys::ABILITY_PACKAGE_HOST_KEY as KEY;

    println!("cargo:rerun-if-env-changed={KEY}");
    println!("cargo:rustc-check-cfg=cfg(ability_package_host_reviewed)");
    let revision = std::env::var(KEY).unwrap_or_default();
    if review_keys::ability_package_host_reviewed(
        &revision,
        std::env::var_os("CARGO_FEATURE_TEST_SUPPORT").is_some(),
    ) {
        println!("cargo:rustc-cfg=ability_package_host_reviewed");
    }
}

fn bind_takeover_timed_approval_review() {
    use review_keys::TAKEOVER_TIMED_APPROVAL_KEY as KEY;

    println!("cargo:rerun-if-env-changed={KEY}");
    println!("cargo:rustc-check-cfg=cfg(takeover_timed_approval_reviewed)");
    let revision = std::env::var(KEY).unwrap_or_default();
    if review_keys::takeover_timed_approval_reviewed(&revision) {
        println!("cargo:rustc-cfg=takeover_timed_approval_reviewed");
    }
}

/// The watch for macOS's permission windows. Without the key a build has no
/// observer, setting or operation for it.
fn bind_permission_notice_review() {
    use review_keys::PERMISSION_NOTICE_KEY as KEY;

    println!("cargo:rustc-check-cfg=cfg(permission_notice_reviewed)");
    let revision = review_env(KEY).unwrap_or_default();
    match review_keys::permission_notice_reviewed(
        &revision,
        std::env::var("PROFILE").as_deref() == Ok("release"),
    ) {
        Ok(true) => println!("cargo:rustc-cfg=permission_notice_reviewed"),
        Ok(false) => {}
        Err(message) => panic!("{KEY}: {message}"),
    }
}

fn bind_windows_agent_browser_review() {
    use review_keys::WINDOWS_AGENT_BROWSER_KEY as KEY;

    println!("cargo:rerun-if-env-changed={KEY}");
    println!("cargo:rustc-check-cfg=cfg(windows_agent_browser_reviewed)");
    let revision = std::env::var(KEY).unwrap_or_default();
    if review_keys::windows_agent_browser_reviewed(&revision) {
        println!("cargo:rustc-cfg=windows_agent_browser_reviewed");
    }
}
