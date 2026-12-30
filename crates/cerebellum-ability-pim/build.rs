#![forbid(unsafe_code)]

use std::{env, path::PathBuf};

#[path = "../build-provenance.rs"]
mod build_provenance;
#[path = "../cerebellum-macos/program_linking.rs"]
mod macos_program_linking;
#[path = "../release-cargo-config.rs"]
mod release_cargo_config;

fn main() {
    assert!(
        !desk_probe() || env::var("PROFILE").as_deref() != Ok("release"),
        "desk-probe pairs this helper with the desk driver and must not be used in a release build"
    );
    release_cargo_config::refuse_repository_cargo_config();
    build_provenance::bind();
    macos_program_linking::sign_on_intel();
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

/// Whether the code will compile with `cfg(feature = "desk-probe")`. The
/// feature switch is not the only way in: `--cfg 'feature="desk-probe"'` in
/// RUSTFLAGS sets the same cfg without enabling the feature, so read the
/// effective cfg Cargo reports and the flags themselves as well.
fn desk_probe() -> bool {
    println!("cargo:rerun-if-env-changed=RUSTFLAGS");
    println!("cargo:rerun-if-env-changed=CARGO_ENCODED_RUSTFLAGS");
    println!("cargo:rerun-if-env-changed=CARGO_BUILD_RUSTFLAGS");
    env::var_os("CARGO_FEATURE_DESK_PROBE").is_some()
        || env::var("CARGO_CFG_FEATURE")
            .is_ok_and(|features| features.split(',').any(|feature| feature == "desk-probe"))
        || env::var("CARGO_ENCODED_RUSTFLAGS").is_ok_and(|flags| flags.contains("desk-probe"))
}
