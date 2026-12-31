//! Observe the kernel readings used by the Mail thread rules.

use cerebellum_permissions::email_rules::mail_threads::{Threads, LONGEST_READING};

const _: () =
    assert!(LONGEST_READING.as_nanos() == cerebellum_macos::apple_mail::LONGEST_READING.as_nanos());

pub fn from_native(read: cerebellum_macos::apple_mail::WorkerThreads) -> Threads {
    Threads {
        blocked: read.blocked,
        state: read.state,
    }
}

/// One reading of this run of Mail.
pub fn read(
    mail: &cerebellum_macos::apple_mail::MailProcess,
    deadline: std::time::Instant,
) -> Option<Threads> {
    mail.worker_threads(deadline).map(from_native)
}
