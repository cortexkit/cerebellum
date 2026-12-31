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
    mail.worker_threads(deadline).map(from_native)
}
