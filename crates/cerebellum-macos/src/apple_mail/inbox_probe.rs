//! Reading events for the attended speed measurement of Mail's inbox. Nothing
//! here changes a mail, an account or a setting. The only event that isn't a
//! reading asks Mail to quit, so that a run can compare ids across a restart.
//!
//! Each call sends one event and reports what came back and how long it took.
//! What the numbers mean is up to the program that asked.

use std::time::{Duration, Instant};

use super::{direct, wire, EventWindow, MailError, MailProcess};
use crate::apple_events::native::{code, Code, Desc, INTEGER, OBJECT};

const INBOX: Code = code(b"inmb");
const MESSAGE: Code = code(b"mssg");
const NAME: Code = code(b"pnam");
const BACKGROUND: Code = code(b"bthc");
const RECEIVED: Code = code(b"rdrc");
const LONG_DATE: Code = code(b"ldt ");
const LIST: Code = code(b"list");
const GREATER: Code = code(b">   ");
const EQUAL: Code = code(b"=   ");
const CONTAINS: Code = code(b"cont");
const MESSAGE_ID: Code = code(b"meid");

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
pub enum RecipientField {
    To,
    Cc,
    /// Every recipient, whatever its field.
    Any,
}

/// How a filter asks whether an address is among the recipients of a mail.
/// Recipients are objects of their own with an `address`, and Mail's dictionary
/// doesn't say which tests Mail can apply to them, so there are several ways.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressTest {
    /// The addresses of all recipients contain the address.
    AllContain,
    /// The same, with the address in a list. AppleScript sends a value in a
    /// list when it asks whether one list contains another.
    AllContainList,
    /// The addresses of all recipients equal the address.
    AllEqual,
    /// They equal the list of only this address.
    AllEqualList,
    /// The address of the first recipient equals it. This can't find a mail
    /// that names somebody else first.
    FirstEquals,
    /// The recipients with this address, a filter inside the filter, are not
    /// an empty list.
    AnyWithAddress,
}

