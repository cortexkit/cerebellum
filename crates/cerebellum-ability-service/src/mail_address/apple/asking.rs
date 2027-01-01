//! Sends the events of one question to Mail within the question's time.

use std::{
    cell::Cell,
    time::{Duration, Instant},
};

use super::{super::SourceError, raw::RawMail};

/// The most time for one event about everything in Mail or in one inbox. With 30,000
/// mails Mail took up to 0.84 seconds for one about the whole inbox, and about 16
/// milliseconds for any other. But right after it had loaded an inbox, it once took
/// 1.8 seconds for a small one.
const LIMIT: Duration = Duration::from_secs(5);
/// A single message read gets less time than a mailbox-wide question.
const MAIL_LIMIT: Duration = Duration::from_secs(2);
/// An event is only sent with at least this much time.
pub(super) const INBOX_LEAST: Duration = Duration::from_secs(2);
const MAIL_LEAST: Duration = Duration::from_millis(500);
/// Mail counts as not answering only if an event had this much time. With less,
/// the question was short of time, and that is no reason to leave Mail alone.
pub(super) const ENOUGH: Duration = Duration::from_secs(3);

/// One question to one running Mail.
pub(super) struct Asking<'a, R: RawMail> {
    pub raw: &'a R,
    pub mail: R::Process,
    pub deadline: Instant,
    /// How much time an event had that got no answer.
    pub unanswered: Cell<Option<Duration>>,
    /// The error that the caller only sees as a missing mail.
    pub hidden_error: Cell<Option<SourceError>>,
    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    pub open: Option<crate::mail_address::source::checks::Gate>,
}

impl<R: RawMail> Asking<'_, R> {
    pub(super) fn left(&self) -> Duration {
        #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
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

    pub(super) fn time_for_a_mail(&self) -> Result<Duration, SourceError> {
        Ok(self.time(MAIL_LEAST)?.min(MAIL_LIMIT))
    }
}
