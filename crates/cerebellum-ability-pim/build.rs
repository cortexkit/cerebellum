#![forbid(unsafe_code)]

use std::{env, path::PathBuf};

#[path = "../build-provenance.rs"]
mod build_provenance;
#[path = "../cerebellum-macos/program_linking.rs"]
mod macos_program_linking;
#[path = "../cerebellum-ability/organizer-changes-review.rs"]
mod organizer_changes_review;
#[path = "../release-cargo-config.rs"]
mod release_cargo_config;

fn main() {
    assert!(
        !feature("desk-probe") || !release(),
        "desk-probe pairs this helper with the desk driver and must not be used in a release build"
    );
    // The library may have the feature even in a release build: Cargo builds
    // the dependencies of ck-cerebellum's tests for its examples too, and the
    // release script runs one. Only the program would be shipped.
    println!("cargo:rustc-check-cfg=cfg(refuse_test_support)");
    if feature("test-support") && release() {
        println!("cargo:rustc-cfg=refuse_test_support");
    }
    release_cargo_config::refuse_repository_cargo_config();
    build_provenance::bind();
    macos_program_linking::sign_on_intel();
    organizer_changes_review::bind();
    println!("cargo:rerun-if-changed=Info.plist");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let plist = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Info.plist");
        // libc requests libiconv even though this helper uses none of its
        // symbols, so drop unused libraries. cerebellum-macos refers to a
        // symbol of each framework whose classes are only looked up at
        // runtime, and that keeps them. Naming them here as well is no help:
        // Xcode 26's linker drops them all the same.
        for arg in [
            "-dead_strip_dylibs",
            "-sectcreate",
            "__TEXT",
            "__info_plist",
            plist.to_str().expect("UTF-8 path"),
        ] {
            println!("cargo:rustc-link-arg-bin=ck-cerebellum-pim=-Xlinker");
            println!("cargo:rustc-link-arg-bin=ck-cerebellum-pim={arg}");
        }
    }
}

fn release() -> bool {
    env::var("PROFILE").as_deref() == Ok("release")
}

/// Whether the code will compile with `cfg(feature = "<name>")`. The feature
/// switch is not the only way in: `--cfg 'feature="<name>"'` in RUSTFLAGS sets
/// the same cfg without enabling the feature, so read the effective cfg Cargo
/// reports and the flags themselves as well.
fn feature(name: &str) -> bool {
    println!("cargo:rerun-if-env-changed=RUSTFLAGS");
    println!("cargo:rerun-if-env-changed=CARGO_ENCODED_RUSTFLAGS");
    println!("cargo:rerun-if-env-changed=CARGO_BUILD_RUSTFLAGS");
    let switch = name.replace('-', "_").to_uppercase();
    env::var_os(format!("CARGO_FEATURE_{switch}")).is_some()
        || env::var("CARGO_CFG_FEATURE")
            .is_ok_and(|features| features.split(',').any(|feature| feature == name))
        || env::var("CARGO_ENCODED_RUSTFLAGS").is_ok_and(|flags| flags.contains(name))
}
