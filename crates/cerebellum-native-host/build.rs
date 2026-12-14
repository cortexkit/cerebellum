#[path = "../build-provenance.rs"]
mod build_provenance;

fn main() {
    // Recheck the tree even for unstaged edits to the host's own sources.
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    build_provenance::bind();
}
