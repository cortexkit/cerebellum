//! Events for the measurement of how Mail sends a reply and how a text gets into
//! a message. They run only on a test Mac against a made-up account. The program
//! that asks has checked that both are so, and it checks again before each
//! `send_outgoing`.
//!
//! Each call sends one event and reports what came back and how long it took.
//! What the answers mean is up to the program that asked.

use std::time::{Duration, Instant};

use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFString, CFType};
use objc2_core_graphics::{CGWindowListCopyWindowInfo, CGWindowListOption};

use super::inbox_probe::{mails, raw_value, Mails, RawValue};
use super::{wire, MailError, MailProcess, OutgoingMessage};
use crate::apple_events::native::{
    code, Code, Desc, Ticks, DIRECT, ENUM, INTEGER, NOT_FOUND, TYPE,
};

const MESSAGE: Code = code(b"mssg");
const NAME: Code = code(b"pnam");
const HEADER: Code = code(b"mhdr");
const WINDOW: Code = code(b"cwin");
const DELIVERY: Code = code(b"dact");
const CORE: Code = code(b"core");
const MAIL: Code = code(b"emal");

/// A property of an outgoing mail server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerField {
    Host,
    Port,
}

impl ServerField {
    fn code(self) -> Code {
        match self {
            Self::Host => code(b"host"),
            Self::Port => code(b"port"),
        }
    }
}

/// A setting of Mail that can change what a reply looks like, or its version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    Version,
    PrimaryEmail,
    QuoteOriginal,
    IncludeAllOfOriginal,
    SameReplyFormat,
    DefaultFormat,
    SelectedSignature,
    AlwaysCcMyself,
    AlwaysBccMyself,
}

