//! Reading events for the attended speed measurement of Mail's inbox. Nothing
//! here changes a mail, an account or a setting. The only event that isn't a
//! reading asks Mail to quit, so that a run can compare ids across a restart.
//!
//! Each call sends one event and reports what came back and how long it took.
//! What the numbers mean is up to the program that asked.

use std::time::{Duration, Instant};

use super::native::{code, Code, Desc, OBJECT};
use super::{direct, wire, EventWindow, MailError, MailProcess};

const INBOX: Code = code(b"inmb");
const MESSAGE: Code = code(b"mssg");
const NAME: Code = code(b"pnam");
const BACKGROUND: Code = code(b"bthc");
const RECEIVED: Code = code(b"rdrc");
const LONG_DATE: Code = code(b"ldt ");
const LIST: Code = code(b"list");
const GREATER: Code = code(b">   ");

/// More than a mail with a large text needs. A longer value is reported empty.
const MAX_VALUE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountField {
    Id,
    Enabled,
    Addresses,
}

impl AccountField {
    fn code(self) -> Code {
        match self {
            Self::Id => wire::ID,
            Self::Enabled => wire::ENABLED,
            Self::Addresses => wire::ADDRESSES,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailField {
    Id,
    MessageId,
    Received,
    Junk,
    Deleted,
    /// Addresses of the To recipients, one list for each mail.
    To,
    Cc,
    Headers,
    /// The text of a mail without its formatting.
    Text,
}

/// Which mails of the inbox to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mails {
    /// Positions in Mail's own order, counted from 1, both included.
    Range(i32, i32),
    /// One position, named directly instead of as a range.
    Position(i32),
    Every,
    Id(i32),
    IdAbove(i32),
    /// Seconds since 1904 in local time, the unit in which Mail reports dates.
    ReceivedAfter(i64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Question<'a> {
    AppName,
    BackgroundActivities,
    EveryAccount(AccountField),
    Account(&'a str, AccountField),
    InboxCount,
    Inbox(Mails, MailField),
}

/// A value exactly as Mail sent it: its four-letter type with its bytes, or
/// with its items when it is a list. An object specifier has four items: the
/// class it wants, the form of its key, the key and the container. A record has
/// one item for each entry, with the key as its type and the value as its item.
pub struct RawValue {
    pub kind: [u8; 4],
    pub bytes: Vec<u8>,
    pub items: Vec<RawValue>,
}

pub struct Answer {
    /// Time in the event itself. Building it and copying the reply don't count.
    pub elapsed: Duration,
    pub reply_bytes: usize,
    pub result: Result<RawValue, MailError>,
}

impl MailProcess {
    pub fn ask(&self, question: Question<'_>, timeout: Duration) -> Answer {
        let event = question_event(self.pid, question);
        let (elapsed, reply) = self.timed(event, timeout);
        let value = reply.and_then(|reply| direct(&reply));
        Answer {
            elapsed,
            reply_bytes: value.as_ref().map_or(0, Desc::flattened_size),
            result: value.map(|value| raw_value(&value)),
        }
    }

    /// Ask Mail to quit, as its own menu does. The reply may be lost when Mail
    /// ends before it answers, so the caller checks whether the process is gone.
    pub fn ask_to_quit(&self, timeout: Duration) -> Result<(), MailError> {
        self.timed(Desc::event(self.pid, code(b"aevt"), code(b"quit")), timeout)
            .1
            .map(drop)
    }

    fn timed(
        &self,
        event: Result<Desc, i32>,
        timeout: Duration,
    ) -> (Duration, Result<Desc, MailError>) {
        // The spare second keeps the time spent before the send from
        // shortening the deadline of the event.
        let deadline = Instant::now() + timeout + Duration::from_secs(1);
        let mut window = EventWindow::new(deadline, timeout);
        let reply = self.exchange(&mut window, timeout, false, event, || Ok(|| Ok(())));
        (window.spent(), reply)
    }
}

fn inbox() -> Result<Desc, i32> {
    wire::property(wire::root()?, INBOX)
}

fn by_position(position: i32) -> Result<Desc, i32> {
    Desc::object(
        MESSAGE,
        Desc::data(code(b"ccnt"), &[])?,
        code(b"indx"),
        integer(position)?,
    )
}

fn integer(value: i32) -> Result<Desc, i32> {
    Desc::data(super::native::INTEGER, &value.to_ne_bytes())
}

fn where_greater(property: Code, value: Desc) -> Result<Desc, i32> {
    let examined = wire::property(Desc::data(code(b"exmn"), &[])?, property)?;
    let test = Desc::comparison(GREATER, examined, value)?;
    Desc::object(MESSAGE, inbox()?, code(b"test"), test)
}

pub(super) fn mails(selection: Mails) -> Result<Desc, i32> {
    match selection {
        Mails::Range(first, last) => {
            let range = Desc::range(by_position(first)?, by_position(last)?)?;
            Desc::object(MESSAGE, inbox()?, code(b"rang"), range)
        }
        Mails::Position(position) => {
            Desc::object(MESSAGE, inbox()?, code(b"indx"), integer(position)?)
        }
        Mails::Every => wire::all(inbox()?, MESSAGE),
        Mails::Id(id) => Desc::object(MESSAGE, inbox()?, wire::ID, integer(id)?),
        Mails::IdAbove(id) => where_greater(wire::ID, integer(id)?),
        Mails::ReceivedAfter(date) => {
            where_greater(RECEIVED, Desc::data(LONG_DATE, &date.to_ne_bytes())?)
        }
    }
}

pub(super) fn question_event(pid: i32, question: Question<'_>) -> Result<Desc, i32> {
    match question {
        Question::AppName => wire::read(pid, wire::property(wire::root()?, NAME)?),
        Question::BackgroundActivities => {
            wire::read(pid, wire::property(wire::root()?, BACKGROUND)?)
        }
        Question::EveryAccount(field) => {
            let accounts = wire::all(wire::root()?, wire::ACCOUNT)?;
            wire::read(pid, wire::property(accounts, field.code())?)
        }
        Question::Account(id, field) => {
            wire::read(pid, wire::property(wire::account(id)?, field.code())?)
        }
        Question::InboxCount => wire::count(pid, inbox()?, MESSAGE),
        Question::Inbox(selection, field) => {
            let mails = mails(selection)?;
            let (container, property) = match field {
                MailField::Id => (mails, wire::ID),
                MailField::MessageId => (mails, code(b"meid")),
                MailField::Received => (mails, RECEIVED),
                MailField::Junk => (mails, code(b"isjk")),
                MailField::Deleted => (mails, code(b"isdl")),
                MailField::Headers => (mails, code(b"alhe")),
                MailField::Text => (mails, wire::CONTENT),
                MailField::To => (wire::all(mails, wire::TO)?, wire::ADDRESS),
                MailField::Cc => (wire::all(mails, wire::CC)?, wire::ADDRESS),
            };
            let subject = wire::property(container, property)?;
            // Without the asked-for type, Mail may answer with styled text.
            if field == MailField::Text {
                wire::read_text(pid, subject)
            } else {
                wire::read(pid, subject)
            }
        }
    }
}

pub(super) fn raw_value(value: &Desc) -> RawValue {
    let kind = value.kind();
    let missing = || RawValue {
        kind: *b"null",
        bytes: Vec::new(),
        items: Vec::new(),
    };
    let (bytes, items) = if kind == OBJECT {
        let parts = [b"want", b"form", b"seld", b"from"].map(|part| {
            let part = value.get(code(part));
            part.as_ref().map_or_else(|_| missing(), raw_value)
        });
        (Vec::new(), parts.into())
    } else if let Some(entries) = value.entries() {
        let entry = |(key, value): &(Code, Desc)| RawValue {
            kind: key.to_be_bytes(),
            bytes: Vec::new(),
            items: vec![raw_value(value)],
        };
        (Vec::new(), entries.iter().map(entry).collect())
    } else if kind == LIST {
        let items = value.items().into_iter().flatten();
        let items = items
            .map(|item| item.as_ref().map_or_else(missing, raw_value))
            .collect();
        (Vec::new(), items)
    } else {
        (value.bytes(MAX_VALUE_BYTES).unwrap_or_default(), Vec::new())
    };
    RawValue {
        kind: kind.to_be_bytes(),
        bytes,
        items,
    }
}
