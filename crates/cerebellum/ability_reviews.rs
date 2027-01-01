//! Build the same ability switches in the module and in the ability service.

use super::{notes_review, organizer_changes_review, review_keys, windows_agent_browser_review};

pub(super) fn bind(module_test_support_feature: &str) {
    use windows_agent_browser_review::{windows_agent_browser_reviewed, WINDOWS_AGENT_BROWSER_KEY};
    println!("cargo:rerun-if-env-changed={WINDOWS_AGENT_BROWSER_KEY}");
    bind_cfg(
        "windows_agent_browser_reviewed",
        windows_agent_browser_reviewed(
            &std::env::var(WINDOWS_AGENT_BROWSER_KEY).unwrap_or_default(),
        ),
    );
    let module_test_support = std::env::var_os(module_test_support_feature).is_some();
    use review_keys::ABILITY_PACKAGE_HOST_KEY as KEY;
    println!("cargo:rerun-if-env-changed={KEY}");
    bind_cfg(
        "ability_package_host_reviewed",
        review_keys::ability_package_host_reviewed(
            &std::env::var(KEY).unwrap_or_default(),
            module_test_support,
        ),
    );
    let mac_reviews = review_keys::MacReviewRevisions::read();
    let commands = review_keys::check_command_reviews(&mac_reviews, module_test_support);
    bind_cfg("app_commands_test_support", commands.fixture);
    // Integration tests run the same worker against fake Mail events on any host.
    bind_cfg(
        "mail_command_worker",
        commands.fixture || std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos"),
    );
    bind_cfg("app_commands_reviewed", commands.commands);
    bind_cfg("mail_reviewed", commands.commands);
    bind_cfg("photoshop_export_reviewed", commands.photoshop);
    bind_cfg(
        "any_app_commands_reviewed",
        commands.commands || commands.photoshop,
    );
    println!(
        "cargo:rustc-env=CEREBELLUM_BOUND_HOST_BUILTINS={}",
        commands.bound_host_builtins()
    );
    review_keys::bind_mail_source(&mac_reviews);
    bind_cfg(
        "macos_ability_readers_reviewed",
        review_keys::check_macos_ability_readers_review(&mac_reviews),
    );
    bind_cfg(
        "macos_picture_text_reviewed",
        review_keys::check_macos_picture_text_review(&mac_reviews),
    );
    organizer_changes_review::bind();
    notes_review::bind();
}

fn bind_cfg(name: &str, enabled: bool) {
    println!("cargo:rustc-check-cfg=cfg({name})");
    if enabled {
        println!("cargo:rustc-cfg={name}");
    }
}
