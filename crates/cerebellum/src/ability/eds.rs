//! Host-neutral EDS reads. The native D-Bus adapter supplies a request-local bus.

#![cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]

#[cfg(target_os = "linux")]
mod native;

use std::{cell::RefCell, collections::BTreeSet, sync::Arc};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use cerebellum_ability::{
    events::parse_occurrence_id,
    filter::TaggedItem,
    ical::{Calendar, Listing, ParseError},
    ids::validate_id,
    items::{Contact, Container, Group, GroupKind},
    time::SourceTimeZone,
    vcard, BoundScope, Item, Token, ValidatedArgs,
};

use super::{
    serving::{self, ReadAccess, ReadRequest, SourceRead, SourceRecord},
    Availability, Refusal, StatusSource,
};
use crate::terminal_arbiter::TerminalArbiter;

// EDS build config names Calendar8 and AddressBook10; packaged EDS service
// definitions (Fedora/Azure Linux evolution-data-server.spec) name Sources5.
// Accept only these interface generations, not an arbitrary version suffix.
pub(super) const ACCEPTED_BUS_NAMES: [&str; 3] = [
    "org.gnome.evolution.dataserver.Sources5",
    "org.gnome.evolution.dataserver.Calendar8",
    "org.gnome.evolution.dataserver.AddressBook10",
];
const BUS_PREFIXES: [&str; 3] = [
    "org.gnome.evolution.dataserver.Sources",
    "org.gnome.evolution.dataserver.Calendar",
    "org.gnome.evolution.dataserver.AddressBook",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Kind {
    Calendar,
    TaskList,
    AddressBook,
}

impl Kind {
    fn for_token(token: Token) -> Result<Self, Refusal> {
        match token {
            Token::Calendar => Ok(Self::Calendar),
            Token::Reminders => Ok(Self::TaskList),
            Token::Contacts => Ok(Self::AddressBook),
            _ => Err(Refusal::SourceFailed),
        }
    }
}

#[derive(Clone)]
pub(super) struct Source {
    pub uid: String,
    pub kind: Kind,
    pub label: String,
    pub account: Option<String>,
}

/// No activation operation is exposed. The native implementation must set
/// NO_AUTO_START on every EDS call, even after its owner check succeeds.
pub(super) trait BusFactory: Send + Sync + 'static {
    fn connect(&self) -> Result<Box<dyn Bus>, Refusal>;
    fn connect_for_call(
        &self,
        _gate: Option<Arc<TerminalArbiter>>,
    ) -> Result<Box<dyn Bus>, Refusal> {
        self.connect()
    }
}

pub(super) trait Bus {
    /// ListNames/GetNameOwner evidence only, never ListActivatableNames.
    fn owned_names(&self) -> Result<Vec<String>, Refusal>;
    fn system_iana_zone(&self) -> Option<String>;
    fn sources(&mut self) -> Result<Vec<Source>, Refusal>;
    fn open_client(&mut self, source: &Source) -> Result<Box<dyn Client>, Refusal>;
}

/// A client is attached to exactly one EDS source. Its identity comes from that
/// attachment, not from the request scope or from a scope-wide multi-source view.
pub(super) trait Client {
    fn source_uid(&self) -> &str;
    /// Each string is one object as EDS returned it: a vCard, or a calendar
    /// component with or without a VCALENDAR around it. All together they hold
    /// complete UID series, masters and detached overrides.
    fn objects(&mut self) -> Result<Vec<String>, Refusal>;
    fn object(&mut self, uid: &str) -> Result<Option<String>, Refusal>;
    /// The VTIMEZONE definition that a calendar's objects refer to as `id`.
    fn time_zone(&mut self, id: &str) -> Result<Option<String>, Refusal>;
}

pub(super) struct EdsSource {
    factory: Option<Arc<dyn BusFactory>>,
}

impl EdsSource {
    pub(super) fn production() -> Self {
        #[cfg(target_os = "linux")]
        let factory = Some(Arc::new(native::Factory) as Arc<dyn BusFactory>);
        #[cfg(not(target_os = "linux"))]
        let factory = None;
        Self::new(factory)
    }

