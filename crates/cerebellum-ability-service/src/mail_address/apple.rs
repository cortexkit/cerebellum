//! The mail of Apple Mail, read through Mail's own scripting interface.

mod asking;
#[cfg(any(
    any(test, ability_fixtures),
    mail_source_reviewed,
    all(feature = "desk-probe", target_os = "macos")
))]
pub(super) mod assigned;
#[cfg(any(test, ability_fixtures))]
pub(super) mod for_tests;
#[cfg(all(
    target_os = "macos",
    any(test, ability_fixtures, mail_source_reviewed, feature = "desk-probe")
))]
mod native;
pub(crate) mod raw;
#[cfg(test)]
mod tests;
mod text;

use std::{
    cell::Cell,
    io,
    sync::{atomic::AtomicU64, mpsc, Arc},
    thread,
    time::{Duration, Instant},
};

use self::{
    asking::{Asking, ENOUGH},
    raw::{EventError, RawMail},
};
use super::{pause::Pause, MailSource, SourceError, State};
use crate::email_rules::mail_threads::Threads;

#[cfg(all(target_os = "macos", any(mail_source_reviewed, feature = "desk-probe")))]
pub(super) use native::Native;

/// Kept free at the end of a question. An event can wait for its answer as long
/// as the question has time, and what its silence means has to reach the caller
/// before that time is over. On a Mac, waits of 4 and 10 seconds ended about 0.1
/// seconds late.
const ANSWER_RESERVE: Duration = Duration::from_millis(300);
/// How long to wait until macOS tells whether this program may control Mail. That
/// takes milliseconds while Mail answers.
const STATE_LIMIT: Duration = Duration::from_secs(2);

enum QuestionMode {
    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    Assigned,
    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    Source(super::source::checks::Gate),
}

pub(crate) struct AppleMail<R: RawMail> {
    raw: Arc<R>,
    pause: Pause,
    /// The run of Mail that was silent because it answers no program any more.
    used_up: Option<R::Process>,
    #[cfg(any(
        any(test, ability_fixtures),
        mail_source_reviewed,
        all(feature = "desk-probe", target_os = "macos")
    ))]
    assigned_permission: Option<(R::Process, mpsc::Receiver<State>)>,
    #[cfg(any(
        any(test, ability_fixtures),
        mail_source_reviewed,
        all(feature = "desk-probe", target_os = "macos")
    ))]
    attended_process: Option<R::Process>,
    #[cfg(any(
        any(test, ability_fixtures),
        all(feature = "desk-probe", mail_source_reviewed)
    ))]
    attended_pair: bool,
    /// Set by a test to let the start of every thread fail, as it does when the
    /// computer has no room for another one.
    #[cfg(test)]
    no_threads: bool,
    /// How many seconds a test let pass without waiting for them.
    #[cfg(test)]
    skipped: Arc<AtomicU64>,
}

