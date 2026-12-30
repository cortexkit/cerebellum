#[path = "../build-provenance.rs"]
mod build_provenance;
#[path = "../cerebellum-macos/program_linking.rs"]
mod macos_program_linking;
#[path = "../windows-program-linking.rs"]
mod windows_program_linking;

use cortexkit_windows_program_info::{embed, Program};

fn main() {
    // Recheck the tree even for unstaged edits to the host's own sources.
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    macos_program_linking::sign_on_intel();
    for arg in windows_program_linking::program_link_args() {
        println!("cargo:rustc-link-arg-bins={arg}");
    }
    // The name that Windows shows in its Task Manager and the firewall's question.
    embed(&Program {
        file: "ck-cerebellum-native-host",
        description: "Browser and Computer Use for Chrome",
        version: env!("CARGO_PKG_VERSION"),
    });
    build_provenance::bind();
}
