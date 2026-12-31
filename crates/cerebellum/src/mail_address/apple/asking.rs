//! Sends the events of one question to Mail within the question's time.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashSet},
    time::{Duration, Instant},
};

use super::{
    super::SourceError,
    raw::{EventError, Fact, Inbox, RawMail, Value},
    slow::{self, Part},
};
use crate::mail_threads::note;

/// The most time for one event about everything in Mail or in one inbox. With 30,000
/// mails Mail took up to 0.84 seconds for one about the whole inbox, and about 16
/// milliseconds for any other. But right after it had loaded an inbox, it once took
/// 1.8 seconds for a small one.
const LIMIT: Duration = Duration::from_secs(5);
/// The same for one about a single mail. This is enough to mark the mail as slow,
/// but less than [`ENOUGH`], so this event itself begins no pause. Mail may still be
/// busy with it afterwards, though, and then the next question can begin one.
const MAIL_LIMIT: Duration = Duration::from_secs(2);
const _: () = assert!(MAIL_LIMIT.as_nanos() < ENOUGH.as_nanos());
/// An event is only sent with at least this much time.
pub(super) const INBOX_LEAST: Duration = Duration::from_secs(2);
const MAIL_LEAST: Duration = Duration::from_millis(500);
/// Mail counts as not answering only if an event had this much time. With less,
/// the question was short of time, and that is no reason to leave Mail alone.
pub(super) const ENOUGH: Duration = Duration::from_secs(3);

/// What macOS reports for an event without an answer in time.
pub(super) const TIMED_OUT: SourceError = SourceError::OsStatus(-1712);

/// One question to one running Mail.
pub(super) struct Asking<'a, R: RawMail> {
    pub raw: &'a R,
    pub mail: R::Process,
    pub deadline: Instant,
    /// How much time an event had that got no answer.
    pub unanswered: Cell<Option<Duration>>,
    /// What this event asked of a mail, if it was about one, and that time.
    pub slow_mail: RefCell<Option<(slow::Slow, Duration)>>,
    /// These count as unreadable without asking.
    pub passed_over: HashSet<slow::Slow>,
    /// The error that the caller only sees as a missing mail.
    pub hidden_error: Cell<Option<SourceError>>,
    #[cfg(any(test, mail_source_reviewed))]
    pub open: Option<crate::mail_address::source::checks::Gate>,
}

/// The facts to read of one mail.
pub(super) struct Wanted<'a> {
    pub inbox: &'a Inbox,
    pub number: u64,
    pub facts: &'a [Fact],
}

/// The facts read of one mail.
#[derive(Default)]
pub(super) struct Facts(BTreeMap<Fact, Value>);

/// Each takes the fact out, or is None if it wasn't asked for or has another
/// form than it should.
impl Facts {
    pub(super) fn flag(&mut self, fact: Fact) -> Option<bool> {
        match self.0.remove(&fact)? {
            Value::Flag(flag) => Some(flag),
            _ => None,
        }
    }

    pub(super) fn number(&mut self, fact: Fact) -> Option<i64> {
        match self.0.remove(&fact)? {
            Value::Number(number) => Some(number),
            _ => None,
        }
    }

    pub(super) fn text(&mut self, fact: Fact) -> Option<Option<String>> {
        match self.0.remove(&fact)? {
            Value::Text(text) => Some(text),
            _ => None,
        }
    }

    pub(super) fn texts(&mut self, fact: Fact) -> Option<Vec<Option<String>>> {
        match self.0.remove(&fact)? {
            Value::Texts(texts) => Some(texts),
            _ => None,
        }
    }
}

