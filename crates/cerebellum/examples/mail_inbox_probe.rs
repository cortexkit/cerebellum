//! Measures how fast Apple Mail answers questions about a large inbox, how it
//! sends a reply, which ways of putting a text into a message work, and whether
//! the commands `create_draft` and `send` get a text there unchanged. It also lets
//! the reader for one mail address read, for `scripts/desk/mail-speed/mail_source.py`
//! to compare with what the made-up server sent, and `messages.reply` answer, for
//! `mail_answers.py` next to it to compare with what that server got. For
//! `mail_signatures.py` it chooses signatures in Mail's settings and makes messages
//! without the commands, to see which signature Mail adds by itself. And it makes
//! messages until Mail answers no program any more, to see what the commands and
//! the reader say then, or until the module restarts Mail for an allowed email.
//!
//! It runs only on a test Mac that is a virtual machine, and only while the
//! made-up account of `scripts/desk/mail-speed/mail_lab.py` is the only account
//! in Mail. The speed measurement and the reader for one address read and never
//! change a mail. The others write and send, and directly before each sending they check again that the
//! account, its outgoing server, the sender and all recipients are made up.
//!
//! `scripts/desk-build-mail-speed.sh` builds and signs it, and
//! `scripts/desk/mail-speed/run-mail-speed.sh`, and `run-mail-reply.sh`,
//! `run-mail-source.sh`, `run-mail-answers.sh`, `run-mail-signatures.sh` and
//! `run-mail-limit.sh` and `run-mail-restart.sh` next to it, start it for each step.
//! Workers build it but never run it.
//!
//! Requires CK_DESK_PROBE_APPROVED=1 and a private XDG_DATA_HOME under
//! /tmp/cereb-desk. Results go to `--report /tmp/cereb-desk/run-NAME.log`. Those
//! of the speed measurement hold times, sizes and counts, never text from a mail.
//! Those of the others quote the made-up mails.

#[cfg(all(target_os = "macos", mail_address_reviewed))]
#[path = "mail_inbox_probe/answers.rs"]
mod answers;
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
#[cfg(all(target_os = "macos", mail_address_reviewed))]
#[path = "mail_inbox_probe/limit.rs"]
mod limit;
#[cfg(any(all(target_os = "macos", mail_address_reviewed), test))]
#[path = "mail_inbox_probe/limit_case.rs"]
// Without the address key only the room that is left is asked for.
#[cfg_attr(not(mail_address_reviewed), allow(dead_code))]
mod limit_case;
#[cfg(any(target_os = "macos", test))]
#[path = "mail_inbox_probe/order.rs"]
mod order;
#[cfg(target_os = "macos")]
#[path = "mail_inbox_probe/product.rs"]
mod product;
#[cfg(target_os = "macos")]
#[path = "mail_inbox_probe/reply.rs"]
mod reply;
#[cfg(all(target_os = "macos", mail_address_reviewed))]
#[path = "mail_inbox_probe/restart.rs"]
mod restart;
#[cfg(any(all(target_os = "macos", mail_address_reviewed), test))]
#[path = "mail_inbox_probe/restart_case.rs"]
mod restart_case;
#[cfg(target_os = "macos")]
#[path = "mail_inbox_probe/run.rs"]
mod run;
#[cfg(target_os = "macos")]
#[path = "mail_inbox_probe/signatures.rs"]
mod signatures;
#[cfg(target_os = "macos")]
#[path = "mail_inbox_probe/soak.rs"]
mod soak;
#[cfg(target_os = "macos")]
#[path = "mail_inbox_probe/source.rs"]
mod source;
#[cfg(any(target_os = "macos", test))]
#[path = "mail_inbox_probe/source_calls.rs"]
mod source_calls;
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
