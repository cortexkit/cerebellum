//! Read-only Mail source and blocking worker for the one-address ability.

// Every other build compiles this for its tests.
#![cfg_attr(
    not(all(target_os = "macos", mail_address_reviewed)),
    allow(
        dead_code,
        reason = "only a macOS build with the review key starts a worker"
    )
)]

mod apple;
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
pub(crate) mod tool;
pub(crate) mod visible;
mod worker;

#[cfg(any(test, app_commands_test_support))]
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
pub(crate) use worker::MailWorker;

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
    OsStatus(i32),
    Internal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Unavailable {
    NotRunning,
    NotPermitted,
    Timeout,
}

impl Unavailable {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::NotRunning => "not_running",
            Self::NotPermitted => "not_permitted",
            Self::Timeout => "timeout",
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::NotRunning => texts::NOT_RUNNING,
            Self::NotPermitted => texts::NOT_PERMITTED,
            Self::Timeout => texts::TIMEOUT,
        }
    }
}

impl SourceError {
    pub(crate) fn reply(self) -> Value {
        let unavailable = match self {
            Self::NotRunning => Unavailable::NotRunning,
            Self::OsStatus(-1743 | -1744) => Unavailable::NotPermitted,
            Self::Deadline | Self::Restarted | Self::OsStatus(-1712) => Unavailable::Timeout,
            Self::OsStatus(_) | Self::Internal => return json!({"outcome": "internal_error"}),
        };
        json!({
            "outcome": "mail_unavailable",
            "reason": unavailable.reason(),
            "message": unavailable.message(),
        })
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

/// Facts from the account's inbox, with the complete parsed recipient lists.
/// If any required fact can't be read, the source must omit the item instead.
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

pub(crate) enum Lookup {
    Number {
        account: String,
        number: u64,
    },
    MessageId {
        account: String,
        message_id: String,
        received_second: i64,
    },
}

/// The four blocking questions the worker can ask. None may launch Mail or
/// change read state, flags, selection, windows, or sync. Respect the deadline
/// across the entire question, including when it spans several accounts.
pub(crate) trait MailSource: Send + 'static {
    /// Observe only; never send an event or cause a macOS permission prompt.
    fn state(&mut self, deadline: Instant) -> Result<State, SourceError>;
    fn page(&mut self, query: PageQuery, deadline: Instant) -> Result<Page, SourceError>;
    /// One slot per requested key, in request order; None for a gone or
    /// unreadable item. The caller checks the returned key and eligibility.
    fn details(
        &mut self,
        keys: &[MailKey],
        deadline: Instant,
    ) -> Result<Vec<Option<Details>>, SourceError>;
    /// Search only the named account's inbox. A Message-ID lookup must find
    /// exactly one mail with both the requested Message-ID and received second.
    fn one(&mut self, lookup: Lookup, deadline: Instant) -> Result<Option<FullMail>, SourceError>;
}
