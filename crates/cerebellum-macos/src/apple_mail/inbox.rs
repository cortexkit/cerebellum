//! Events about received mail. Those that read change nothing in Mail and don't
//! make macOS ask for the permission to control it. The reply to a mail is only
//! built here; `MailProcess::reply` sends it.

use std::time::{Duration, Instant};

use super::{direct, wire, EventWindow, MailError, MailProcess};
use crate::apple_events::native::{self, code, Code, Desc, PermissionError, DIRECT, INTEGER};

const ATTACHMENT: Code = code(b"attc");
const READ: Code = code(b"isrd");
const SIZE: Code = code(b"msze");
const SOURCE: Code = code(b"raso");
const WAS_REPLIED_TO: Code = code(b"isrp");
/// The name of the server that an account gets its mail from.
pub(super) const SERVER_NAME: Code = code(b"host");
/// Mail's setting for the original below a reply.
const QUOTES_ORIGINAL: Code = code(b"inom");
const REPLY: (Code, Code) = (code(b"emal"), code(b"rpms"));
const REPLY_WINDOW: Code = code(b"ropw");
const REPLY_TO_ALL: Code = code(b"rpal");
/// More than any text that is asked for. A longer one can't be read.
pub(super) const MAX_TEXT_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceivedField {
    MessageId,
    Junk,
    ToAddresses,
    ToNames,
    CcAddresses,
    CcNames,
    Sender,
    Subject,
    Read,
    AttachmentNames,
    Size,
    Source,
    Content,
    Headers,
    /// Whether Mail knows of an answer to it.
    WasRepliedTo,
}

/// A text is None where Mail answers with a missing value.
pub enum ReceivedValue {
    Flag(bool),
    Number(i64),
    Text(Option<String>),
    Texts(Vec<Option<String>>),
}

impl MailProcess {
    /// macOS's status for sending this Mail events: 0 for allowed, -1743 for
    /// refused, -1744 for never asked and -600 if this Mail is gone. This never
    /// makes macOS ask.
    pub fn permission(&self) -> Result<i32, MailError> {
        self.permission_with(false)
    }

    /// The same, but if macOS never asked, it asks the person now, and this
    /// waits for the answer.
    pub fn ask_permission(&self) -> Result<i32, MailError> {
        self.permission_with(true)
    }

    fn permission_with(&self, may_ask: bool) -> Result<i32, MailError> {
        native::permission(self.process.pid(), may_ask).map_err(|error| match error {
            PermissionError::Closed => MailError::EventsClosed,
            PermissionError::Address => MailError::BuildFailed,
        })
    }

    /// The id of the account of each inbox, in Mail's order.
    pub fn inbox_accounts(&self, limit: Duration) -> Result<Vec<Option<String>>, MailError> {
        let reply = self.read_received(accounts_event(self.process.pid()), limit)?;
        texts(&reply).ok_or(MailError::BadReply)
    }

    /// Mail's number of every mail in the inbox at `place`, counted from 1.
    pub fn inbox_numbers(&self, place: i32, limit: Duration) -> Result<Vec<i32>, MailError> {
        gone_is_empty(self.inbox_numbers_strict(place, limit))
    }

    /// When each of these mails was received, in seconds since 1970.
    pub fn inbox_dates(&self, place: i32, limit: Duration) -> Result<Vec<Option<i64>>, MailError> {
        gone_is_empty(self.inbox_dates_strict(place, limit))
    }

    /// Like [`Self::inbox_numbers`], but a missing object is not an empty list.
    pub fn inbox_numbers_strict(&self, place: i32, limit: Duration) -> Result<Vec<i32>, MailError> {
        self.every(place, wire::ID, limit, Desc::as_i32)
    }

    /// Like [`Self::inbox_dates`], but a missing object is not an empty list.
    pub fn inbox_dates_strict(
        &self,
        place: i32,
        limit: Duration,
    ) -> Result<Vec<Option<i64>>, MailError> {
        self.every(place, wire::RECEIVED, limit, |date| {
            let second = date.as_unix_second();
            (second.is_some() || date.is_missing()).then_some(second)
        })
    }

    fn every<T>(
        &self,
        place: i32,
        property: Code,
        limit: Duration,
        read: impl Fn(&Desc) -> Option<T>,
    ) -> Result<Vec<T>, MailError> {
        inbox_items(
            self.read_received(every_event(self.process.pid(), place, property), limit),
            read,
        )
    }

    /// One fact of one mail. Mail also answers when the mail isn't in the inbox
    /// at `place` any more.
    pub fn received(
        &self,
        place: i32,
        number: i32,
        field: ReceivedField,
        limit: Duration,
    ) -> Result<ReceivedValue, MailError> {
        let event = received_event(self.process.pid(), place, number, field);
        let reply = self.read_received(event, limit)?;
        value(&reply, field).ok_or(MailError::BadReply)
    }

    /// The server name in the settings of the account with this id.
    pub fn account_server(
        &self,
        account: &str,
        limit: Duration,
    ) -> Result<Option<String>, MailError> {
        let reply = self.read_received(server_event(self.process.pid(), account), limit)?;
        text(&reply).ok_or(MailError::BadReply)
    }

    /// Whether Mail puts the original below a reply. It is a setting of the
    /// person's and holds for every reply.
    pub fn quotes_original(&self, limit: Duration) -> Result<bool, MailError> {
        let reply = self.read_received(quotes_event(self.process.pid()), limit)?;
        reply.as_bool().ok_or(MailError::BadReply)
    }