impl<R: RawMail> AppleMail<R> {
    /// `pauses` counts how often Mail was left alone because it didn't answer.
    pub(crate) fn new(raw: Arc<R>, pauses: Arc<AtomicU64>) -> Self {
        Self {
            raw,
            pause: Pause::new(pauses),
            used_up: None,
            #[cfg(any(
                any(test, ability_fixtures),
                mail_source_reviewed,
                all(feature = "desk-probe", target_os = "macos")
            ))]
            assigned_permission: None,
            #[cfg(any(
                any(test, ability_fixtures),
                mail_source_reviewed,
                all(feature = "desk-probe", target_os = "macos")
            ))]
            attended_process: None,
            #[cfg(any(
                any(test, ability_fixtures),
                all(feature = "desk-probe", mail_source_reviewed)
            ))]
            attended_pair: false,
            #[cfg(test)]
            no_threads: false,
            #[cfg(test)]
            skipped: Arc::default(),
        }
    }

    /// The time used by the pause. Tests can advance it without sleeping.
    fn now(&self) -> Instant {
        let now = Instant::now();
        #[cfg(test)]
        let now = now + Duration::from_secs(self.skipped.load(std::sync::atomic::Ordering::SeqCst));
        now
    }

    fn start_thread(&self, work: impl FnOnce() + Send + 'static) -> io::Result<()> {
        #[cfg(test)]
        if self.no_threads {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let thread = thread::Builder::new().name("mail-permission".into());
        thread.spawn(work).map(drop)
    }

    /// Runs one question against the Mail that is running now.
    fn question<T>(
        &mut self,
        deadline: Instant,
        _mode: QuestionMode,
        completed: impl FnOnce(&T) -> bool,
        ask: impl FnOnce(&mut Self, &Asking<'_, R>) -> Result<T, SourceError>,
    ) -> Result<T, SourceError> {
        #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
        let open = match &_mode {
            QuestionMode::Source(open) if !open() => return Err(SourceError::Deadline),
            QuestionMode::Source(open) => Some(Arc::clone(open)),
            #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
            QuestionMode::Assigned => None,
        };
        let raw = Arc::clone(&self.raw);
        let used_up = |mail: R::Process| {
            let read = raw.worker_threads(mail, deadline);
            read.is_some_and(Threads::used_up)
        };
        if self.pause.holds(self.now()) {
            // It was only slow when the pause began, but may not be any more.
            // The pause ends then: Mail works on nothing that it could be left
            // alone for, and once the person has restarted it, it answers.
            return match raw.process(deadline) {
                Ok(mail) if used_up(mail) => {
                    self.pause.answered();
                    self.used_up = Some(mail);
                    Err(SourceError::RestartNeeded)
                }
                _ => Err(SourceError::Deadline),
            };
        }
        let mail = raw.process(deadline).map_err(|error| match error {
            EventError::NotRunning => SourceError::NotRunning,
            EventError::Restarted | EventError::Gone => SourceError::Restarted,
            // Sending nothing yet, this only ran out of the question's time.
            EventError::TimedOut => SourceError::Deadline,
            EventError::Unreadable | EventError::Os(_) => SourceError::Internal,
        })?;
        // Another event to it would only cost the time until it isn't answered.
        if self.used_up == Some(mail) && used_up(mail) {
            return Err(SourceError::RestartNeeded);
        }
        self.used_up = None;
        let asking = Asking {
            raw: &*raw,
            mail,
            deadline: deadline.checked_sub(ANSWER_RESERVE).unwrap_or(deadline),
            unanswered: Cell::new(None),
            hidden_error: Cell::new(None),
            #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
            open,
        };
        let answer = ask(self, &asking);
        let unanswered = asking.unanswered.get();
        if unanswered.is_some() && used_up(mail) {
            self.used_up = Some(mail);
            return Err(SourceError::RestartNeeded);
        }
        let error = answer.as_ref().err().copied();
        let error = error.or(asking.hidden_error.get());
        // Even with an answer to the whole question, one of its events can have got
        // none.
        let lost = match error {
            None | Some(SourceError::Deadline) => unanswered.is_some(),
            Some(_) => true,
        };
        // A Mail that quits doesn't answer either. That is no reason to leave the
        // next one alone, and it says nothing about the mail that was asked about.
        if lost && gone(&*raw, mail, deadline) {
            return Err(SourceError::Restarted);
        }
        if unanswered.is_some_and(|limit| limit >= ENOUGH) {
            self.pause.begin(self.now());
        } else if error.is_none() && answer.as_ref().is_ok_and(completed) {
            self.pause.answered();
        }
        answer
    }
}

impl<R: RawMail> MailSource for AppleMail<R> {
    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    fn assigned_read(
        &mut self,
        query: super::source::tool::Question,
        deadline: Instant,
    ) -> super::assigned::Result<super::source::tool::Reading> {
        self.read_assignment(query, deadline)
    }

    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    fn source_reread(
        &mut self,
        query: super::source::checks::Reread,
        deadline: Instant,
    ) -> super::assigned::Result<Vec<super::batches::Item>> {
        self.reread_members(query, deadline)
    }

    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    fn source_inventory(
        &mut self,
        open: super::source::checks::Gate,
        deadline: Instant,
    ) -> super::assigned::Result<super::assigned::accounts::Inventory> {
        self.source_picker(open, deadline)
    }

    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    fn source_piece(
        &mut self,
        query: super::source::checks::Question,
        deadline: Instant,
    ) -> super::assigned::Result<super::source::checks::Piece> {
        self.check_piece(query, deadline)
    }

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    fn assigned_picker(
        &mut self,
        loopback: super::assigned::accounts::Loopback,
        deadline: Instant,
    ) -> super::assigned::Result<super::assigned::accounts::Inventory> {
        self.assigned_question(deadline, |session| session.inventory(loopback))
    }

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    fn assigned_page(
        &mut self,
        scan: super::assigned::scan::Scan,
        loopback: super::assigned::accounts::Loopback,
        deadline: Instant,
    ) -> super::assigned::Result<super::assigned::scan::ScanPage> {
        self.scan_assigned(scan, loopback, deadline)
    }

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    fn assigned_open(
        &mut self,
        open: super::assigned::open::Open,
        loopback: super::assigned::accounts::Loopback,
        deadline: Instant,
    ) -> super::assigned::open::OpenResult {
        self.open_assigned(open, loopback, deadline)
    }

    #[cfg(test)]
    fn assigned_check(
        &mut self,
        check: super::assigned::Check,
        deadline: Instant,
    ) -> super::assigned::Result<usize> {
        self.assigned_question(deadline, |session| session.check(&check))
    }

    fn start_anew(&mut self) {
        #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
        let attended_process = self.attended_process;
        #[cfg(any(
            any(test, ability_fixtures),
            all(feature = "desk-probe", mail_source_reviewed)
        ))]
        let attended_pair = self.attended_pair;
        *self = Self::new(Arc::clone(&self.raw), self.pause.counter());
        #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
        {
            self.attended_process = attended_process;
        }
        #[cfg(any(
            any(test, ability_fixtures),
            all(feature = "desk-probe", mail_source_reviewed)
        ))]
        {
            self.attended_pair = attended_pair;
        }
    }
}

/// Whether Mail quit since `mail` was found. Not known counts as no.
fn gone<R: RawMail>(raw: &R, mail: R::Process, deadline: Instant) -> bool {
    match raw.process(deadline) {
        Ok(now) => now != mail,
        Err(error) => matches!(error, EventError::NotRunning | EventError::Restarted),
    }
}
