//! Measures how fast Apple Mail answers questions about a large inbox, how it
//! sends a reply, which ways of putting a text into a message work, and whether
//! the commands `create_draft` and `send` get a text there unchanged. The native
//! signature comparison shows which signatures Mail adds by itself. The
//! assigned-source probe reads the same made-up inbox without changing it.
//!
//! It runs only on a test Mac that is a virtual machine, and only while the
//! made-up account of `scripts/desk/mail-speed/mail_lab.py` is the only account
//! in Mail. The inbox speed check and the assigned reader do not change a mail.
//! The sending checks verify the account, outgoing server, sender and recipients
//! again immediately before sending.
//!
//! `scripts/desk-build-mail-speed.sh` builds and signs it. The companion scripts
//! run the speed, native reply and signature checks. Workers build it but never
//! run it.
//!
//! Requires CK_DESK_PROBE_APPROVED=1 and a private XDG_DATA_HOME under
//! /tmp/cereb-desk. Results go to `--report /tmp/cereb-desk/run-NAME.log`. Those
//! of the speed measurement hold times, sizes and counts, never text from a mail.
//! Those of the others quote the made-up mails.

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
#[path = "mail_inbox_probe/product.rs"]
mod product;
#[cfg(target_os = "macos")]
#[path = "mail_inbox_probe/reply.rs"]
mod reply;
#[cfg(target_os = "macos")]
#[path = "mail_inbox_probe/run.rs"]
mod run;
#[cfg(target_os = "macos")]
#[path = "mail_inbox_probe/signatures.rs"]
mod signatures;
#[cfg(target_os = "macos")]
#[path = "mail_inbox_probe/soak.rs"]
mod soak;
#[cfg(any(target_os = "macos", test))]
#[path = "mail_inbox_probe/stats.rs"]
mod stats;
#[cfg(target_os = "macos")]
#[path = "mail_inbox_probe/text.rs"]
mod text;
#[cfg(any(target_os = "macos", test))]
#[path = "mail_inbox_probe/text_cases.rs"]
mod text_cases;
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