    fn read_received(&self, event: Result<Desc, i32>, limit: Duration) -> Result<Desc, MailError> {
        let mut window = EventWindow::new(Instant::now() + limit, limit);
        let quiet = self.never_asking();
        let reply = quiet.exchange(&mut window, limit, false, event, || Ok(|| Ok(())))?;
        direct(&reply)
    }
}

fn inbox_items<T>(
    reply: Result<Desc, MailError>,
    read: impl Fn(&Desc) -> Option<T>,
) -> Result<Vec<T>, MailError> {
    reply?
        .items()
        .and_then(|items| items.map(|item| read(&item?)).collect())
        .ok_or(MailError::BadReply)
}

fn gone_is_empty<T>(reply: Result<Vec<T>, MailError>) -> Result<Vec<T>, MailError> {
    // Keep the older reads' interpretation of a missing object for their callers.
    match reply {
        Err(MailError::ObjectGone) => Ok(Vec::new()),
        reply => reply,
    }
}

fn unified() -> Result<Desc, i32> {
    wire::property(wire::root()?, wire::INBOX)
}

fn inbox(place: i32) -> Result<Desc, i32> {
    let place = Desc::data(INTEGER, &place.to_ne_bytes())?;
    Desc::object(wire::MAILBOX, unified()?, code(b"indx"), place)
}

pub(super) fn accounts_event(pid: i32) -> Result<Desc, i32> {
    let inboxes = wire::all(unified()?, wire::MAILBOX)?;
    let accounts = wire::property(inboxes, wire::ACCOUNT)?;
    wire::read(pid, wire::property(accounts, wire::ID)?)
}

pub(super) fn every_event(pid: i32, place: i32, property: Code) -> Result<Desc, i32> {
    let mails = wire::all(inbox(place)?, wire::MESSAGE)?;
    wire::read(pid, wire::property(mails, property)?)
}

pub(super) fn server_event(pid: i32, account: &str) -> Result<Desc, i32> {
    wire::read(pid, wire::property(wire::account(account)?, SERVER_NAME)?)
}

pub(super) fn quotes_event(pid: i32) -> Result<Desc, i32> {
    wire::read(pid, wire::property(wire::root()?, QUOTES_ORIGINAL)?)
}

/// The mail is looked for in the unified inbox: its number is unique in Mail,
/// while an account's place can change.
pub(super) fn reply_event(pid: i32, original: i32) -> Result<Desc, i32> {
    let number = Desc::data(INTEGER, &original.to_ne_bytes())?;
    let mail = Desc::object(wire::MESSAGE, unified()?, wire::ID, number)?;
    let (class, event) = REPLY;
    let mut reply = Desc::event(pid, class, event)?;
    reply.put(DIRECT, &mail)?;
    reply.put(REPLY_WINDOW, &Desc::boolean(false)?)?;
    reply.put(REPLY_TO_ALL, &Desc::boolean(false)?)?;
    Ok(reply)
}

pub(super) fn received_event(
    pid: i32,
    place: i32,
    number: i32,
    field: ReceivedField,
) -> Result<Desc, i32> {
    use ReceivedField::*;

    let number = Desc::data(INTEGER, &number.to_ne_bytes())?;
    let mail = Desc::object(wire::MESSAGE, inbox(place)?, wire::ID, number)?;
    let (subject, property) = match field {
        MessageId => (mail, wire::MESSAGE_ID),
        Junk => (mail, wire::JUNK),
        ToAddresses => (wire::all(mail, wire::TO)?, wire::ADDRESS),
        ToNames => (wire::all(mail, wire::TO)?, wire::NAME),
        CcAddresses => (wire::all(mail, wire::CC)?, wire::ADDRESS),
        CcNames => (wire::all(mail, wire::CC)?, wire::NAME),
        Sender => (mail, wire::SENDER),
        Subject => (mail, wire::SUBJECT),
        Read => (mail, READ),
        AttachmentNames => (wire::all(mail, ATTACHMENT)?, wire::NAME),
        Size => (mail, SIZE),
        Source => (mail, SOURCE),
        Content => (mail, wire::CONTENT),
        Headers => (mail, wire::HEADERS),
        WasRepliedTo => (mail, WAS_REPLIED_TO),
    };
    let subject = wire::property(subject, property)?;
    // Without the asked-for type, Mail may answer with styled text.
    if field == Content {
        wire::read_text(pid, subject)
    } else {
        wire::read(pid, subject)
    }
}

pub(super) fn value(reply: &Desc, field: ReceivedField) -> Option<ReceivedValue> {
    use ReceivedField::*;

    Some(match field {
        Junk | Read | WasRepliedTo => ReceivedValue::Flag(reply.as_bool()?),
        Size => ReceivedValue::Number(reply.as_i32()?.into()),
        MessageId | Sender | Subject | Source | Content | Headers => {
            ReceivedValue::Text(text(reply)?)
        }
        ToAddresses | ToNames | CcAddresses | CcNames | AttachmentNames => {
            ReceivedValue::Texts(texts(reply)?)
        }
    })
}

fn text(value: &Desc) -> Option<Option<String>> {
    if value.is_missing() {
        return Some(None);
    }
    value.text_within(MAX_TEXT_BYTES).map(Some)
}

fn texts(list: &Desc) -> Option<Vec<Option<String>>> {
    list.items()?.map(|item| text(&item?)).collect()
}

#[cfg(test)]
mod tests;
