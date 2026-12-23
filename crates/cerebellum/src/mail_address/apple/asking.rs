//! Sends the events of one question to Mail within the question's time.

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use super::{
    super::SourceError,
    raw::{EventError, Fact, Inbox, RawMail, Value},
};

/// For an event about every mail of an inbox. With 30,000 mails Mail took up
/// to 0.84 seconds.
const INBOX_LIMIT: Duration = Duration::from_secs(5);
/// For any other event. Mail took about 16 milliseconds.
const MAIL_LIMIT: Duration = Duration::from_secs(2);
/// An event is only sent with at least this much time. One that Mail would
/// have answered must not look like one that blocks it.
const INBOX_LEAST: Duration = Duration::from_secs(2);
const MAIL_LEAST: Duration = Duration::from_millis(500);

/// What macOS reports for an event without an answer in time.
pub(super) const TIMED_OUT: SourceError = SourceError::OsStatus(-1712);

/// One question to one running Mail.
pub(super) struct Asking<'a, R: RawMail> {
    pub raw: &'a R,
    pub mail: R::Process,
    pub deadline: Instant,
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
    fn left(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    fn time(&self, limit: Duration, least: Duration) -> Result<Duration, SourceError> {
        let left = self.left();
        if left < least {
            return Err(SourceError::Deadline);
        }
        Ok(left.min(limit))
    }

    pub(super) fn inboxes(&self) -> Result<Vec<Inbox>, SourceError> {
        let limit = self.time(MAIL_LIMIT, MAIL_LEAST)?;
        self.raw.inboxes(self.mail, limit).map_err(whole)
    }

    pub(super) fn numbers(&self, inbox: &Inbox) -> Result<Vec<u64>, SourceError> {
        let limit = self.time(INBOX_LIMIT, INBOX_LEAST)?;
        self.raw.numbers(self.mail, inbox, limit).map_err(whole)
    }

    pub(super) fn dates(&self, inbox: &Inbox) -> Result<Vec<Option<i64>>, SourceError> {
        let limit = self.time(INBOX_LIMIT, INBOX_LEAST)?;
        self.raw.dates(self.mail, inbox, limit).map_err(whole)
    }

    /// Reads the facts of several mails, in their order. A mail is None if it
    /// is gone or one of its facts can't be read. The answer ends in front of
    /// the first mail there was no time for.
    ///
    /// Mail gets one event after the other. It answers one about every 16
    /// milliseconds however many wait, and with several waiting it leaves
    /// single ones lying for half a second or for good.
    pub(super) fn facts(&self, wanted: &[Wanted<'_>]) -> Result<Vec<Option<Facts>>, SourceError> {
        let mut read = Vec::with_capacity(wanted.len());
        'mails: for mail in wanted {
            let mut facts = BTreeMap::new();
            for fact in mail.facts {
                let Ok(limit) = self.time(MAIL_LIMIT, MAIL_LEAST) else {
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
                    Err(error) => return Err(whole(error)),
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

/// What an event's error means for the whole question.
fn whole(error: EventError) -> SourceError {
    match error {
        EventError::NotRunning => SourceError::NotRunning,
        // An inbox that is gone was listed a moment ago, so its account was
        // removed or switched off meanwhile. The next question knows it.
        EventError::Restarted | EventError::Gone => SourceError::Restarted,
        EventError::TimedOut => TIMED_OUT,
        EventError::Unreadable => SourceError::Internal,
        EventError::Os(status) => SourceError::OsStatus(status),
    }
}
