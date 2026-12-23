//! Attended check of the two Photoshop commands with the real Photoshop.
//! Workers build this example but never run it.
//!
//! Build and sign it with `scripts/desk-build-abilities.sh --photoshop`, which
//! also prints every step for the person at the desk, in order. Each step is a
//! run of its own, because the person prepares something in Photoshop or in
//! macOS before it:
//!
//! - `question`: what a call answers while macOS asks and nobody replies
//! - `refused`: the same after "Don't Allow"
//! - `none-open`: Photoshop without a document
//! - `make`: write the test documents. It asks Photoshop nothing.
//! - `exports`: list the test documents and export each as PNG and JPEG
//! - `front`: export both documents that share a name, whichever is in front
//! - `busy`: while Photoshop shows a dialog, or has an unfinished edit
//! - `folders`: export into a read-only folder and onto a full disk
//!
//! The steps cover every row of the reply table in
//! `crates/cerebellum-macos/src/photoshop/replies.rs` and every open point of
//! `dictionary.md` beside it that is still an assumption. A `ROW` line in the
//! log says for each what Photoshop really answered. All of them must be
//! confirmed, or the table corrected, before a release offers the commands.
//!
//! Requires CK_DESK_PROBE_APPROVED=1 and a private XDG_DATA_HOME under
//! /tmp/cereb-desk. The test documents and the exported pictures stay in that
//! folder, so nothing is written to the person's own Pictures. The check exports
//! only its own test documents. It never opens, closes or changes a document
//! and never starts Photoshop. Of other open documents it logs only how many
//! there are.
//! Read the private run logs under /tmp/cereb-desk; the example prints nothing.
//! It exits with 0 if the step passed, 1 if not, and 2 if it refused to run.

#[cfg(any(target_os = "macos", all(test, unix)))]
#[path = "photoshop_desk_check/documents.rs"]
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "only the steps on a Mac use all of it")
)]
mod documents;
#[cfg(target_os = "macos")]
#[path = "photoshop_desk_check/report.rs"]
mod report;
#[cfg(target_os = "macos")]
#[path = "photoshop_desk_check/run.rs"]
mod run;

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    run::run()
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(2)
}