/// One condition on a mail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailTest<'a> {
    /// Seconds since 1904 in local time, as in [`Mails::ReceivedAfter`].
    ReceivedAfter(i64),
    MessageId(&'a str),
    Recipient(RecipientField, AddressTest, &'a str),
}

/// What a filter over the inbox names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter<'a> {
    Mails(MailTest<'a>),
    /// Mails that pass both tests, joined in one condition.
    Both(MailTest<'a>, MailTest<'a>),
    /// Mails that pass the first test, and of these the ones that pass the
    /// second.
    Chained(MailTest<'a>, MailTest<'a>),
    /// Recipients instead of mails: those with this address, of every mail or
    /// of every mail received after a date.
    Recipients(RecipientField, &'a str, Option<i64>),
}

/// What to say about the objects that a filter names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterAnswer {
    Id,
    Address,
    /// The objects themselves. A recipient then comes with the mail it is in.
    Object,
    Count,
    /// The number of `item`, the word AppleScript uses when a script counts
    /// what a filter names. Mail may need it or may refuse it.
    CountItems,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Question<'a> {
    AppName,
    BackgroundActivities,
    EveryAccount(AccountField),
    Account(&'a str, AccountField),
    InboxCount,
    Inbox(Mails, MailField),
    Filtered(Filter<'a>, FilterAnswer),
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

#[repr(C)]
#[derive(Default)]
struct MachTimebase {
    numer: u32,
    denom: u32,
}

extern "C" {
    fn mach_timebase_info(info: *mut MachTimebase) -> i32;
}

impl MailProcess {
    /// The processor time Mail has used since it started.
    pub fn processor_time(&self) -> Option<Duration> {
        // SAFETY: all fields are integers, for which zero is a valid value.
        let mut usage: libc::rusage_info_v0 = unsafe { std::mem::zeroed() };
        // SAFETY: the buffer is a live rusage_info_v0, which this flavor writes.
        let status = unsafe {
            libc::proc_pid_rusage(
                self.process.pid(),
                libc::RUSAGE_INFO_V0,
                std::ptr::from_mut(&mut usage).cast(),
            )
        };
        let mut timebase = MachTimebase::default();
        // SAFETY: the timebase is live and has the layout of the C struct.
        if status != 0 || unsafe { mach_timebase_info(&mut timebase) } != 0 || timebase.denom == 0 {
            return None;
        }
        // The kernel reports ticks, which are longer than a nanosecond on Apple silicon.
        let ticks = u128::from(usage.ri_user_time) + u128::from(usage.ri_system_time);
        let nanos = ticks * u128::from(timebase.numer) / u128::from(timebase.denom);
        u64::try_from(nanos).ok().map(Duration::from_nanos)
    }

    pub fn ask(&self, question: Question<'_>, timeout: Duration) -> Answer {
        let event = question_event(self.process.pid(), question);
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
        self.timed(
            Desc::event(self.process.pid(), code(b"aevt"), code(b"quit")),
            timeout,
        )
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
    Desc::data(INTEGER, &value.to_ne_bytes())
}

/// The object that a filter is looking at.
fn examined() -> Result<Desc, i32> {
    Desc::data(code(b"exmn"), &[])
}

/// Every element of `container` that passes `test`.
fn every_where(class: Code, container: Desc, test: Desc) -> Result<Desc, i32> {
    Desc::object(class, container, code(b"test"), test)
}

fn where_greater(property: Code, value: Desc) -> Result<Desc, i32> {
    let test = Desc::comparison(GREATER, wire::property(examined()?, property)?, value)?;
    every_where(MESSAGE, inbox()?, test)
}

fn date(seconds: i64) -> Result<Desc, i32> {
    Desc::data(LONG_DATE, &seconds.to_ne_bytes())
}

impl RecipientField {
    fn class(self) -> Code {
        match self {
            Self::To => wire::TO,
            Self::Cc => wire::CC,
            Self::Any => wire::RECIPIENT,
        }
    }
}

/// The test of a recipient for its address.
fn has_address(address: &str) -> Result<Desc, i32> {
    let examined = wire::property(examined()?, wire::ADDRESS)?;
    Desc::comparison(EQUAL, examined, Desc::text(address)?)
}

fn recipient_test(field: RecipientField, how: AddressTest, address: &str) -> Result<Desc, i32> {
    let class = field.class();
    let all = || wire::property(wire::all(examined()?, class)?, wire::ADDRESS);
    let text = || Desc::text(address);
    let list = || Desc::list(&[text()?]);
    match how {
        AddressTest::AllContain => Desc::comparison(CONTAINS, all()?, text()?),
        AddressTest::AllContainList => Desc::comparison(CONTAINS, all()?, list()?),
        AddressTest::AllEqual => Desc::comparison(EQUAL, all()?, text()?),
        AddressTest::AllEqualList => Desc::comparison(EQUAL, all()?, list()?),
        AddressTest::FirstEquals => {
            let first = Desc::object(class, examined()?, code(b"indx"), integer(1)?)?;
            let address = wire::property(first, wire::ADDRESS)?;
            Desc::comparison(EQUAL, address, text()?)
        }
        AddressTest::AnyWithAddress => {
            let found = every_where(class, examined()?, has_address(address)?)?;
            let none = Desc::comparison(EQUAL, found, Desc::list(&[])?)?;
            Desc::logical(code(b"NOT "), &[none])
        }
    }
}

fn mail_test(test: MailTest<'_>) -> Result<Desc, i32> {
    let property = |property| wire::property(examined()?, property);
    match test {
        MailTest::ReceivedAfter(seconds) => {
            Desc::comparison(GREATER, property(RECEIVED)?, date(seconds)?)
        }
        MailTest::MessageId(id) => Desc::comparison(EQUAL, property(MESSAGE_ID)?, Desc::text(id)?),
        MailTest::Recipient(field, how, address) => recipient_test(field, how, address),
    }
}

fn filtered(filter: Filter<'_>) -> Result<Desc, i32> {
    match filter {
        Filter::Mails(test) => every_where(MESSAGE, inbox()?, mail_test(test)?),
        Filter::Both(first, second) => {
            let tests = [mail_test(first)?, mail_test(second)?];
            let both = Desc::logical(code(b"AND "), &tests)?;
            every_where(MESSAGE, inbox()?, both)
        }
        Filter::Chained(first, second) => {
            every_where(MESSAGE, filtered(Filter::Mails(first))?, mail_test(second)?)
        }
        Filter::Recipients(field, address, received_after) => {
            let mails = match received_after {
                Some(date) => filtered(Filter::Mails(MailTest::ReceivedAfter(date)))?,
                None => mails(Mails::Every)?,
            };
            every_where(field.class(), mails, has_address(address)?)
        }
    }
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
        Mails::ReceivedAfter(date) => where_greater(RECEIVED, self::date(date)?),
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
                MailField::MessageId => (mails, MESSAGE_ID),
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
        Question::Filtered(filter, answer) => {
            let named = filtered(filter)?;
            match answer {
                FilterAnswer::Id => wire::read(pid, wire::property(named, wire::ID)?),
                FilterAnswer::Address => wire::read(pid, wire::property(named, wire::ADDRESS)?),
                FilterAnswer::Object => wire::read(pid, named),
                FilterAnswer::Count => wire::count_named(pid, named, None),
                FilterAnswer::CountItems => wire::count_named(pid, named, Some(code(b"cobj"))),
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
    } else if let Some(entries) = value.keyed_entries() {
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
