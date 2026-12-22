//! Measures how fast Apple Mail answers questions about a large inbox.
//!
//! It runs only on a test Mac that is a virtual machine, and only while the
//! made-up account of `scripts/desk/mail-speed/mail_lab.py` is the only account
//! in Mail. It reads and never changes a mail. The one event that isn't a
//! reading asks Mail to quit, for the comparison of ids across a restart.
//!
//! `scripts/desk-build-mail-speed.sh` builds and signs it, and
//! `scripts/desk/mail-speed/run-mail-speed.sh` starts it for each step.
//! Workers build it but never run it.
//!
//! Requires CK_DESK_PROBE_APPROVED=1 and a private XDG_DATA_HOME under
//! /tmp/cereb-desk. Results go to `--report /tmp/cereb-desk/run-NAME.log` and
//! hold times, sizes and counts, never text from a mail.

#[cfg(any(target_os = "macos", test))]
#[path = "mail_inbox_probe/decode.rs"]
mod decode;
#[cfg(any(target_os = "macos", test))]
#[path = "mail_inbox_probe/ids.rs"]
mod ids;
#[cfg(any(target_os = "macos", test))]
#[path = "mail_inbox_probe/order.rs"]
mod order;
#[cfg(target_os = "macos")]
#[path = "mail_inbox_probe/run.rs"]
mod run;
#[cfg(any(target_os = "macos", test))]
#[path = "mail_inbox_probe/stats.rs"]
mod stats;

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    run::run()
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(2)
}