impl Setting {
    fn code(self) -> Code {
        code(match self {
            Self::Version => b"vers",
            Self::PrimaryEmail => b"ueml",
            Self::QuoteOriginal => b"inom",
            Self::IncludeAllOfOriginal => b"iaoo",
            Self::SameReplyFormat => b"risf",
            Self::DefaultFormat => b"demf",
            Self::SelectedSignature => b"sesi",
            Self::AlwaysCcMyself => b"accm",
            Self::AlwaysBccMyself => b"abcm",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowField {
    Id,
    Title,
    Visible,
}

/// A property of an outgoing message, or the addresses of its recipients.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutgoingField {
    Id,
    Sender,
    Subject,
    Content,
    Visible,
    To,
    Cc,
    Bcc,
    /// The name of the message's signature.
    Signature,
    /// All properties at once, as a record.
    Everything,
}

/// A property of a mail in the inbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OriginalField {
    WasRepliedTo,
    ReplyTo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mailbox {
    Sent,
    Outbox,
}

impl Mailbox {
    fn object(self) -> Result<Desc, i32> {
        let mailbox = match self {
            Self::Sent => b"stmb",
            Self::Outbox => b"oumb",
        };
        wire::property(wire::root()?, code(mailbox))
    }
}

/// A part of rich text that Mail's dictionary lets a program make, set and
/// count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextElement {
    Paragraph,
    Word,
    Character,
}

impl TextElement {
    fn code(self) -> Code {
        code(match self {
            Self::Paragraph => b"cpar",
            Self::Word => b"cwor",
            Self::Character => b"cha ",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Beginning,
    End,
}

/// Mail's two formats for new messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageFormat {
    Plain,
    Rich,
}

/// A question that changes nothing. Outgoing messages, mails and accounts are
/// named by their ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading<'a> {
    DeliveryServer(&'a str, ServerField),
    EveryDeliveryServer(ServerField),
    Setting(Setting),
    Frontmost,
    EveryWindow(WindowField),
    EveryOutgoingId,
    /// The names of all signatures in the person's list.
    EverySignature,
    Outgoing(i32, OutgoingField),
    HeaderCount(i32),
    Original(i32, OriginalField),
    MailCount(Mailbox),
    MessageIds(Mailbox),
    Subjects(Mailbox),
}

/// Everything the measurement does to Mail, except sending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change<'a> {
    /// Reply to the sender of a mail in the inbox.
    Reply {
        original: i32,
        window: bool,
    },
    /// A new hidden outgoing message.
    Make,
    /// A new outgoing message that gets its subject and text while it is made.
    MakeWith {
        subject: &'a str,
        content: &'a str,
        visible: bool,
    },
    /// Open a `mailto:` link with the command of Mail's own dictionary.
    MailTo(&'a str),
    /// Open a link with the event that macOS sends for a clicked link.
    OpenLink(&'a str),
    Sender(i32, &'a str),
    Subject(i32, &'a str),
    Content(i32, &'a str),
    /// Make an element with this text inside a message's content.
    Insert(i32, TextElement, Place, &'a str),
    /// Set the first of these elements of a message's content.
    SetFirst(i32, TextElement, &'a str),
    /// Set all of these elements of a message's content.
    SetEvery(i32, TextElement, &'a str),
    /// Set the address of the first To recipient.
    FirstTo(i32, &'a str),
    RemoveEveryTo(i32),
    AddTo(i32, &'a str),
    /// Make a header element with this name and value.
    AddHeader(i32, &'a str, &'a str),
    /// Close an outgoing message and ask Mail not to save it. Mail on macOS 27
    /// keeps it as a draft all the same.
    Close(i32),
    /// Close one of Mail's windows without saving.
    CloseWindow(i32),
    /// Save an outgoing message as a draft.
    Save(i32),
    EmptyOutbox,
    /// Mail's setting for the format of new messages.
    DefaultFormat(MessageFormat),
    /// Which signature Mail gives a new message: the name of one, or `none`,
    /// `randomly` or `sequentially`.
    SelectedSignature(&'a str),
    /// A new signature in the list, with this name and text.
    MakeSignature(&'a str, &'a str),
    /// Delete the first signature with this name.
    DeleteSignature(&'a str),
}

/// Why an event gave no value, with the text Mail put into its reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub error: MailError,
    pub text: Option<String>,
}

pub struct Reaction {
    /// Time in the event itself. Building it and copying the reply don't count.
    pub elapsed: Duration,
    /// `None` when Mail replied without an error and without a value.
    pub result: Result<Option<RawValue>, Failure>,
}

/// One window of Mail on the screen, as the window server lists it. It covers
/// panels and warnings that Mail doesn't list as its windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenWindow {
    pub id: u32,
    pub layer: i32,
    pub width: u32,
    pub height: u32,
    pub transparent: bool,
}

impl OutgoingMessage {
    /// The id Mail gave this message. This asks Mail nothing.
    pub fn id_for_probe(&self) -> i32 {
        self.id
    }
}

impl MailProcess {
    pub fn read(&self, reading: Reading<'_>, timeout: Duration) -> Reaction {
        self.react(reading_event(self.process.pid(), reading), timeout)
    }

    pub fn change(&self, change: Change<'_>, timeout: Duration) -> Reaction {
        self.react(change_event(self.process.pid(), change), timeout)
    }

    /// Mail's `send` command. Mail hands the message to the network.
    pub fn send_outgoing(&self, id: i32, timeout: Duration) -> Reaction {
        self.react(wire::command(self.process.pid(), id, wire::SEND), timeout)
    }

    fn react(&self, event: Result<Desc, i32>, timeout: Duration) -> Reaction {
        let mut elapsed = Duration::ZERO;
        let exchange = || {
            let event = event.map_err(|_| MailError::BuildFailed)?;
            self.process.same_process()?;
            let ticks = Ticks::within(timeout).ok_or(MailError::Expired)?;
            let started = Instant::now();
            let reply = event.send(ticks, self.may_ask, || Ok(()));
            elapsed = started.elapsed();
            reply
        };
        let result = match exchange() {
            Ok(reply) => reply_value(&reply),
            Err(error) => Err(Failure { error, text: None }),
        };
        Reaction { elapsed, result }
    }

    /// Whether AppKit reports Mail as the active application.
    pub fn active(&self) -> Option<bool> {
        crate::application_is_active_for_probe(u32::try_from(self.process.pid()).ok()?)
    }

    /// Whether the topmost normal window on the screen belongs to Mail.
    pub fn owns_top_window(&self) -> Option<bool> {
        crate::frontmost_process_id().map(|pid| pid == self.process.pid())
    }

    /// Mail's windows on the screen in every layer, front to back. This sends no
    /// event, and reads no title or image, so it needs no permission.
    pub fn screen_windows(&self) -> Option<Vec<ScreenWindow>> {
        objc2::rc::autoreleasepool(|_| {
            let windows = CGWindowListCopyWindowInfo(CGWindowListOption::OptionOnScreenOnly, 0)?;
            // SAFETY: the window list is documented as an array of dictionaries
            // keyed by strings; the cast only names that type for reading.
            let windows: &CFArray<CFDictionary<CFString, CFType>> =
                unsafe { windows.cast_unchecked() };
            let mut found = Vec::new();
            for index in 0..windows.len() {
                let window = windows.get(index)?;
                if number(&window, "kCGWindowOwnerPID") != Some(f64::from(self.process.pid())) {
                    continue;
                }
                let bounds = window
                    .get(&CFString::from_static_str("kCGWindowBounds"))?
                    .downcast::<CFDictionary>()
                    .ok()?;
                // SAFETY: window bounds are documented as a dictionary with the
                // string keys X, Y, Width and Height.
                let bounds: &CFDictionary<CFString, CFType> = unsafe { bounds.cast_unchecked() };
                found.push(ScreenWindow {
                    id: number(&window, "kCGWindowNumber")? as u32,
                    layer: number(&window, "kCGWindowLayer")? as i32,
                    width: number(bounds, "Width")? as u32,
                    height: number(bounds, "Height")? as u32,
                    transparent: number(&window, "kCGWindowAlpha").is_some_and(|a| a <= 0.0),
                });
            }
            Some(found)
        })
    }
}

fn number(fields: &CFDictionary<CFString, CFType>, key: &'static str) -> Option<f64> {
    fields
        .get(&CFString::from_static_str(key))?
        .downcast::<CFNumber>()
        .ok()?
        .as_f64()
}

pub(super) fn reply_value(reply: &Desc) -> Result<Option<RawValue>, Failure> {
    if let Err(error) = wire::reply_status(reply) {
        let text = reply
            .get(code(b"errs"))
            .ok()
            .and_then(|text| text.as_text());
        return Err(Failure { error, text });
    }
    match reply.get(DIRECT) {
        Ok(value) => Ok(Some(raw_value(&value))),
        Err(NOT_FOUND) => Ok(None),
        Err(_) => Err(Failure {
            error: MailError::BadReply,
            text: None,
        }),
    }
}

pub(super) fn reading_event(pid: i32, reading: Reading<'_>) -> Result<Desc, i32> {
    let mails_in = |mailbox: Mailbox| wire::all(mailbox.object()?, MESSAGE);
    let property = match reading {
        Reading::DeliveryServer(account, field) => {
            let server = wire::property(wire::account(account)?, DELIVERY)?;
            wire::property(server, field.code())
        }
        Reading::EveryDeliveryServer(field) => {
            wire::property(wire::all(wire::root()?, DELIVERY)?, field.code())
        }
        Reading::Setting(setting) => wire::property(wire::root()?, setting.code()),
        Reading::Frontmost => wire::property(wire::root()?, code(b"pisf")),
        Reading::EveryWindow(field) => {
            let field = match field {
                WindowField::Id => wire::ID,
                WindowField::Title => NAME,
                WindowField::Visible => code(b"pvis"),
            };
            wire::property(wire::all(wire::root()?, WINDOW)?, field)
        }
        Reading::EveryOutgoingId => {
            wire::property(wire::all(wire::root()?, wire::OUTGOING)?, wire::ID)
        }
        Reading::EverySignature => wire::property(wire::all(wire::root()?, wire::SIGNATURE)?, NAME),
        Reading::Outgoing(id, field) => {
            let message = wire::message(id)?;
            match field {
                OutgoingField::Id => wire::property(message, wire::ID),
                OutgoingField::Sender => wire::property(message, wire::SENDER),
                OutgoingField::Subject => wire::property(message, wire::SUBJECT),
                OutgoingField::Content => {
                    // Without the asked-for type, Mail may answer with styled text.
                    let content = wire::property(message, wire::CONTENT)?;
                    return wire::read_text(pid, content);
                }
                OutgoingField::Visible => wire::property(message, code(b"pvis")),
                OutgoingField::To => wire::property(wire::all(message, wire::TO)?, wire::ADDRESS),
                OutgoingField::Cc => wire::property(wire::all(message, wire::CC)?, wire::ADDRESS),
                OutgoingField::Bcc => wire::property(wire::all(message, wire::BCC)?, wire::ADDRESS),
                OutgoingField::Signature => {
                    wire::property(wire::property(message, wire::MESSAGE_SIGNATURE)?, NAME)
                }
                OutgoingField::Everything => wire::property(message, code(b"pALL")),
            }
        }
        Reading::HeaderCount(id) => return wire::count(pid, wire::message(id)?, HEADER),
        Reading::Original(id, field) => {
            let field = match field {
                OriginalField::WasRepliedTo => b"isrp",
                OriginalField::ReplyTo => b"rpto",
            };
            wire::property(mails(Mails::Id(id))?, code(field))
        }
        Reading::MailCount(mailbox) => return wire::count(pid, mailbox.object()?, MESSAGE),
        Reading::MessageIds(mailbox) => wire::property(mails_in(mailbox)?, code(b"meid")),
        Reading::Subjects(mailbox) => wire::property(mails_in(mailbox)?, wire::SUBJECT),
    };
    wire::read(pid, property?)
}

fn command(pid: i32, class: Code, event: Code, subject: Desc) -> Result<Desc, i32> {
    let mut command = Desc::event(pid, class, event)?;
    command.put(DIRECT, &subject)?;
    Ok(command)
}

fn add_header(pid: i32, id: i32, name: &str, content: &str) -> Result<Desc, i32> {
    let mut properties = Desc::record()?;
    properties.put(NAME, &Desc::text(name)?)?;
    properties.put(wire::CONTENT, &Desc::text(content)?)?;
    let headers = wire::all(wire::message(id)?, HEADER)?;
    let mut make = make_inside(pid, HEADER, headers, Place::End)?;
    make.put(code(b"prdt"), &properties)?;
    Ok(make)
}

/// `make new CLASS at beginning of CONTAINER`, or at its end.
fn make_inside(pid: i32, class: Code, container: Desc, place: Place) -> Result<Desc, i32> {
    let position = code(match place {
        Place::Beginning => b"bgng",
        Place::End => b"end ",
    });
    let mut insertion = Desc::record()?;
    insertion.put(code(b"kobj"), &container)?;
    insertion.put(code(b"kpos"), &Desc::tagged(ENUM, position)?)?;
    let mut make = Desc::event(pid, CORE, code(b"crel"))?;
    make.put(code(b"kocl"), &Desc::tagged(TYPE, class)?)?;
    make.put(code(b"insh"), &insertion.coerce(code(b"insl"))?)?;
    Ok(make)
}

fn set(pid: i32, target: Desc, value: &Desc) -> Result<Desc, i32> {
    let mut set = command(pid, CORE, code(b"setd"), target)?;
    set.put(code(b"data"), value)?;
    Ok(set)
}

fn close(pid: i32, target: Desc) -> Result<Desc, i32> {
    let mut close = command(pid, CORE, code(b"clos"), target)?;
    close.put(code(b"savo"), &Desc::tagged(ENUM, code(b"no  "))?)?;
    Ok(close)
}

fn content(id: i32) -> Result<Desc, i32> {
    wire::property(wire::message(id)?, wire::CONTENT)
}

fn integer(value: i32) -> Result<Desc, i32> {
    Desc::data(INTEGER, &value.to_ne_bytes())
}

pub(super) fn change_event(pid: i32, change: Change<'_>) -> Result<Desc, i32> {
    match change {
        Change::Reply { original, window } => {
            let mut reply = command(pid, MAIL, code(b"rpms"), mails(Mails::Id(original))?)?;
            reply.put(code(b"ropw"), &Desc::boolean(window)?)?;
            reply.put(code(b"rpal"), &Desc::boolean(false)?)?;
            Ok(reply)
        }
        Change::Make => wire::make(pid),
        Change::MakeWith {
            subject,
            content,
            visible,
        } => {
            let mut properties = Desc::record()?;
            properties.put(wire::SUBJECT, &Desc::text(subject)?)?;
            properties.put(wire::CONTENT, &Desc::text(content)?)?;
            properties.put(code(b"pvis"), &Desc::boolean(visible)?)?;
            let mut make = Desc::event(pid, CORE, code(b"crel"))?;
            make.put(code(b"kocl"), &Desc::tagged(TYPE, wire::OUTGOING)?)?;
            make.put(code(b"prdt"), &properties)?;
            Ok(make)
        }
        Change::MailTo(link) => command(pid, MAIL, code(b"emto"), Desc::text(link)?),
        Change::OpenLink(link) => command(pid, code(b"GURL"), code(b"GURL"), Desc::text(link)?),
        Change::Sender(id, sender) => wire::set_text(pid, id, wire::SENDER, sender),
        Change::Subject(id, subject) => wire::set_text(pid, id, wire::SUBJECT, subject),
        Change::Content(id, content) => wire::set_text(pid, id, wire::CONTENT, content),
        Change::Insert(id, element, place, text) => {
            let mut make = make_inside(pid, element.code(), content(id)?, place)?;
            make.put(code(b"data"), &Desc::text(text)?)?;
            Ok(make)
        }
        Change::SetFirst(id, element, text) => {
            let first = Desc::object(element.code(), content(id)?, code(b"indx"), integer(1)?)?;
            set(pid, first, &Desc::text(text)?)
        }
        Change::SetEvery(id, element, text) => {
            let every = wire::all(content(id)?, element.code())?;
            set(pid, every, &Desc::text(text)?)
        }
        Change::FirstTo(id, address) => {
            let message = wire::message(id)?;
            let first = Desc::object(wire::TO, message, code(b"indx"), integer(1)?)?;
            let address_of_first = wire::property(first, wire::ADDRESS)?;
            set(pid, address_of_first, &Desc::text(address)?)
        }
        Change::RemoveEveryTo(id) => {
            let every = wire::all(wire::message(id)?, wire::TO)?;
            command(pid, wire::DELETE.0, wire::DELETE.1, every)
        }
        Change::AddTo(id, address) => wire::add_to(pid, id, address),
        Change::AddHeader(id, name, content) => add_header(pid, id, name, content),
        Change::Close(id) => close(pid, wire::message(id)?),
        Change::CloseWindow(id) => close(
            pid,
            Desc::object(WINDOW, wire::root()?, wire::ID, integer(id)?)?,
        ),
        Change::Save(id) => wire::command(pid, id, wire::SAVE),
        Change::DefaultFormat(format) => {
            let format = code(match format {
                MessageFormat::Plain => b"dmpt",
                MessageFormat::Rich => b"dmrt",
            });
            let setting = wire::property(wire::root()?, Setting::DefaultFormat.code())?;
            set(pid, setting, &Desc::tagged(ENUM, format)?)
        }
        Change::SelectedSignature(name) => {
            let setting = wire::property(wire::root()?, Setting::SelectedSignature.code())?;
            set(pid, setting, &Desc::text(name)?)
        }
        Change::MakeSignature(name, text) => wire::make_signature(pid, name, text),
        Change::DeleteSignature(name) => wire::delete_signature(pid, name),
        Change::EmptyOutbox => {
            let every = wire::all(Mailbox::Outbox.object()?, MESSAGE)?;
            command(pid, wire::DELETE.0, wire::DELETE.1, every)
        }
    }
}
