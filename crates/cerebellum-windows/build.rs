//! Link the DLL search fixture exactly like the released programs. Its
//! unprotected twin and every other target here keep the default options.

#[path = "../windows-program-linking.rs"]
mod windows_program_linking;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../windows-program-linking.rs");
    for arg in windows_program_linking::program_link_args() {
        println!("cargo:rustc-link-arg-bin=ckdev-dll-search-protected={arg}");
    }
}
