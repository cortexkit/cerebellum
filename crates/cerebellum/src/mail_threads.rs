//! Observe the kernel readings used by the Mail thread rules.

#[cfg(target_os = "macos")]
use crate::email_rules::mail_threads::{Threads, LONGEST_READING};

#[cfg(target_os = "macos")]
const _: () =
    assert!(LONGEST_READING.as_nanos() == cerebellum_macos::apple_mail::LONGEST_READING.as_nanos());

#[cfg(target_os = "macos")]
pub(crate) fn from_native(read: cerebellum_macos::apple_mail::WorkerThreads) -> Threads {
    Threads {
        blocked: read.blocked,
        state: read.state,
    }
}

/// One reading of this run of Mail.
#[cfg(target_os = "macos")]
pub(crate) fn read(
    mail: &cerebellum_macos::apple_mail::MailProcess,
    deadline: std::time::Instant,
) -> Option<Threads> {
    let read = mail.worker_threads(deadline).map(from_native);
    note(|| match read {
        Some(Threads { blocked, state }) => {
            format!("Mail's worker threads: {blocked} blocked, flags {state:#x}")
        }
        None => "Mail's worker threads: the kernel refused, or Mail ended".into(),
    });
    read
}

#[cfg(all(feature = "desk-probe", target_os = "macos"))]
static NOTES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Keeps a line about how a call found out about Mail, for the program that checks
/// the real Mail on a test Mac. Without the `desk-probe` feature nothing is kept.
/// A line never holds a text or an address of an email.
#[cfg(target_os = "macos")]
fn note(line: impl FnOnce() -> String) {
    #[cfg(all(feature = "desk-probe", target_os = "macos"))]
    NOTES.lock().unwrap().push(line());
    #[cfg(not(all(feature = "desk-probe", target_os = "macos")))]
    let _ = line;
}

/// The lines since the last time.
#[cfg(all(feature = "desk-probe", target_os = "macos"))]
pub(crate) fn take_notes() -> Vec<String> {
    std::mem::take(&mut *NOTES.lock().unwrap())
}
