//! Read-only Mail source and blocking worker for the one-address ability.

// Every other build compiles this for its tests.
#![cfg_attr(
    not(all(target_os = "macos", mail_address_reviewed)),
    allow(
        dead_code,
        reason = "only a macOS build with the review key starts a worker"
    )
)]

pub(crate) mod apple;
#[cfg(any(
    test,
    mail_source_reviewed,
    all(feature = "desk-probe", target_os = "macos")
))]
mod assigned;
#[cfg(any(test, mail_source_reviewed))]
mod assigned_fields;
#[cfg(any(test, mail_source_reviewed))]
mod assigned_notice;
#[cfg(any(test, mail_source_reviewed))]
mod assigned_rules;
#[cfg(any(test, mail_source_reviewed))]
pub(crate) mod assigned_tool;
#[cfg(any(test, mail_source_reviewed))]
mod batches;
pub(crate) mod cursor;
#[cfg(any(all(feature = "desk-probe", target_os = "macos"), test))]
pub mod desk;
mod id;
mod list;
mod notice;
mod notice_cursor;
pub(crate) mod page;
pub(crate) mod permission;
pub(crate) mod reads;
#[cfg(any(test, mail_source_reviewed))]
pub(crate) mod source;
pub(crate) mod tool;
pub(crate) mod visible;
mod worker;

#[cfg(any(test, app_commands_test_support))]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "integration tests use only a part of it")
)]
pub(crate) mod fake;
#[cfg(test)]
mod list_tests;
#[cfg(test)]
mod notice_tests;
#[cfg(test)]
mod reads_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod visible_tests;

use std::time::Instant;

use cerebellum_ability::{
    items::{Address, BodyState},
    package::mail_address_texts as texts,
};
use serde_json::{json, Value};

use page::{Page, PageQuery, Position};
#[cfg(mail_source_reviewed)]
pub(crate) use source::progress::{FORMAT as SOURCE_FORMAT, TREE as SOURCE_TREE};
use visible::ReadError;
#[cfg(all(test, mail_address_reviewed))]
pub(crate) use worker::never_quotes_mail;
pub(crate) use worker::MailWorker;

use crate::email_rules::mail_threads::RESTART_NEEDED;

pub(crate) const ASSIGNED_READ: &str = "mail.read/v1";

/// Last UTC millisecond that both the notice reader and the message reader accept.
#[cfg(any(test, mail_source_reviewed))]
const LAST_MAIL_MS: u64 = 253_402_300_799_999;
/// Mail needs about 2.5 seconds for the facts of this many mails.
pub(crate) const PAGE_SIZE: usize = 25;
/// In practice a call mostly runs out of time first.
pub(crate) const SCAN_LIMIT: usize = 1_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum State {
    Ready,
    NotRunning,
    Refused,
    NotAskedYet,
    Unknown,
}

impl State {
    pub(crate) fn problem(self) -> Option<Unavailable> {
        match self {
            Self::Ready | Self::Unknown => None,
            Self::NotRunning => Some(Unavailable::NotRunning),
            Self::Refused | Self::NotAskedYet => Some(Unavailable::NotPermitted),
        }
    }
}

/// A whole question failed. A missing or unreadable item isn't a source error.
/// No error can carry text supplied by Mail.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SourceError {
    NotRunning,
    Deadline,
    Restarted,
    /// Mail answers no program any more until it is restarted.
    RestartNeeded,
    OsStatus(i32),
    Internal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Unavailable {
    NotRunning,
    NotPermitted,
    Timeout,
}

pub(crate) const MAIL_UNAVAILABLE: &str = "mail_unavailable";

impl Unavailable {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::NotRunning => "not_running",
            Self::NotPermitted => "not_permitted",
            Self::Timeout => "timeout",
        }
    }

    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::NotRunning => texts::NOT_RUNNING,
            Self::NotPermitted => texts::NOT_PERMITTED,
            Self::Timeout => texts::TIMEOUT,
        }
    }
}

