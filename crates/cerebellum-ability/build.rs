#[path = "notes-review.rs"]
mod notes_review;
#[path = "organizer-changes-review.rs"]
mod organizer_changes_review;

fn main() {
    organizer_changes_review::bind();
    notes_review::bind();
    println!("cargo:rerun-if-changed=organizer-changes-review.rs");
}
