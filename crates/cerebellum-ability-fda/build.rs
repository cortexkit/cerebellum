#![forbid(unsafe_code)]

use std::{env, path::PathBuf};

#[path = "../build-provenance.rs"]
mod build_provenance;

fn main() {
    assert!(
        env::var_os("CARGO_FEATURE_DESK_PROBE").is_none()
            || env::var("PROFILE").as_deref() != Ok("release"),
        "desk-probe pairs this helper with the desk driver and must not be used in a release build"
    );
    build_provenance::bind();
    println!("cargo:rerun-if-changed=Info.plist");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let plist = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Info.plist");
        for arg in [
            "-sectcreate",
            "__TEXT",
            "__info_plist",
            plist.to_str().expect("UTF-8 path"),
        ] {
            println!("cargo:rustc-link-arg-bin=ck-cerebellum-fda=-Xlinker");
            println!("cargo:rustc-link-arg-bin=ck-cerebellum-fda={arg}");
        }
    }
}