impl SourceError {
    /// What the Fonso is told, or None for an error on this side and for a Mail
    /// that has to be restarted, which has an outcome of its own.
    pub(crate) fn unavailable(self) -> Option<Unavailable> {
        match self {
            Self::NotRunning => Some(Unavailable::NotRunning),
            Self::OsStatus(-1743 | -1744) => Some(Unavailable::NotPermitted),
            Self::Deadline | Self::Restarted | Self::OsStatus(-1712) => Some(Unavailable::Timeout),
            Self::RestartNeeded | Self::OsStatus(_) | Self::Internal => None,
        }
    }

    pub(crate) fn reply(self) -> Value {
        if self == Self::RestartNeeded {
            return json!({"outcome": RESTART_NEEDED, "message": texts::NO_MORE_ANSWERS});
        }
        match self.unavailable() {
            Some(unavailable) => json!({
                "outcome": MAIL_UNAVAILABLE,
                "reason": unavailable.reason(),
                "message": unavailable.message(),
            }),
            None => json!({"outcome": "internal_error"}),
        }
    }
}

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct MailKey {
    pub account: String,
    pub number: u64,
    pub received_second: i64,
    /// None means Mail reported no Message-ID, not that reading it failed.
    pub message_id: Option<String>,
}

/// What became of one mail that a page had listed.
#[derive(Clone)]
pub(crate) enum Found<T> {
    Mail(T),
    /// It left the inbox, or the Fonso may not see it any more.
    Gone,
    /// The inbox still lists it, but Mail can't tell something that is needed, or
    /// didn't answer in time about it.
    Unreadable,
}

#[cfg(test)]
impl<T> Found<T> {
    pub(crate) fn mail(self) -> Option<T> {
        match self {
            Self::Mail(mail) => Some(mail),
            Self::Gone | Self::Unreadable => None,
        }
    }
}

/// Facts from the account's inbox, with the complete parsed recipient lists.
/// If any required fact can't be read, the source must not make one up.
#[derive(Clone)]
pub(crate) struct InboxMail {
    pub key: MailKey,
    pub junk: bool,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
}

impl InboxMail {
    pub(crate) fn position(&self) -> Position {
        Position::new(&self.key)
    }
}

#[derive(Clone)]
pub(crate) struct Details {
    /// Current inbox and eligibility facts from the same mail as the details.
    pub mail: InboxMail,
    pub from: Option<Address>,
    pub subject: Option<String>,
    pub read: bool,
    pub attachments: usize,
}

#[derive(Clone)]
pub(crate) struct FullMail {
    pub details: Details,
    pub body: Option<String>,
    pub body_state: BodyState,
    /// Unnamed attachments are counted in Details but do not appear here.
    pub attachment_names: Vec<String>,
}

/// What a reply needs of the mail it answers. The text isn't read again.
#[derive(Clone)]
pub(crate) struct Original {
    /// Current inbox and eligibility facts.
    pub mail: InboxMail,
    /// The sender as Mail shows it.
    pub sender: Option<String>,
    pub subject: Option<String>,
    /// All headers as received. None if they can't be read.
    pub headers: Option<String>,
    /// Whether Mail knows of an answer. None if it doesn't say.
    pub replied_to: Option<bool>,
    /// The server name in the settings of the account that holds the mail.
    pub server: Option<String>,
    /// Whether Mail puts the original below a reply.
    pub quoted: bool,
}

pub(crate) enum Lookup {
    Number {
        account: String,
        number: u64,
        received_second: i64,
    },
    MessageId {
        account: String,
        message_id: String,
        received_second: i64,
    },
}