impl<R: RawMail> Asking<'_, R> {
    pub(super) fn left(&self) -> Duration {
        #[cfg(any(test, mail_source_reviewed))]
        if self.open.as_ref().is_some_and(|open| !open()) {
            return Duration::ZERO;
        }
        self.deadline.saturating_duration_since(Instant::now())
    }

    pub(super) fn time(&self, least: Duration) -> Result<Duration, SourceError> {
        let left = self.left();
        if left < least {
            return Err(SourceError::Deadline);
        }
        Ok(left.min(LIMIT))
    }

    /// The time for an event about a single mail.
    pub(super) fn time_for_a_mail(&self) -> Result<Duration, SourceError> {
        Ok(self.time(MAIL_LEAST)?.min(MAIL_LIMIT))
    }

    /// What the error of an event that had this much time means for the whole
    /// question.
    fn whole(&self, error: EventError, limit: Duration) -> SourceError {
        if error == EventError::TimedOut {
            self.unanswered.set(Some(limit));
            note(|| format!("no answer to an event within {} ms", limit.as_millis()));
        }
        whole(error, limit)
    }

    pub(super) fn inboxes(&self) -> Result<Vec<Inbox>, SourceError> {
        let limit = self.time(MAIL_LEAST)?;
        let inboxes = self.raw.inboxes(self.mail, limit);
        inboxes.map_err(|error| self.whole(error, limit))
    }

    pub(super) fn numbers(&self, inbox: &Inbox) -> Result<Vec<u64>, SourceError> {
        let limit = self.time(INBOX_LEAST)?;
        let numbers = self.raw.numbers(self.mail, inbox, limit);
        numbers.map_err(|error| self.whole(error, limit))
    }

    pub(super) fn dates(&self, inbox: &Inbox) -> Result<Vec<Option<i64>>, SourceError> {
        let limit = self.time(INBOX_LEAST)?;
        let dates = self.raw.dates(self.mail, inbox, limit);
        dates.map_err(|error| self.whole(error, limit))
    }

    /// None if Mail doesn't say.
    pub(super) fn server(&self, account: &str) -> Result<Option<String>, SourceError> {
        let limit = self.time(MAIL_LEAST)?;
        match self.raw.server(self.mail, account, limit) {
            Err(EventError::Gone | EventError::Unreadable) => Ok(None),
            server => server.map_err(|error| self.whole(error, limit)),
        }
    }

    /// True as well if Mail doesn't say: the person is rather told of an
    /// original that then doesn't go along than not told of one that does.
    pub(super) fn quotes_original(&self) -> Result<bool, SourceError> {
        let limit = self.time(MAIL_LEAST)?;
        match self.raw.quotes_original(self.mail, limit) {
            Err(EventError::Gone | EventError::Unreadable) => Ok(true),
            quotes => quotes.map_err(|error| self.whole(error, limit)),
        }
    }

    /// Whether Mail isn't asked for this part of the mail, because it didn't
    /// answer in time for it before.
    pub(super) fn passes_over(&self, inbox: &Inbox, number: u64, part: Part) -> bool {
        let mail = (inbox.account.clone(), number);
        self.passed_over.contains(&(mail, part))
    }

    /// For a mail that is known to be visible. Without its details it can't be told,
    /// but it is there, so it must not count as missing.
    pub(super) fn check_details(&self, inbox: &Inbox, number: u64) -> Result<(), SourceError> {
        if self.passes_over(inbox, number, Part::Details) {
            Err(SourceError::Deadline)
        } else {
            Ok(())
        }
    }

    /// Reads the facts of several mails, in their order. A mail is None if it
    /// is gone or one of its facts can't be read. The answer ends in front of
    /// the first mail there was no time for or that Mail was silent about. It is
    /// an error only if Mail had enough time and there is no mail in front.
    ///
    /// Mail gets one event after the other. It answers one about every 16
    /// milliseconds however many wait, and with several waiting it leaves
    /// single ones lying for half a second or for good.
    pub(super) fn facts(&self, wanted: &[Wanted<'_>]) -> Result<Vec<Option<Facts>>, SourceError> {
        let mut read = Vec::with_capacity(wanted.len());
        'mails: for mail in wanted {
            let passed_over = |part| self.passes_over(mail.inbox, mail.number, part);
            let mut parts = mail.facts.iter().copied().map(Part::of);
            if passed_over(Part::Whole) || parts.any(passed_over) {
                read.push(None);
                continue;
            }
            let mut facts = BTreeMap::new();
            for fact in mail.facts {
                let Ok(limit) = self.time_for_a_mail() else {
                    return Ok(read);
                };
                let answer = self
                    .raw
                    .fact(self.mail, mail.inbox, mail.number, *fact, limit);
                match answer {
                    Ok(value) => facts.insert(*fact, value),
                    Err(EventError::Gone | EventError::Unreadable) => {
                        read.push(None);
                        continue 'mails;
                    }
                    Err(error) => {
                        if error == EventError::TimedOut {
                            let name = (mail.inbox.account.clone(), mail.number);
                            let slow = (name, Part::of(*fact));
                            self.slow_mail.replace(Some((slow, limit)));
                        }
                        match self.whole(error, limit) {
                            SourceError::Deadline => return Ok(read),
                            TIMED_OUT if !read.is_empty() => return Ok(read),
                            error => return Err(error),
                        }
                    }
                };
            }
            read.push(Some(Facts(facts)));
        }
        Ok(read)
    }

    /// The facts of one mail, or None if it is gone or can't be read.
    pub(super) fn facts_of(
        &self,
        inbox: &Inbox,
        number: u64,
        facts: &[Fact],
    ) -> Result<Option<Facts>, SourceError> {
        let wanted = Wanted {
            inbox,
            number,
            facts,
        };
        self.facts(&[wanted])?.pop().ok_or(SourceError::Deadline)
    }
}

fn whole(error: EventError, limit: Duration) -> SourceError {
    match error {
        EventError::NotRunning => SourceError::NotRunning,
        // An inbox that is gone was listed a moment ago, so its account was
        // removed or switched off meanwhile. The next question knows it.
        EventError::Restarted | EventError::Gone => SourceError::Restarted,
        EventError::TimedOut if limit < ENOUGH => SourceError::Deadline,
        EventError::TimedOut => TIMED_OUT,
        EventError::Unreadable => SourceError::Internal,
        EventError::Os(status) => SourceError::OsStatus(status),
    }
}
