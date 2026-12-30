//! Attended check of the two Photoshop commands with the real Photoshop.
//! Workers build this example but never run it.
//!
//! Build and sign it with `scripts/desk-build-abilities.sh --photoshop`. That puts
//! `run-photoshop-check.sh` beside it, which prepares the folder, starts one of
//! these steps and prints the table:
//!
//! - `all`: the attended export checks in `order.rs`. Stay nearby to dismiss a
//!   Photoshop error, also when macOS no longer asks whether the check may control
//!   Photoshop.
//! - `busy`: while Photoshop shows a dialog, which a person opens
//! - `question`: what a call answers while macOS asks and nobody replies
//! - `refused`: the same after "Don't Allow"
//!
//! The steps cover every row of the reply table in
//! `crates/cerebellum-macos/src/photoshop/replies.rs` and every open point of
//! `dictionary.md` beside it that is still an assumption. All of them must be
//! confirmed, or the table corrected, before a release offers the commands. One
//! part measures what a later command for Actions could rely on.
//!
//! Photoshop must show no window for an error, because it would come up in front
//! of the person's other applications and block Photoshop until somebody closes
//! it. So the setting `display dialogs` is `never` during the whole check. What
//! may fail comes last, each with a short time limit. Photoshop 2026 still shows
//! a window for some colour modes and write errors. A cancellation or a timeout
//! stops further exports and leaves cleanup to run.
//!
//! Requires CK_DESK_PROBE_APPROVED=1 and a private XDG_DATA_HOME under
//! /tmp/cereb-desk. The test documents and the exported pictures stay in that
//! folder, so nothing is written to the person's own Pictures. Fixed scripts,
//! which only this build has, make Photoshop open the test documents, load a set
//! of test Actions and remove all of it again. The check exports, changes and
//! closes only those documents, and runs only those Actions. It never starts
//! Photoshop. Of the person's documents it logs only how many there are, and of
//! their Actions only numbers. At the end it says from Photoshop's own answers
//! whether anything of it is left. If Photoshop doesn't answer within a minute,
//! the table ends with what the person has to do.
//! Read the private run logs under /tmp/cereb-desk; the example prints nothing.
//! It exits with 0 if everything that it could measure was as expected, 1 if not,
//! and 2 if it refused to run.

#[cfg(any(target_os = "macos", all(test, unix)))]
#[path = "photoshop_desk_check/actions.rs"]
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "only the steps on a Mac use all of it")
)]
mod actions;
#[cfg(any(target_os = "macos", all(test, unix)))]
#[path = "photoshop_desk_check/documents.rs"]
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "only the steps on a Mac use all of it")
)]
mod documents;
#[cfg(target_os = "macos")]
#[path = "photoshop_desk_check/measure.rs"]
mod measure;
#[cfg(any(target_os = "macos", all(test, unix)))]
#[path = "photoshop_desk_check/order.rs"]
mod order;
#[cfg(any(target_os = "macos", all(test, unix)))]
#[path = "photoshop_desk_check/own.rs"]
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "only the steps on a Mac use all of it")
)]
mod own;
#[cfg(target_os = "macos")]
#[path = "photoshop_desk_check/parts.rs"]
mod parts;
#[cfg(target_os = "macos")]
#[path = "photoshop_desk_check/report.rs"]
mod report;
#[cfg(target_os = "macos")]
#[path = "photoshop_desk_check/run.rs"]
mod run;
#[cfg(any(target_os = "macos", all(test, unix)))]
#[path = "photoshop_desk_check/table.rs"]
mod table;
#[cfg(target_os = "macos")]
#[path = "photoshop_desk_check/watch.rs"]
mod watch;

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    run::run()
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(2)
}