/// The blocking questions the worker can ask. None may launch Mail or
/// change read state, flags, selection, windows, or sync. Respect the deadline
/// across the entire question, including when it spans several accounts.
///
/// `address` is the one the Fonso may read mail for. A single mail is first asked
/// only for what [`visible::is_visible`] needs. A hidden mail counts as missing and
/// nothing else of it is read. It still costs more time than one that doesn't
/// exist, because Mail has to be asked who it is for, about 48 milliseconds for each.
/// Ids aren't signed, so a Fonso can make one up, and the second in which a mail was
/// received is enough for that: a made-up Message-ID is looked for among all mails of
/// that second, up to ten. Who measures the time can so tell how many mails, whoever
/// they are for, an inbox of the same account got in any second. This is a known
/// limit.
pub(crate) trait MailSource: Send + 'static {
    #[cfg(any(test, mail_source_reviewed))]
    fn assigned_read(
        &mut self,
        _query: source::tool::Question,
        _deadline: Instant,
    ) -> assigned::Result<source::tool::Reading> {
        Err(assigned::Failure::Inventory)
    }

    #[cfg(any(test, mail_source_reviewed))]
    fn source_piece(
        &mut self,
        _query: source::checks::Question,
        _deadline: Instant,
    ) -> assigned::Result<source::checks::Piece> {
        Err(assigned::Failure::Inventory)
    }

    #[cfg(any(test, mail_source_reviewed))]
    fn source_reread(
        &mut self,
        _query: source::checks::Reread,
        _deadline: Instant,
    ) -> assigned::Result<Vec<batches::Item>> {
        Err(assigned::Failure::Inventory)
    }

    #[cfg(any(test, mail_source_reviewed))]
    fn source_inventory(
        &mut self,
        _open: source::checks::Gate,
        _deadline: Instant,
    ) -> assigned::Result<assigned::accounts::Inventory> {
        Err(assigned::Failure::Inventory)
    }

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    fn assigned_picker(
        &mut self,
        loopback: assigned::accounts::Loopback,
        deadline: Instant,
    ) -> assigned::Result<assigned::accounts::Inventory>;

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    fn assigned_page(
        &mut self,
        scan: assigned::scan::Scan,
        loopback: assigned::accounts::Loopback,
        deadline: Instant,
    ) -> assigned::Result<assigned::scan::ScanPage>;

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    fn assigned_open(
        &mut self,
        open: assigned::open::Open,
        loopback: assigned::accounts::Loopback,
        deadline: Instant,
    ) -> assigned::open::OpenResult;

    #[cfg(test)]
    fn assigned_check(
        &mut self,
        check: assigned::Check,
        deadline: Instant,
    ) -> assigned::Result<usize>;

    /// Forgets everything it knows about Mail. Called after a question panicked,
    /// because that can have left anything half done.
    fn start_anew(&mut self);
    /// Observe only; never send an event or cause a macOS permission prompt.
    fn state(&mut self, deadline: Instant) -> Result<State, SourceError>;
    fn page(&mut self, query: PageQuery, deadline: Instant) -> Result<Page, SourceError>;
    /// One slot per requested key, in request order. With too little time for all
    /// of them, the answer ends early, but it always has the first slot. The caller
    /// checks the returned key and eligibility.
    fn details(
        &mut self,
        keys: &[MailKey],
        address: &str,
        deadline: Instant,
    ) -> Result<Vec<Found<Details>>, SourceError>;
    /// Search only the named account's inbox. A Message-ID lookup must find
    /// exactly one visible mail with both the requested Message-ID and received
    /// second.
    ///
    /// If it can't be found out whether the mail is visible, the error is
    /// [`ReadError::NotFound`] whatever the reason is: any other error would tell
    /// that the mail exists.
    fn one(
        &mut self,
        lookup: Lookup,
        address: &str,
        deadline: Instant,
    ) -> Result<Option<FullMail>, ReadError>;
    /// The same mail as `one` finds, with what a reply needs of it.
    fn original(
        &mut self,
        lookup: Lookup,
        address: &str,
        deadline: Instant,
    ) -> Result<Option<Original>, ReadError>;
}
