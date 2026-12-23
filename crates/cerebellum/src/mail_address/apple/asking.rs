//! Sends the events of one question to Mail within the question's time.

use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex, OnceLock, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};

use super::{
    super::SourceError,
    raw::{EventError, Fact, Inbox, RawMail, Value},
};

/// Mail answered more events at a time faster, but left some unanswered.
const AT_ONCE: usize = 4;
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

    /// None if Mail doesn't say.
    pub(super) fn server(&self, account: &str) -> Result<Option<String>, SourceError> {
        let limit = self.time(MAIL_LIMIT, MAIL_LEAST)?;
        match self.raw.server(self.mail, account, limit) {
            Err(EventError::Gone | EventError::Unreadable) => Ok(None),
            server => server.map_err(whole),
        }
    }

    /// True as well if Mail doesn't say: the person is rather told of an
    /// original that then doesn't go along than not told of one that does.
    pub(super) fn quotes_original(&self) -> Result<bool, SourceError> {
        let limit = self.time(MAIL_LIMIT, MAIL_LEAST)?;
        match self.raw.quotes_original(self.mail, limit) {
            Err(EventError::Gone | EventError::Unreadable) => Ok(true),
            quotes => quotes.map_err(whole),
        }
    }

    /// Reads the facts of several mails, in their order. A mail is None if it
    /// is gone or one of its facts can't be read. The answer ends in front of
    /// the first mail there was no time for.
    pub(super) fn facts(&self, wanted: &[Wanted<'_>]) -> Result<Vec<Option<Facts>>, SourceError> {
        let events: Vec<_> = wanted
            .iter()
            .flat_map(|mail| mail.facts.iter().map(move |fact| (mail, *fact)))
            .collect();
        let answers: Vec<OnceLock<Option<Value>>> =
            events.iter().map(|_| OnceLock::new()).collect();
        let next = AtomicUsize::new(0);
        let failed = Mutex::new(None);
        let ask = || loop {
            let failure = || failed.lock().unwrap_or_else(PoisonError::into_inner);
            // After a failure the events already sent are still waited for, but
            // Mail gets no further one.
            if failure().is_some() {
                break;
            }
            let Ok(limit) = self.time(MAIL_LIMIT, MAIL_LEAST) else {
                break;
            };
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some((mail, fact)) = events.get(index) else {
                break;
            };
            let answer = match self
                .raw
                .fact(self.mail, mail.inbox, mail.number, *fact, limit)
            {
                Ok(value) => Some(value),
                Err(EventError::Gone | EventError::Unreadable) => None,
                Err(error) => {
                    failure().get_or_insert(whole(error));
                    break;
                }
            };
            let _ = answers[index].set(answer);
        };
        thread::scope(|scope| {
            for _ in 1..AT_ONCE.min(events.len()) {
                // Without another thread the events only take longer.
                let _ = thread::Builder::new().spawn_scoped(scope, ask);
            }
            ask();
        });
        if let Some(error) = failed.into_inner().unwrap_or_else(PoisonError::into_inner) {
            return Err(error);
        }
        let mut answers = answers.into_iter().map(OnceLock::into_inner);
        let mut read = Vec::with_capacity(wanted.len());
        for mail in wanted {
            let of_mail: Vec<_> = answers.by_ref().take(mail.facts.len()).collect();
            let Some(of_mail) = of_mail.into_iter().collect::<Option<Vec<_>>>() else {
                break;
            };
            let facts = mail.facts.iter().copied().zip(of_mail);
            let facts: Option<_> = facts.map(|(fact, value)| Some((fact, value?))).collect();
            read.push(facts.map(Facts));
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
