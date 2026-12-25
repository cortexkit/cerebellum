//! Link the DLL search fixture exactly like the released programs. Its
//! unprotected twin and every other target here keep the default options.

#[path = "../windows-program-linking.rs"]
mod windows_program_linking;

use cortexkit_windows_program_info::{embed, Program};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../windows-program-linking.rs");
    for arg in windows_program_linking::program_link_args() {
        println!("cargo:rustc-link-arg-bin=ckdev-dll-search-protected={arg}");
    }
    // It also brings the manifest that keeps a planted one without effect.
    embed(&Program {
        file: "ckdev-dll-search-protected",
        description: "DLL search fixture",
        version: env!("CARGO_PKG_VERSION"),
    });
}
