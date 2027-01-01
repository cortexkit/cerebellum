//! The few things Mail itself is asked. Everything else is worked out from the
//! answers on this side, so it is tested on every system without Mail.
//!
//! Only two kinds of question have a cost that is known before they are asked:
//! the numbers or the dates of every mail in one inbox, and one fact of one
//! mail by its number. Mail's own filters (`whose`), ranges of positions and
//! searches for a Message-ID cost more the more they match. One such search
//! took over 60 seconds, and Mail answered nothing to the person meanwhile. So
//! they have no question here.

use std::time::{Duration, Instant};

use super::super::State;
use crate::email_rules::mail_threads::Threads;

/// An account's inbox, as Mail itself lists it.
///
/// Mail names it only by its place among all of them: a mailbox's name can be
/// translated or used twice. A place can belong to another account when the
/// person changes the accounts, so whoever used one checks afterwards that
/// Mail still lists the same account there.
#[derive(Clone, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct Inbox {
    /// Mail's id of the account.
    pub account: String,
    /// Counted from 1.
    pub place: u32,
}

/// One fact of one mail.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Fact {
    MessageId,
    Junk,
    ToAddresses,
    CcAddresses,
    Sender,
    Subject,
    /// Bytes of the whole mail.
    Size,
    /// The mail as it was sent. Mail gives each byte as the character with the
    /// same number.
    Source,
    /// The text as Mail shows it.
    Content,
    Headers,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Value {
    Flag(bool),
    Number(i64),
    /// None if the mail has no such text.
    Text(Option<String>),
    /// None for an entry without this text, such as a recipient without a name.
    Texts(Vec<Option<String>>),
}

/// Why an event has no answer. It never holds anything Mail said.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventError {
    NotRunning,
    /// Another process is Mail now, or none.
    Restarted,
    /// No answer within the event's own time limit.
    TimedOut,
    /// Mail has no such inbox or mail any more. A mail that was only moved out
    /// of the inbox can still be found.
    Gone,
    /// Mail couldn't tell, or its answer has another form.
    Unreadable,
    /// macOS didn't deliver the event or refused it.
    Os(i32),
}

#[cfg(any(
    any(test, ability_fixtures),
    mail_source_reviewed,
    all(feature = "desk-probe", target_os = "macos")
))]
pub(crate) struct AccountReadError {
    pub error: EventError,
    /// Time charged by the native inventory read before reporting a deadline.
    pub charged: Duration,
}

/// Each question sends one event and waits for its answer at most `limit`. None
/// starts Mail, changes anything in it or makes macOS ask the person whether
/// this program may control it.
pub(crate) trait RawMail: Send + Sync + 'static {
    /// One run of Mail.
    type Process: Copy + Eq + Send + Sync;

    /// Sends no event.
    fn process(&self, deadline: Instant) -> Result<Self::Process, EventError>;
    /// Of exactly this run of Mail, or None if it can't be read. Sends no event.
    fn worker_threads(&self, mail: Self::Process, deadline: Instant) -> Option<Threads>;
    /// An answer doesn't say that the mail is still in this inbox.
    fn fact(
        &self,
        mail: Self::Process,
        inbox: &Inbox,
        number: u64,
        fact: Fact,
        limit: Duration,
    ) -> Result<Value, EventError>;
    /// Passive permission for exactly this process. It may stall.
    #[cfg(any(
        any(test, ability_fixtures),
        mail_source_reviewed,
        all(feature = "desk-probe", target_os = "macos")
    ))]
    fn assigned_permission(&self, mail: Self::Process) -> State;
    /// Lets a scripted source charge time to the scan's estimate without sleeping.
    /// Actual event timeouts and the worker deadline always use the real clock.
    #[cfg(any(test, ability_fixtures))]
    fn scan_now(&self) -> Instant {
        Instant::now()
    }
    #[cfg(any(
        any(test, ability_fixtures),
        mail_source_reviewed,
        all(feature = "desk-probe", target_os = "macos")
    ))]
    fn assigned_accounts(
        &self,
        mail: Self::Process,
        deadline: Instant,
    ) -> Result<Vec<super::super::assigned::accounts::Account>, AccountReadError>;
    /// Preserve missing entries, including trailing ones, for the pair of list reads.
    #[cfg(any(
        any(test, ability_fixtures),
        mail_source_reviewed,
        all(feature = "desk-probe", target_os = "macos")
    ))]
    fn assigned_inboxes(
        &self,
        mail: Self::Process,
        limit: Duration,
    ) -> Result<Vec<Option<String>>, EventError>;
    #[cfg(any(
        any(test, ability_fixtures),
        mail_source_reviewed,
        all(feature = "desk-probe", target_os = "macos")
    ))]
    fn assigned_numbers(
        &self,
        mail: Self::Process,
        inbox: &Inbox,
        limit: Duration,
    ) -> Result<Vec<u64>, EventError>;
    #[cfg(any(
        any(test, ability_fixtures),
        mail_source_reviewed,
        all(feature = "desk-probe", target_os = "macos")
    ))]
    fn assigned_dates(
        &self,
        mail: Self::Process,
        inbox: &Inbox,
        limit: Duration,
    ) -> Result<Vec<Option<i64>>, EventError>;
}
