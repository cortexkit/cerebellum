//! Bind the desktop's review inputs and the build's request for test fixtures.

#![forbid(unsafe_code)]

#[path = "../cerebellum/app_commands_review.rs"]
mod app_commands_review;
#[path = "../build-provenance.rs"]
mod build_provenance;
#[path = "../fixture-build.rs"]
mod fixture_build;
#[allow(dead_code)]
#[path = "../cerebellum-ability/src/package/builtin/host.rs"]
mod host_builtins;
#[path = "../cerebellum-ability/notes-review.rs"]
mod notes_review;
#[path = "../cerebellum/picture_text_review.rs"]
mod picture_text_review;
#[path = "../cerebellum/readers_review_binding.rs"]
mod readers_review_binding;
#[path = "../cerebellum/readers_review_paths.rs"]
mod readers_review_paths;
#[path = "../release-cargo-config.rs"]
mod release_cargo_config;
#[path = "../cerebellum/review_copy_driver.rs"]
mod review_copy_driver;
#[allow(dead_code)]
#[path = "../cerebellum/review_keys.rs"]
mod review_keys;

// Some inputs are only read by Rust for a particular target. Watch all of them
// so the build does not depend on what the previous compilation could read.
const RELEASE_INPUTS: &[&str] = &[
    "CEREBELLUM_APP_STATE_REVIEW_REVISION",
    "CEREBELLUM_APP_USE_FRONTING_REVIEW_REVISION",
    "CEREBELLUM_ATTENDANCE_CONTRACT_OWNER",
    "CEREBELLUM_ATTENDANCE_CONTRACT_REVISION",
    "CEREBELLUM_CAPTURE_REVIEW_REVISION",
    "CEREBELLUM_ELEMENT_ADDRESSED_REVIEW_REVISION",
    "CEREBELLUM_GLOBAL_DISPATCH_REVIEW_REVISION",
    "CEREBELLUM_INPUT_REVIEW_REVISION",
    "CEREBELLUM_LINUX_APP_IDENTITY_REVIEW_REVISION",
    "CEREBELLUM_LINUX_LAUNCH_REVIEW_REVISION",
    "CEREBELLUM_LINUX_SEMANTIC_REVIEW_REVISION",
    "CEREBELLUM_LINUX_X11_CAPTURE_REVIEW_REVISION",
    "CEREBELLUM_LINUX_X11_FRONTING_REVIEW_REVISION",
    "CEREBELLUM_LINUX_X11_TAKEOVER_REVIEW_REVISION",
    "CEREBELLUM_RELEASE_SIGNING_TOPOLOGY_REVISION",
    "CEREBELLUM_SEMANTIC_ACTUATION_REVIEW_REVISION",
    "CEREBELLUM_TAKEOVER_DISPATCH_REVIEW_REVISION",
    "CEREBELLUM_TAKEOVER_POINTER_FRONTING_REVIEW_REVISION",
    "CEREBELLUM_WINDOWS_ACTUATION_REVIEW_REVISION",
    "CEREBELLUM_WINDOWS_APP_IDENTITY_REVIEW_REVISION",
    "CEREBELLUM_WINDOWS_APP_LAUNCH_REVIEW_REVISION",
    "CEREBELLUM_WINDOWS_APP_STATE_REVIEW_REVISION",
    "CEREBELLUM_WINDOWS_CAPTURE_REVIEW_REVISION",
    "CEREBELLUM_WINDOWS_ELEMENT_ADDRESSED_REVIEW_REVISION",
    "CEREBELLUM_WINDOWS_FRONTING_REVIEW_REVISION",
    "CEREBELLUM_WINDOWS_INPUT_BRACKET_REVIEW_REVISION",
    "CEREBELLUM_WINDOWS_TAKEOVER_REVIEW_REVISION",
];

fn main() {
    use review_keys::{review_env, MacReviewRevisions};

    notes_review::bind();

    review_keys::refuse_release_desk_probe();
    release_cargo_config::refuse_repository_cargo_config();
    fixture_build::bind_fixtures(
        "cerebellum-desktop",
        "desktop_fixtures",
        "CARGO_FEATURE_TEST_SUPPORT",
    );
    for key in RELEASE_INPUTS {
        println!("cargo:rerun-if-env-changed={key}");
    }
    let revision = |key| {
        println!("cargo:rerun-if-env-changed={key}");
        std::env::var(key).unwrap_or_default()
    };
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
            std::env::var_os("CARGO_FEATURE_MODULE_TEST_SUPPORT").is_some(),
        ),
    );
    let key = review_keys::PERMISSION_NOTICE_KEY;
    let permission_notice = review_keys::permission_notice_reviewed(
        &review_env(key).unwrap_or_default(),
        std::env::var("PROFILE").as_deref() == Ok("release"),
    )
    .unwrap_or_else(|message| panic!("{key}: {message}"));
    bind("permission_notice_reviewed", permission_notice);
    bind(
        "macos_picture_text_reviewed",
        review_keys::check_macos_picture_text_review(&MacReviewRevisions::read()),
    );

    let key = review_copy_driver::KEY;
    let value = review_env(key).unwrap_or_default();
    let driver =
        review_copy_driver::parse(&value).unwrap_or_else(|message| panic!("{key}: {message}"));
    println!(
        "cargo:rustc-env=CEREBELLUM_BUILD_REVIEW_COPY_DRIVER={}",
        driver.unwrap_or_default()
    );
    build_provenance::bind();
}

fn bind(cfg: &str, on: bool) {
    println!("cargo:rustc-check-cfg=cfg({cfg})");
    if on {
        println!("cargo:rustc-cfg={cfg}");
    }
}
