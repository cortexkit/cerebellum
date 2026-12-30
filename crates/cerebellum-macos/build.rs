#![forbid(unsafe_code)]

mod program_linking;

#[path = "../cerebellum-ability/organizer-changes-review.rs"]
mod organizer_changes_review;

fn main() {
    println!("cargo:rerun-if-changed=program_linking.rs");
    program_linking::sign_on_intel();
    organizer_changes_review::bind();
}