    pub(super) fn new(factory: Option<Arc<dyn BusFactory>>) -> Self {
        Self { factory }
    }

    fn open(&self, gate: Option<Arc<TerminalArbiter>>) -> Result<Access, Refusal> {
        let bus = self
            .factory
            .as_ref()
            .ok_or(Refusal::Unavailable("data_service_missing"))?
            .connect_for_call(gate.clone())?;
        Ok(Access {
            bus: RefCell::new(bus),
            gate,
        })
    }
}

impl StatusSource for EdsSource {
    fn status(&self, tokens: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()> {
        match self.open(None) {
            Ok(access) => access.status(tokens),
            Err(Refusal::Unavailable(reason)) => Ok(tokens
                .iter()
                .map(|&t| (t, Availability::unavailable(reason)))
                .collect()),
            Err(_) => Err(()),
        }
    }

    fn request(&self, request: ReadRequest) -> serving::ReadResult {
        let gate = request.gate.clone();
        if gate.gate.stopped() {
            return Ok(None);
        }
        let result = self
            .open(Some(gate.clone()))
            .and_then(|access| serving::read_inner(&access, request));
        if gate.gate.stopped() {
            Ok(None)
        } else {
            result
        }
    }
}

struct Access {
    bus: RefCell<Box<dyn Bus>>,
    gate: Option<Arc<TerminalArbiter>>,
}

impl Access {
    fn check(&self) -> Result<(), Refusal> {
        if self.gate.as_ref().is_some_and(|g| g.gate.stopped()) {
            Err(Refusal::SourceFailed)
        } else {
            Ok(())
        }
    }

