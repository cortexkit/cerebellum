//! How near Apple Mail is to answering no program any more.
//!
//! Each message that a program makes in Mail (a new one, a reply, a forward)
//! holds one of Mail's shared worker threads until Mail quits, whatever becomes
//! of the message. That is a fault of Mail, and it counts the messages of every
//! program. macOS gives a process 64 of these threads. Once they are used up,
//! Mail answers no program any more, not even one that only reads, and only a
//! restart of Mail helps. The number of blocked threads can be read without
//! asking Mail anything, and it is the number of such messages so far.

use std::time::Duration;

/// The outcome of a call that needs a restart of Mail first.
pub(crate) const RESTART_NEEDED: &str = "mail_restart_needed";

/// Mail's own work can block many threads for a moment: once 61 were seen after
/// 30 messages. So a number is only believed if it is still that high after
/// this time.
#[cfg_attr(
    not(any(mail_command_worker, all(test, mail_reviewed))),
    allow(dead_code, reason = "only the Mail commands make messages")
)]
pub(crate) const BETWEEN_READINGS: Duration = Duration::from_millis(300);

/// The kernel refuses a reading now and then, and then it is asked again for
/// this long at most.
const LONGEST_READING: Duration = Duration::from_millis(50);
#[cfg(target_os = "macos")]
const _: () =
    assert!(LONGEST_READING.as_nanos() == cerebellum_macos::apple_mail::LONGEST_READING.as_nanos());

/// Two readings and the time between them.
#[cfg_attr(
    not(any(mail_command_worker, all(test, mail_reviewed))),
    allow(dead_code, reason = "only the Mail commands make messages")
)]
pub(crate) const LONGEST_CHECK: Duration =
    BETWEEN_READINGS.saturating_add(LONGEST_READING.saturating_mul(2));

/// One reading of Mail's worker threads. Where it can't be read there is none,
/// and then nothing is refused because of it: a macOS that stops telling the
/// number must not switch Mail off.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Threads {
    pub(crate) blocked: u32,
    /// The kernel's flags.
    pub(crate) state: u32,
}

impl Threads {
    /// Whether no further message should be made. The rest is left for calls
    /// that are already under way and for the person's own scripts.
    #[cfg_attr(
        not(any(mail_command_worker, all(test, mail_reviewed))),
        allow(dead_code, reason = "only the Mail commands make messages")
    )]
    pub(crate) fn nearly_used_up(self) -> bool {
        self.blocked >= 48
    }

    /// Whether this is why a Mail that doesn't answer is silent. Mail's own work
    /// can block as many for a moment, so ask only about a silent one.
    pub(crate) fn used_up(self) -> bool {
        /// More work waits than threads may be started for.
        const WQ_EXCEEDED_CONSTRAINED_THREAD_LIMIT: u32 = 0x1;
        self.state & WQ_EXCEEDED_CONSTRAINED_THREAD_LIMIT != 0 || self.blocked >= 60
    }
}

/// One reading of this run of Mail.
#[cfg(target_os = "macos")]
pub(crate) fn read(
    mail: &cerebellum_macos::apple_mail::MailProcess,
    deadline: std::time::Instant,
) -> Option<Threads> {
    let read = mail.worker_threads(deadline).map(Threads::from);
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
pub(crate) fn note(line: impl FnOnce() -> String) {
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

#[cfg(target_os = "macos")]
impl From<cerebellum_macos::apple_mail::WorkerThreads> for Threads {
    fn from(read: cerebellum_macos::apple_mail::WorkerThreads) -> Self {
        Self {
            blocked: read.blocked,
            state: read.state,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_mail_is_at_the_limit_by_its_number_or_by_the_kernels_flag() {
        for (blocked, state, used_up) in [
            (5, 0, false),
            (59, 0x10, false),
            (60, 0, true),
            (64, 0x11, true),
            (12, 0x1, true),
        ] {
            assert_eq!(Threads { blocked, state }.used_up(), used_up, "{blocked}");
        }
    }
}
