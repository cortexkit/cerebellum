//! Measures how fast Apple Mail answers questions about a large inbox, and how
//! it sends a reply.
//!
//! It runs only on a test Mac that is a virtual machine, and only while the
//! made-up account of `scripts/desk/mail-speed/mail_lab.py` is the only account
//! in Mail. The speed measurement reads and never changes a mail. The reply
//! measurement writes and sends, and directly before each sending it checks
//! again that the account, its outgoing server and all recipients are made up.
//!
//! `scripts/desk-build-mail-speed.sh` builds and signs it, and
//! `scripts/desk/mail-speed/run-mail-speed.sh` and `run-mail-reply.sh` next to it
//! start it for each step.
//! Workers build it but never run it.
//!
//! Requires CK_DESK_PROBE_APPROVED=1 and a private XDG_DATA_HOME under
//! /tmp/cereb-desk. Results go to `--report /tmp/cereb-desk/run-NAME.log`. Those
//! of the speed measurement hold times, sizes and counts, never text from a mail.
//! Those of the reply measurement quote the made-up mails.

#[cfg(any(target_os = "macos", test))]
#[path = "mail_inbox_probe/cases.rs"]
mod cases;
#[cfg(any(target_os = "macos", test))]
#[path = "mail_inbox_probe/decode.rs"]
mod decode;
#[cfg(any(target_os = "macos", test))]
#[path = "mail_inbox_probe/describe.rs"]
mod describe;
#[cfg(target_os = "macos")]
#[path = "mail_inbox_probe/filter_run.rs"]
mod filter_run;
#[cfg(any(target_os = "macos", test))]
#[path = "mail_inbox_probe/filters.rs"]
mod filters;
#[cfg(any(target_os = "macos", test))]
#[path = "mail_inbox_probe/guard.rs"]
mod guard;
#[cfg(any(target_os = "macos", test))]
#[path = "mail_inbox_probe/ids.rs"]
mod ids;
#[cfg(any(target_os = "macos", test))]
#[path = "mail_inbox_probe/order.rs"]
mod order;
#[cfg(target_os = "macos")]
#[path = "mail_inbox_probe/reply.rs"]
mod reply;
#[cfg(target_os = "macos")]
#[path = "mail_inbox_probe/run.rs"]
mod run;
#[cfg(any(target_os = "macos", test))]
#[path = "mail_inbox_probe/stats.rs"]
mod stats;
#[cfg(any(target_os = "macos", test))]
#[path = "mail_inbox_probe/watch.rs"]
mod watch;

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    run::run()
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(2)
}
