#![forbid(unsafe_code)]

mod program_linking;

fn main() {
    println!("cargo:rerun-if-changed=program_linking.rs");
    program_linking::sign_on_intel();
}
