//! The real Mail, and the computer around it, for [`crate::mail_restart`].

use std::{
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use cerebellum_macos::{
    apple_mail::{self, EventWindow, MailContents, MailError, MailProcess},
    EventSourceStateTable,
};

use crate::{
    email_rules::mail_threads::Threads,
    mail_restart::{Contents, Mail, Process, Quit},
};

use super::{native::Native, Adapter};

/// How long finding Mail and checking its signature may take.
const FIND_LIMIT: Duration = Duration::from_secs(2);
/// Mail can end without an answer, and its process shows that. So a longer wait
/// for the answer would only hold up the look at the process.
const QUIT_EVENT_LIMIT: Duration = Duration::from_secs(5);
/// macOS had Mail's process after less than a second.
const OPEN_LIMIT: Duration = Duration::from_secs(10);
/// `userCanceledErr`: Mail or the person said no.
const CANCELLED: i32 = -128;

pub(super) struct NativeMail {
    began: Instant,
    /// The process that was checked last. Checking takes time, and nothing may
    /// come between the last look at Mail and the event that ends it.
    checked: Mutex<Option<MailProcess>>,
    #[cfg(feature = "desk-probe")]
    attended_process: Option<MailProcess>,
}

impl Default for NativeMail {
    fn default() -> Self {
        Self {
            began: Instant::now(),
            checked: Mutex::default(),
            #[cfg(feature = "desk-probe")]
            attended_process: None,
        }
    }
}

/// Mail counts its windows separately from listing them. An incomplete list
/// must not hide an open message from the restart check.
fn restart_contents(contents: MailContents) -> Contents {
    Contents {
        windows: contents.windows,
        viewer_windows: contents.viewer_windows,
        window_count: contents.window_count,
        outbox: contents.outbox,
    }
}

fn what_became_of_quit(answer: Result<(), MailError>) -> Quit {
    match answer {
        Err(MailError::Reply(CANCELLED)) => Quit::Declined,
        // -1743 and -1744: macOS didn't let the event through.
        Err(
            MailError::Transport(-1743 | -1744)
            | MailError::NotRunning
            | MailError::IdentityChanged
            | MailError::Expired
            | MailError::BuildFailed
            | MailError::EventsClosed,
        ) => Quit::NotSent,
        // Any other error can be that of a Mail that ended before it answered.
        Ok(()) | Err(_) => Quit::Asked,
    }
}

/// Nobody is there to answer macOS, so it must not ask for a permission.
fn find() -> Option<MailProcess> {
    let mail = MailProcess::running(Instant::now() + FIND_LIMIT).ok()?;
    Some(mail.never_asking())
}

impl NativeMail {
    #[cfg(all(feature = "desk-probe", not(test)))]
    pub(super) fn for_attended_process(process: MailProcess) -> Self {
        Self {
            attended_process: Some(process),
            ..Self::default()
        }
    }

    fn checked(&self, mail: &Process) -> Option<MailProcess> {
        let checked = *self.checked.lock().unwrap_or_else(PoisonError::into_inner);
        checked.filter(|known| (known.pid(), known.started()) == (mail.pid, mail.started))
    }
}

impl Mail for NativeMail {
    fn lock(&self) -> Arc<Mutex<()>> {
        Native::which_may_ask(false).text_lock()
    }

    fn running(&self) -> Option<Process> {
        let mail = find()?;
        #[cfg(feature = "desk-probe")]
        if self
            .attended_process
            .is_some_and(|expected| expected != mail)
        {
            return None;
        }
        let app = mail.app()?;
        *self.checked.lock().unwrap_or_else(PoisonError::into_inner) = Some(mail);
        Some(Process {
            pid: mail.pid(),
            started: mail.started(),
            app,
        })
    }

    fn threads(&self, mail: &Process) -> Option<Threads> {
        let mail = self.checked(mail)?;
        let read = mail.worker_threads(Instant::now() + FIND_LIMIT);
        read.map(crate::mail_threads::from_native)
    }

    fn idle(&self) -> Option<Duration> {
        // The table of the hardware, so that an agent's own keystrokes to one
        // app don't count as a person.
        let seconds = cerebellum_macos::seconds_since_last_input(EventSourceStateTable::HidSystem);
        Duration::try_from_secs_f64(seconds).ok()
    }

    fn in_front(&self) -> Option<u32> {
        cerebellum_macos::frontmost_process_id()?.try_into().ok()
    }

    fn contents(&self, mail: &Process) -> Option<Contents> {
        let limit = apple_mail::CONTENTS_TIMEOUT;
        let mut window = EventWindow::new(Instant::now() + limit, limit);
        let contents = self.checked(mail)?.contents(&mut window).ok()?;
        Some(restart_contents(contents))
    }

    fn quit(&self, mail: &Process) -> Quit {
        let Some(mail) = self.checked(mail) else {
            return Quit::NotSent;
        };
        what_became_of_quit(mail.quit(QUIT_EVENT_LIMIT))
    }

    fn runs(&self, mail: &Process) -> bool {
        cerebellum_macos::process_start_time_micros(mail.pid) == Some(mail.started)
    }

    fn open(&self, app: &Path) -> bool {
        apple_mail::open_in_background(app, OPEN_LIMIT)
    }

    fn answers(&self) -> bool {
        let limit = apple_mail::ACCOUNTS_TIMEOUT;
        let mut window = EventWindow::new(Instant::now() + limit, limit);
        // It had an account before. One that names none hasn't loaded them yet.
        find().is_some_and(|mail| {
            let accounts = mail.accounts(&mut window);
            accounts.is_ok_and(|accounts| !accounts.is_empty())
        })
    }

    fn sleep(&self, time: Duration) {
        std::thread::sleep(time);
    }

    fn clock(&self) -> Duration {
        self.began.elapsed()
    }

    fn wall_ms(&self) -> u64 {
        crate::wall_clock_ms()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mail can answer that it can't find its windows and still count some. Without
    /// that count an open message wouldn't keep Mail open.
    #[test]
    fn what_mail_says_about_its_windows_arrives_unchanged() {
        for (windows, viewer_windows) in [
            (None, None),
            (None, Some(vec![4])),
            (Some(vec![4]), None),
            (Some(vec![4, 7]), Some(vec![4, 5])),
        ] {
            let read = MailContents {
                windows: windows.clone(),
                viewer_windows: viewer_windows.clone(),
                window_count: 3,
                outbox: 2,
            };
            let expected = Contents {
                windows,
                viewer_windows,
                window_count: 3,
                outbox: 2,
            };
            assert_eq!(restart_contents(read), expected);
        }
    }

    #[test]
    fn only_an_event_that_cannot_have_arrived_counts_as_not_sent() {
        for (answer, expected) in [
            (Ok(()), Quit::Asked),
            (Err(MailError::Reply(-128)), Quit::Declined),
            // Mail may have ended before it answered, or answers late.
            (Err(MailError::Transport(-609)), Quit::Asked),
            (Err(MailError::Transport(-1712)), Quit::Asked),
            (Err(MailError::Transport(-128)), Quit::Asked),
            (Err(MailError::Reply(-10_000)), Quit::Asked),
            (Err(MailError::BadReply), Quit::Asked),
            (Err(MailError::Transport(-1743)), Quit::NotSent),
            (Err(MailError::Transport(-1744)), Quit::NotSent),
            (Err(MailError::NotRunning), Quit::NotSent),
            (Err(MailError::IdentityChanged), Quit::NotSent),
            (Err(MailError::Expired), Quit::NotSent),
            (Err(MailError::BuildFailed), Quit::NotSent),
            (Err(MailError::EventsClosed), Quit::NotSent),
        ] {
            assert_eq!(what_became_of_quit(answer), expected, "{answer:?}");
        }
    }
}
