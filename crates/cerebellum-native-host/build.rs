#[path = "../build-provenance.rs"]
mod build_provenance;
#[path = "../windows-program-linking.rs"]
mod windows_program_linking;

fn main() {
    // Recheck the tree even for unstaged edits to the host's own sources.
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    for arg in windows_program_linking::program_link_args() {
        println!("cargo:rustc-link-arg-bins={arg}");
    }
    build_provenance::bind();
}