    fn sources(&self, token: Token) -> Result<Vec<Source>, Refusal> {
        self.check()?;
        let kind = Kind::for_token(token)?;
        Ok(self
            .bus
            .borrow_mut()
            .sources()?
            .into_iter()
            .filter(|s| s.kind == kind && validate_id("source", &s.uid).is_ok())
            .collect())
    }
}

fn availability(names: &[String], token: Token) -> Availability {
    let factory = if token == Token::Contacts { 2 } else { 1 };
    let required = [0, factory];
    // A missing required owner wins over an unsupported version of the other
    // service: no call to an unowned service is allowed to activate it.
    if required
        .iter()
        .any(|&i| !names.iter().any(|n| n.starts_with(BUS_PREFIXES[i])))
    {
        return Availability::unavailable("data_service_missing");
    }
    if required
        .iter()
        .any(|&i| !names.iter().any(|n| n == ACCEPTED_BUS_NAMES[i]))
    {
        return Availability::unavailable("format_unrecognized");
    }
    Availability {
        unavailable_reason: None,
    }
}

impl ReadAccess for Access {
    fn status(&self, tokens: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()> {
        self.check().map_err(|_| ())?;
        let names = self.bus.borrow().owned_names().map_err(|_| ())?;
        Ok(tokens
            .iter()
            .map(|&t| (t, availability(&names, t)))
            .collect())
    }

    fn choices(&self, token: Token) -> Result<Vec<serving::ScopeChoice>, Refusal> {
        Ok(self
            .sources(token)?
            .into_iter()
            .map(|s| serving::ScopeChoice {
                id: s.uid,
                label: s.label,
                account: s.account,
                kind: (token == Token::Contacts).then_some(GroupKind::Account),
                detail: None,
            })
            .collect())
    }

    fn read(
        &self,
        token: Token,
        op: &str,
        args: &ValidatedArgs,
        scope: &BoundScope,
    ) -> Result<SourceRead, Refusal> {
        let sources = self.sources(token)?;
        let mut read = SourceRead {
            containers: sources.iter().map(|s| s.uid.clone()).collect(),
            time_zone: None,
            records: vec![],
            omitted: 0,
        };
        if !scope.ids().is_subset(&read.containers) {
            return Err(Refusal::ScopeStale);
        }
        if matches!(op, "calendars.list" | "lists.list" | "groups.list") {
            read.records = sources
                .into_iter()
                .map(|s| {
                    record(if token == Token::Contacts {
                        Item::Group(Group {
                            id: s.uid,
                            title: Some(s.label),
                            kind: GroupKind::Account,
                            ..Default::default()
                        })
                    } else {
                        Item::Container(Container {
                            id: s.uid,
                            title: Some(s.label),
                            ..Default::default()
                        })
                    })
                })
                .collect();
            return Ok(read);
        }
        if token != Token::Contacts {
            self.check()?;
            read.time_zone = self.bus.borrow().system_iana_zone();
            SourceTimeZone::from_iana_name(read.time_zone.as_deref())
                .map_err(|_| Refusal::SourceFailed)?;
        }
        let get = op.ends_with(".get");
        let target = if get {
            decode_id(args.as_json()["id"].as_str().ok_or(Refusal::ArgsInvalid)?)
        } else {
            None
        };
        if get && target.is_none() {
            return Ok(read);
        }
        let (mut readable, mut unreadable) = (0, None);
        for source in sources.iter().filter(|s| scope.ids().contains(&s.uid)) {
            if get && target.as_ref().is_some_and(|(s, _)| s != &source.uid) {
                continue;
            }
            self.check()?;
            let mut client = self.bus.borrow_mut().open_client(source)?;
            let actual_source = client.source_uid().to_owned();
            // Filter before parsing so neither a refusal nor an omission count
            // can expose a malformed object from an unbound source.
            if !scope.ids().contains(&actual_source) {
                continue;
            }
            self.check()?;
            let objects: Vec<_> = if let Some((_, local)) = &target {
                let uid = if token == Token::Calendar {
                    parse_occurrence_id(local)
                        .map(|(uid, _)| uid)
                        .unwrap_or_else(|_| local.clone())
                } else {
                    local.clone()
                };
                client.object(&uid)?.into_iter().collect()
            } else {
                client.objects()?
            };
            if token != Token::Contacts {
                let calendar = read_calendar(client.as_mut(), &objects, read.time_zone.as_deref())?;
                if let Some((_, local)) = &target {
                    read.records
                        .extend(project_one(token, &actual_source, &calendar, local)?);
                    continue;
                }
                let listing = project_all(token, args, &actual_source, &calendar)?;
                read.records.extend(listing.items);
                read.omitted += listing.omitted;
                readable += listing.read;
                unreadable = unreadable.or(listing.error);
                continue;
            }
            for text in objects {
                // Each EDS object should contain exactly one vCard. A get
                // must fail if that one card cannot be read.
                let Some([mut contact]): Option<[Contact; 1]> = vcard::parse(&text)
                    .ok()
                    .and_then(|cards| cards.try_into().ok())
                else {
                    if get {
                        return Err(Refusal::SourceFailed);
                    }
                    read.omitted += 1;
                    continue;
                };
                contact.id = encode_id(&actual_source, &contact.id)?;
                contact.groups = vec![actual_source.clone()];
                read.records.push(record(Item::Contact(contact)));
            }
        }
        // An empty list would say that nothing is planned. Refuse instead when
        // some event or task may belong in it and none at all could be read.
        if let (0, 1.., Some(error)) = (readable, read.omitted, unreadable) {
            return Err(refused(token, error));
        }
        Ok(read)
    }
}

fn record(item: Item) -> SourceRecord {
    SourceRecord {
        tagged: TaggedItem::from_item(item),
        reminder_due: None,
    }
}

fn read_calendar(
    client: &mut dyn Client,
    objects: &[String],
    computer_zone: Option<&str>,
) -> Result<Calendar, Refusal> {
    let mut calendar = Calendar::new(computer_zone).map_err(|_| Refusal::SourceFailed)?;
    for text in objects {
        calendar.add(text);
    }
    for id in calendar.missing_time_zones() {
        if let Some(text) = client.time_zone(&id)? {
            calendar.add_time_zone(&id, &text);
        }
    }
    Ok(calendar)
}

fn refused(token: Token, error: ParseError) -> Refusal {
    match error {
        ParseError::Unsupported if token == Token::Calendar => Refusal::RecurrenceUnsupported,
        ParseError::Unsupported
        | ParseError::Syntax
        | ParseError::SourceTimeZone
        | ParseError::IdTooLong => Refusal::SourceFailed,
    }
}

/// A get names one object, so any reading error is that object's own.
fn project_one(
    token: Token,
    source: &str,
    calendar: &Calendar,
    id: &str,
) -> Result<Vec<SourceRecord>, Refusal> {
    let items: Vec<Item> = if token == Token::Calendar {
        calendar
            .event(source, id)
            .map(|event| event.into_iter().map(Item::Event).collect())
    } else {
        calendar
            .list_reminders(source, true)
            .complete()
            .map(|reminders| reminders.into_iter().map(Item::Reminder).collect())
    }
    .map_err(|error| refused(token, error))?;
    items
        .into_iter()
        .map(|item| identified(source, item))
        .collect()
}

fn project_all(
    token: Token,
    args: &ValidatedArgs,
    source: &str,
    calendar: &Calendar,
) -> Result<Listing<SourceRecord>, Refusal> {
    fn wrap<T>(listing: Listing<T>, item: fn(T) -> Item) -> Listing<Item> {
        Listing {
            items: listing.items.into_iter().map(item).collect(),
            omitted: listing.omitted,
            read: listing.read,
            error: listing.error,
        }
    }
    let listing = if token == Token::Calendar {
        let bound = |key: &str| args.as_json()[key].as_i64().ok_or(Refusal::ArgsInvalid);
        calendar
            .list_events(source, bound("from_ms")?, bound("to_ms")?)
            .map(|events| wrap(events, Item::Event))
            .map_err(|error| refused(token, error))?
    } else {
        wrap(
            calendar.list_reminders(source, args.include_completed()),
            Item::Reminder,
        )
    };
    let mut records = Vec::new();
    // An id that doesn't fit can't be given out, so its object counts as
    // unreadable: once, however many occurrences it has in the window.
    let mut too_long = BTreeSet::new();
    for item in listing.items {
        let uid =
            parse_occurrence_id(item.id()).map_or_else(|_| item.id().to_owned(), |(uid, _)| uid);
        match identified(source, item) {
            Ok(record) => records.push(record),
            Err(_) => {
                too_long.insert(uid);
            }
        }
    }
    Ok(Listing {
        items: records,
        omitted: listing.omitted + too_long.len(),
        read: listing.read - too_long.len(),
        error: listing
            .error
            .or((!too_long.is_empty()).then_some(ParseError::IdTooLong)),
    })
}

fn identified(source: &str, mut item: Item) -> Result<SourceRecord, Refusal> {
    let encoded = encode_id(source, item.id())?;
    match &mut item {
        Item::Event(event) => event.id = encoded,
        Item::Reminder(reminder) => reminder.id = encoded,
        _ => return Err(Refusal::SourceFailed),
    }
    Ok(record(item))
}

/// Include the actual source UID because EDS object UIDs need not be unique
/// across sources. The local event id retains the iCalendar occurrence's identity.
pub(super) fn encode_id(source: &str, local: &str) -> Result<String, Refusal> {
    validate_id("source", source).map_err(|_| Refusal::SourceFailed)?;
    validate_id("id", local).map_err(|_| Refusal::SourceFailed)?;
    let id = format!(
        "eds1.{}.{}",
        URL_SAFE_NO_PAD.encode(source),
        URL_SAFE_NO_PAD.encode(local)
    );
    validate_id("id", &id).map_err(|_| Refusal::SourceFailed)?;
    Ok(id)
}

fn decode_id(id: &str) -> Option<(String, String)> {
    let (source, local) = id.strip_prefix("eds1.")?.split_once('.')?;
    let source = String::from_utf8(URL_SAFE_NO_PAD.decode(source).ok()?).ok()?;
    let local = String::from_utf8(URL_SAFE_NO_PAD.decode(local).ok()?).ok()?;
    (encode_id(&source, &local).ok()?.as_str() == id).then_some((source, local))
}
