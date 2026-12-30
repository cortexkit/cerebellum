#![forbid(unsafe_code)]
#![cfg(target_os = "macos")]

//! EventKit and Contacts reads for the PIM helper. The dispatcher owns the
//! worker thread and bounds store reads, including the asynchronous Reminders fetch.

use std::{collections::BTreeMap, time::Instant};

use cerebellum_ability::{
    events::{occurrence_id, overlaps_window, parse_occurrence_id},
    filter::{scoped_get, TaggedItem},
    helper_server::{ErrorCode, PermissionStatus, Setup, Store, TokenStatus},
    items::{Contact, Container, Event, Group, GroupKind, Item, LabeledValue, Reminder},
    page::{build_page, ScopeChoice},
    schema::MAX_WINDOW_MS,
    time::{NaiveDate, ReminderDue, SourceTimeZone},
    validate_args, validate_scope, BoundScope, Token, ValidatedArgs,
};
use cerebellum_macos::{
    ability_store::{
        event_date_bounds, AccessCompletion, CalendarReading, ContactReading, ContainerReading,
        DueDateComponents, EventReading, GroupReading, LabeledValue as LabeledReading,
        ReminderReading,
    },
    system_time_zone_name,
};
use serde_json::Value;

use framework::{ContactsStore, EventStore};

#[cfg(all(
    organizer_changes_reviewed,
    any(feature = "desk-probe", feature = "test-support")
))]
mod desk;
mod framework;
#[cfg(organizer_changes_reviewed)]
mod inspect;
#[cfg(organizer_changes_reviewed)]
pub use inspect::readback;
#[cfg(organizer_changes_reviewed)]
mod revisions;
#[cfg(feature = "test-support")]
pub mod synthetic;

type Result<T> = std::result::Result<T, ErrorCode>;
const FAILED: ErrorCode = ErrorCode::AbilitySourceFailed;
const NOT_FOUND: ErrorCode = ErrorCode::AbilityItemNotFound;

#[derive(Default)]
struct Framework {
    events: Option<EventStore>,
    contacts: Option<ContactsStore>,
}

pub fn open_store() -> impl Store {
    let store = PimStore(Framework::default());
    // Tests of the shipped helper use this function too. A test that wants the
    // confined store asks for it with `World::open_desk_store`.
    #[cfg(all(
        organizer_changes_reviewed,
        feature = "desk-probe",
        not(feature = "test-support")
    ))]
    let store = desk::Confined::new(store);
    store
}

trait PimFramework: 'static {
    fn event_store(&mut self) -> &EventStore;
    fn contacts_store(&mut self) -> &impl ContactSource;
    fn authorization_status(&self, token: Token) -> Option<isize>;
    fn request_access(&mut self, token: Token) -> Result<AccessCompletion>;

    #[cfg(organizer_changes_reviewed)]
    fn inspect(
        &self,
        change: &cerebellum_ability::changes::Change,
        scope: &BoundScope,
    ) -> inspect::InspectResult<cerebellum_ability::helper_server::pim_changes::Inspection>;

    #[cfg(organizer_changes_reviewed)]
    fn apply(
        &self,
        change: &cerebellum_ability::changes::Change,
        scope: &BoundScope,
        args: &cerebellum_ability::helper_server::pim_changes::ApplyArgs,
        deadline: Instant,
    ) -> cerebellum_ability::helper_server::pim_changes::ApplyReply;
}

impl Framework {
    fn open_contacts(&mut self) -> &ContactsStore {
        self.contacts.get_or_insert_with(ContactsStore::open)
    }
}

impl PimFramework for Framework {
    fn event_store(&mut self) -> &EventStore {
        // EventKit answers from what a store has already read and learns of
        // changes only on a run loop, which this helper doesn't have. A new
        // store costs about 10 ms. It is kept until the next one because an
        // access request needs it until macOS has answered.
        self.events.insert(EventStore::open())
    }

    fn contacts_store(&mut self) -> &impl ContactSource {
        self.open_contacts()
    }

    #[cfg(organizer_changes_reviewed)]
    fn inspect(
        &self,
        change: &cerebellum_ability::changes::Change,
        scope: &BoundScope,
    ) -> inspect::InspectResult<cerebellum_ability::helper_server::pim_changes::Inspection> {
        inspect::open_and_inspect(change, scope)
    }

    #[cfg(organizer_changes_reviewed)]
    fn apply(
        &self,
        change: &cerebellum_ability::changes::Change,
        scope: &BoundScope,
        args: &cerebellum_ability::helper_server::pim_changes::ApplyArgs,
        deadline: Instant,
    ) -> cerebellum_ability::helper_server::pim_changes::ApplyReply {
        inspect::apply::open_and_apply(change, scope, args, deadline)
    }

    fn authorization_status(&self, token: Token) -> Option<isize> {
        Some(match token {
            Token::Calendar => EventStore::event_authorization_status(),
            Token::Reminders => EventStore::reminder_authorization_status(),
            Token::Contacts => ContactsStore::authorization_status(),
            _ => return None,
        })
    }

    fn request_access(&mut self, token: Token) -> Result<AccessCompletion> {
        match token {
            Token::Calendar => self.event_store().request_full_access_to_events(),
            Token::Reminders => self.event_store().request_full_access_to_reminders(),
            Token::Contacts => self.open_contacts().request_access(),
            _ => return Err(FAILED),
        }
        .map_err(|_| FAILED)
    }
}

struct PimStore<F>(F);

fn permission(framework: &impl PimFramework, token: Token) -> PermissionStatus {
    match (token, framework.authorization_status(token)) {
        (_, Some(0)) => PermissionStatus::Undecided,
        (_, Some(2)) => PermissionStatus::Denied,
        (_, Some(3)) => PermissionStatus::Granted,
        (Token::Calendar | Token::Reminders, Some(4)) => PermissionStatus::WriteOnly,
        _ => PermissionStatus::Restricted,
    }
}

impl<F: PimFramework> Store for PimStore<F> {
    #[cfg(organizer_changes_reviewed)]
    const SUPPORTS_CHANGES: bool = true;

    #[cfg(organizer_changes_reviewed)]
    fn inspect(
        &mut self,
        request: cerebellum_ability::helper_server::pim_changes::PimChangeRequest,
        _: Instant,
    ) -> cerebellum_ability::helper_server::pim_changes::InspectReply {
        inspect::request(&self.0, request)
    }

    #[cfg(organizer_changes_reviewed)]
    fn apply(
        &mut self,
        request: cerebellum_ability::helper_server::pim_changes::PimChangeRequest,
        deadline: Instant,
    ) -> cerebellum_ability::helper_server::pim_changes::ApplyReply {
        inspect::apply::request(&self.0, request, deadline)
    }

    fn status(&mut self, tokens: &[Token], _: Instant) -> Result<Vec<TokenStatus>> {
        Ok(tokens
            .iter()
            .map(|&token| TokenStatus {
                token,
                status: permission(&self.0, token),
            })
            .collect())
    }

    fn setup(&mut self, token: Token, _: Instant) -> Result<Setup> {
        Ok(match permission(&self.0, token) {
            PermissionStatus::Undecided => Setup::Prompting,
            decided => Setup::Decided(decided),
        })
    }

    fn proceed(&mut self, token: Token) -> Result<PermissionStatus> {
        let current = permission(&self.0, token);
        if current != PermissionStatus::Undecided {
            return Ok(current);
        }
        let completion = self.0.request_access(token);
        let status = permission(&self.0, token);
        Ok(
            if completion.is_ok_and(|result| result.error.is_none())
                && status != PermissionStatus::Undecided
            {
                status
            } else {
                PermissionStatus::Denied
            },
        )
    }

    fn choices(&mut self, token: Token, _: &[String], _: Instant) -> Result<Vec<ScopeChoice>> {
        if permission(&self.0, token) != PermissionStatus::Granted {
            return Err(FAILED);
        }
        let readings: Vec<_> = match token {
            Token::Calendar => self
                .0
                .event_store()
                .event_calendars()
                .iter()
                .map(|c| c.reading())
                .collect(),
            Token::Reminders => self
                .0
                .event_store()
                .reminder_lists()
                .iter()
                .map(|c| c.reading())
                .collect(),
            Token::Contacts => return contact_choices(self.0.contacts_store()),
            _ => return Err(FAILED),
        };
        Ok(readings.into_iter().map(calendar_choice).collect())
    }

    fn call(
        &mut self,
        token: Token,
        op: &str,
        args: &Value,
        scope: &Value,
        _: Instant,
    ) -> Result<Value> {
        if permission(&self.0, token) != PermissionStatus::Granted {
            return Err(FAILED);
        }
        let args = validate_args(token, op, args).map_err(|_| FAILED)?;
        let scope = validate_scope(token, scope).map_err(|_| FAILED)?;
        match token {
            Token::Calendar => {
                let calendars = bound_calendars(
                    &scope,
                    self.0
                        .event_store()
                        .event_calendars()
                        .into_iter()
                        .map(|c| (c.reading(), c)),
                )?;
                let zone = system_zone()?;
                if op == "calendars.list" {
                    return container_page(op, &args, &scope, calendars);
                }
                let (min, max) = event_date_bounds();
                let bounds = (unix_ms(min).ok_or(FAILED)?, unix_ms(max).ok_or(FAILED)?);
                #[cfg(organizer_changes_reviewed)]
                {
                    revisions::event_reply(op, &args, &scope, zone, bounds, |from, to| {
                        calendars
                            .iter()
                            .flat_map(move |(_, c)| c.occurrences_for_revision(from, to))
                            .collect()
                    })
                }
                #[cfg(not(organizer_changes_reviewed))]
                event_call(op, &args, &scope, zone, bounds, |from, to| {
                    calendars
                        .iter()
                        .flat_map(move |(_, c)| c.occurrences(from, to))
                })
            }
            Token::Reminders => {
                let store = self.0.event_store();
                let lists = bound_calendars(
                    &scope,
                    store.reminder_lists().into_iter().map(|c| (c.reading(), c)),
                )?;
                let zone = system_zone()?;
                if op == "lists.list" {
                    return container_page(op, &args, &scope, lists);
                }
                let mut readings = Vec::new();
                for (_, list) in lists {
                    readings.extend(list.reminders().map_err(|_| FAILED)?.ok_or(FAILED)?);
                }
                #[cfg(organizer_changes_reviewed)]
                {
                    revisions::reminder_reply(op, &args, &scope, zone, readings, |id| {
                        store.reminder_details(id)
                    })
                }
                #[cfg(not(organizer_changes_reviewed))]
                reminder_call(op, &args, &scope, zone, readings)
            }
            Token::Contacts => contact_call(self.0.contacts_store(), op, &args, &scope),
            _ => Err(FAILED),
        }
    }
}

enum ContactContainer {
    Group(GroupReading),
    Account(ContainerReading),
}

impl ContactContainer {
    fn id(&self) -> String {
        match self {
            Self::Group(group) => format!("g:{}", group.identifier),
            Self::Account(account) => format!("a:{}", account.identifier),
        }
    }

    fn kind(&self) -> GroupKind {
        match self {
            Self::Group(_) => GroupKind::Group,
            Self::Account(_) => GroupKind::Account,
        }
    }

    fn name(self) -> String {
        match self {
            Self::Group(group) => group.name,
            Self::Account(account) => account.name,
        }
    }
}

trait ContactSource {
    fn group_readings(&self) -> Result<Vec<GroupReading>>;
    fn account_readings(&self) -> Result<Vec<ContainerReading>>;
    fn group_accounts(&self, id: &str) -> Result<Vec<ContainerReading>>;
    /// The container's records, or only the one whose identifier is `only`.
    fn records(
        &self,
        container: &ContactContainer,
        only: Option<&str>,
    ) -> Result<Vec<ContactReading>>;
    #[cfg(organizer_changes_reviewed)]
    fn member_ids(
        &self,
        place: cerebellum_macos::ability_store::MembershipPlace<'_>,
    ) -> Result<Vec<String>>;
    #[cfg(organizer_changes_reviewed)]
    fn details(&self, ids: &[&str])
        -> Result<Vec<cerebellum_macos::ability_store::ContactDetails>>;
}

impl ContactSource for ContactsStore {
    fn group_readings(&self) -> Result<Vec<GroupReading>> {
        self.groups().map_err(|_| FAILED)
    }

    fn account_readings(&self) -> Result<Vec<ContainerReading>> {
        self.containers().map_err(|_| FAILED)
    }

    fn group_accounts(&self, id: &str) -> Result<Vec<ContainerReading>> {
        self.containers_for_group(id).map_err(|_| FAILED)
    }

    fn records(
        &self,
        container: &ContactContainer,
        only: Option<&str>,
    ) -> Result<Vec<ContactReading>> {
        match container {
            ContactContainer::Group(group) => self.contacts_in_group(&group.identifier, only),
            ContactContainer::Account(account) => {
                self.contacts_in_container(&account.identifier, only)
            }
        }
        .map_err(|_| FAILED)
    }

    #[cfg(organizer_changes_reviewed)]
    fn member_ids(
        &self,
        place: cerebellum_macos::ability_store::MembershipPlace<'_>,
    ) -> Result<Vec<String>> {
        self.member_ids(place).map_err(|_| FAILED)
    }

    #[cfg(organizer_changes_reviewed)]
    fn details(
        &self,
        ids: &[&str],
    ) -> Result<Vec<cerebellum_macos::ability_store::ContactDetails>> {
        self.contact_details(ids).map_err(|_| FAILED)
    }
}

fn contact_containers(
    source: &impl ContactSource,
) -> Result<impl Iterator<Item = ContactContainer>> {
    Ok(source
        .group_readings()?
        .into_iter()
        .map(ContactContainer::Group)
        .chain(
            source
                .account_readings()?
                .into_iter()
                .map(ContactContainer::Account),
        ))
}

fn contact_choices(source: &impl ContactSource) -> Result<Vec<ScopeChoice>> {
    contact_containers(source)?
        .map(|container| {
            let account = match &container {
                ContactContainer::Group(group) => source
                    .group_accounts(&group.identifier)?
                    .into_iter()
                    .next()
                    .map(|account| account.name),
                ContactContainer::Account(_) => None,
            };
            Ok(ScopeChoice {
                id: container.id(),
                kind: Some(container.kind()),
                label: container.name(),
                account,
                detail: None,
            })
        })
        .collect()
}

fn project_contact(reading: ContactReading) -> Contact {
    fn optional(value: String) -> Option<String> {
        (!value.is_empty()).then_some(value)
    }

    fn values(readings: Vec<LabeledReading>) -> Vec<LabeledValue> {
        readings
            .into_iter()
            .map(|LabeledReading { label, value }| LabeledValue { label, value })
            .collect()
    }

    Contact {
        id: reading.identifier,
        given_name: optional(reading.given_name),
        family_name: optional(reading.family_name),
        organization: optional(reading.organization_name),
        emails: values(reading.emails),
        phones: values(reading.phones),
        ..Default::default()
    }
}

fn contact_call(
    source: &impl ContactSource,
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
) -> Result<Value> {
    let mut available: BTreeMap<_, _> = contact_containers(source)?
        .map(|container| (container.id(), container))
        .collect();
    #[cfg(organizer_changes_reviewed)]
    let place_ids = available.keys().cloned().collect::<Vec<_>>();
    let bound = scope
        .ids()
        .iter()
        .map(|id| {
            available
                .remove(id)
                .map(|container| (id, container))
                .ok_or(ErrorCode::AbilityScopeStale)
        })
        .collect::<Result<Vec<_>>>()?;

    if op == "groups.list" {
        return item_page(
            op,
            args,
            scope,
            bound.into_iter().map(|(id, container)| {
                Item::Group(Group {
                    id: id.clone(),
                    kind: container.kind(),
                    title: Some(container.name()),
                    truncated: Vec::new(),
                })
            }),
        );
    }

    let only_id = args.as_json()["id"].as_str();
    let mut contacts = BTreeMap::new();
    for (id, container) in bound {
        for reading in source.records(&container, only_id)? {
            // A successful bound predicate is membership evidence for the
            // individual record it returned, not for other linked records.
            let contact = contacts
                .entry(reading.identifier.clone())
                .or_insert_with(|| project_contact(reading));
            contact.groups.push(id.clone());
        }
    }

    let items = contacts.into_values().map(Item::Contact).collect();
    #[cfg(organizer_changes_reviewed)]
    {
        revisions::reply(op, args, scope, items, |page| {
            revisions::contact_revisions(source, &place_ids, scope, page)
        })
    }
    #[cfg(not(organizer_changes_reviewed))]
    item_reply(op, args, scope, items)
}

fn calendar_choice(calendar: CalendarReading) -> ScopeChoice {
    ScopeChoice {
        id: calendar.identifier,
        label: calendar.title,
        account: calendar.source_title,
        kind: None,
        detail: None,
    }
}

fn bound_calendars<T>(
    scope: &BoundScope,
    available: impl IntoIterator<Item = (CalendarReading, T)>,
) -> Result<Vec<(CalendarReading, T)>> {
    let calendars: Vec<_> = available
        .into_iter()
        .filter(|(c, _)| scope.contains(&c.identifier))
        .collect();
    if scope
        .ids()
        .iter()
        .any(|id| !calendars.iter().any(|(c, _)| &c.identifier == id))
    {
        return Err(ErrorCode::AbilityScopeStale);
    }
    Ok(calendars)
}

fn container_page<T>(
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
    calendars: Vec<(CalendarReading, T)>,
) -> Result<Value> {
    item_page(
        op,
        args,
        scope,
        calendars.into_iter().map(|(calendar, _)| {
            Item::Container(Container {
                id: calendar.identifier,
                title: Some(calendar.title),
                truncated: Vec::new(),
            })
        }),
    )
}

fn item_page(
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
    items: impl IntoIterator<Item = Item>,
) -> Result<Value> {
    let page = build_page(
        scope.token(),
        op,
        args,
        scope,
        items.into_iter().map(TaggedItem::from_item),
    )
    .map_err(|_| FAILED)?;
    serde_json::to_value(page).map_err(|_| FAILED)
}

#[cfg(any(test, not(organizer_changes_reviewed)))]
fn item_reply(
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
    items: Vec<Item>,
) -> Result<Value> {
    if args.as_json()["id"].is_string() {
        get_item(scope, items.into_iter().next())
    } else {
        item_page(op, args, scope, items)
    }
}

#[cfg(any(test, not(organizer_changes_reviewed)))]
fn get_item(scope: &BoundScope, item: Option<Item>) -> Result<Value> {
    let item = scoped_get(scope, item.map(TaggedItem::from_item))
        .map_err(|_| FAILED)?
        .ok_or(NOT_FOUND)?;
    serde_json::to_value(item)
        .map(|item| serde_json::json!({"item":item}))
        .map_err(|_| FAILED)
}

fn system_zone() -> Result<SourceTimeZone> {
    SourceTimeZone::from_iana_name(system_time_zone_name().as_deref()).map_err(|_| FAILED)
}

fn unix_ms(seconds: f64) -> Option<i64> {
    let ms = (seconds * 1000.0).round();
    (ms.is_finite() && ms >= i64::MIN as f64 && ms < i64::MAX as f64).then_some(ms as i64)
}

fn clamp_span((from, to): (i64, i64), (min, max): (i64, i64)) -> Option<(i64, i64)> {
    let from = from.max(min);
    let to = to.min(max);
    (from < to).then_some((from, to))
}

fn occurrence_span(original: i64, bounds: (i64, i64)) -> Option<(i64, i64)> {
    clamp_span(
        (
            original.checked_sub(MAX_WINDOW_MS)?,
            original.checked_add(MAX_WINDOW_MS)?,
        ),
        bounds,
    )
}

fn event_identity(event: &EventReading) -> Option<(&str, i64)> {
    let series = event.event_identifier.as_deref()?;
    // A single event can have no occurrenceDate. Recurring and detached
    // values must supply it: the current start cannot identify an override.
    let original = match event.occurrence_unix_seconds {
        Some(seconds) => seconds,
        None if !event.has_recurrence_rules && !event.detached => event.start_unix_seconds,
        None => return None,
    };
    Some((series, unix_ms(original)?))
}

fn project_event(
    event: EventReading,
    zone: SourceTimeZone,
    calendar: String,
    id: String,
) -> Result<Item> {
    let start_ms = unix_ms(event.start_unix_seconds).ok_or(FAILED)?;
    let end_ms = unix_ms(event.end_unix_seconds).ok_or(FAILED)?;
    let mut item = Event {
        id,
        calendar,
        title: Some(event.title),
        start_ms: Some(start_ms),
        end_ms: Some(end_ms),
        all_day: Some(event.all_day),
        location: event.location,
        notes: event.notes,
        recurring: Some(event.has_recurrence_rules || event.detached),
        ..Event::default()
    };
    if event.all_day {
        let (start, end) = event_dates(zone, start_ms, end_ms)?;
        item.start_date = Some(start.to_string());
        item.end_date = Some(end.to_string());
    }
    zone.normalize_event(&mut item).map_err(|_| FAILED)?;
    Ok(Item::Event(item))
}

fn event_dates(zone: SourceTimeZone, start_ms: i64, end_ms: i64) -> Result<(NaiveDate, NaiveDate)> {
    let start = zone.date_at_ms(start_ms).map_err(|_| FAILED)?;
    // EventKit's end can be inside the last day or exactly at the following
    // midnight. Convert the last occupied instant, then advance a civil day.
    let last_ms = end_ms.saturating_sub(1).max(start_ms);
    let end = zone
        .date_at_ms(last_ms)
        .map_err(|_| FAILED)?
        .succ_opt()
        .ok_or(FAILED)?;
    Ok((start, end))
}

#[cfg(any(test, not(organizer_changes_reviewed)))]
fn event_call<I: Iterator<Item = EventReading>>(
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
    zone: SourceTimeZone,
    bounds: (i64, i64),
    query: impl FnOnce(i64, i64) -> I,
) -> Result<Value> {
    let (items, omitted) = event_items(op, args, scope, zone, bounds, query)?;
    let mut reply = item_reply(op, args, scope, items)?;
    if omitted != 0 {
        reply["omitted"] = serde_json::json!(omitted);
    }
    Ok(reply)
}

fn event_items<I: Iterator<Item = EventReading>>(
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
    zone: SourceTimeZone,
    bounds: (i64, i64),
    query: impl FnOnce(i64, i64) -> I,
) -> Result<(Vec<Item>, usize)> {
    if op == "events.get" {
        let id = args.as_json()["id"].as_str().ok_or(FAILED)?;
        let (series, original) = parse_occurrence_id(id).map_err(|_| NOT_FOUND)?;
        let (from, to) = occurrence_span(original, bounds).ok_or(NOT_FOUND)?;
        for mut event in query(from, to) {
            if event_identity(&event) != Some((series.as_str(), original))
                || !overlaps_window(
                    unix_ms(event.start_unix_seconds),
                    unix_ms(event.end_unix_seconds),
                    from,
                    to,
                )
            {
                continue;
            }
            if let Some(calendar) = event
                .calendar_identifier
                .take()
                .filter(|id| scope.contains(id))
            {
                return Ok((
                    vec![project_event(event, zone, calendar, id.to_owned())?],
                    0,
                ));
            }
        }
        return Err(NOT_FOUND);
    }
    let from = args.as_json()["from_ms"].as_i64().ok_or(FAILED)?;
    let to = args.as_json()["to_ms"].as_i64().ok_or(FAILED)?;
    let mut items = Vec::new();
    let mut omitted = 0;
    if let Some((from, to)) = clamp_span((from, to), bounds) {
        for mut event in query(from, to) {
            let Some(calendar) = event
                .calendar_identifier
                .take()
                .filter(|id| scope.contains(id))
            else {
                continue;
            };
            let Some((series, original)) = event_identity(&event) else {
                omitted += 1;
                continue;
            };
            let id = occurrence_id(series, original).map_err(|_| FAILED)?;
            items.push(project_event(event, zone, calendar, id)?);
        }
    }
    Ok((items, omitted))
}

fn reminder_due(due: &DueDateComponents) -> Result<ReminderDue> {
    fn number(component: Option<isize>) -> Result<u32> {
        component.unwrap_or(0).try_into().map_err(|_| FAILED)
    }
    let year = due.year.ok_or(FAILED)?.try_into().map_err(|_| FAILED)?;
    let date = NaiveDate::from_ymd_opt(year, number(due.month)?, number(due.day)?).ok_or(FAILED)?;
    if [due.hour, due.minute, due.second, due.nanosecond]
        .iter()
        .all(Option::is_none)
    {
        return Ok(ReminderDue::Date(date));
    }
    let local = date
        .and_hms_nano_opt(
            number(due.hour)?,
            number(due.minute)?,
            number(due.second)?,
            number(due.nanosecond)?,
        )
        .ok_or(FAILED)?;
    match &due.time_zone {
        Some(name) => {
            let explicit = SourceTimeZone::from_iana_name(Some(name)).map_err(|_| FAILED)?;
            Ok(ReminderDue::InstantMs(
                explicit.local_datetime_ms(local).map_err(|_| FAILED)?,
            ))
        }
        None => Ok(ReminderDue::LocalDateTime(local)),
    }
}

fn project_reminder(reading: ReminderReading, zone: SourceTimeZone, list: String) -> Result<Item> {
    let due = reading.due.as_ref().map(reminder_due).transpose()?;
    Ok(Item::Reminder(Reminder {
        id: reading.identifier,
        list,
        title: Some(reading.title),
        notes: reading.notes,
        due_ms: zone.reminder_due_ms(due).map_err(|_| FAILED)?,
        completed: Some(reading.completed),
        completed_ms: reading.completed_unix_seconds.and_then(unix_ms),
        truncated: Vec::new(),
    }))
}

#[cfg(any(test, not(organizer_changes_reviewed)))]
fn reminder_call(
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
    zone: SourceTimeZone,
    readings: impl IntoIterator<Item = ReminderReading>,
) -> Result<Value> {
    item_reply(
        op,
        args,
        scope,
        reminder_items(args, scope, zone, readings)?,
    )
}

fn reminder_items(
    args: &ValidatedArgs,
    scope: &BoundScope,
    zone: SourceTimeZone,
    readings: impl IntoIterator<Item = ReminderReading>,
) -> Result<Vec<Item>> {
    let requested = args.as_json().get("id").and_then(Value::as_str);
    let mut items = Vec::new();
    for mut reading in readings {
        let Some(list) = reading
            .calendar_identifier
            .take()
            .filter(|id| scope.contains(id))
        else {
            continue;
        };
        if let Some(id) = requested {
            if reading.identifier == id {
                return Ok(vec![project_reminder(reading, zone, list)?]);
            }
        } else if args.include_completed() || !reading.completed {
            items.push(project_reminder(reading, zone, list)?);
        }
    }
    if requested.is_some() {
        Err(NOT_FOUND)
    } else {
        Ok(items)
    }
}

#[cfg(test)]
mod contacts_setup_tests {
    use super::*;
    use cerebellum_ability::helper_server::{Reply, Request, Server, SystemClock, UnixTransport};
    use cerebellum_macos::ability_store::FrameworkError;
    use serde_json::json;
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc, Mutex,
        },
        thread::{self, JoinHandle},
        time::Duration,
    };

    #[derive(Debug, PartialEq, Eq)]
    enum ReadOp {
        Authorization(Token),
        Prompt(Token),
        OpenContacts,
        Groups,
        Accounts,
        Records(String),
    }

    type Trace = Arc<Mutex<Vec<ReadOp>>>;

    struct FixtureContacts {
        trace: Trace,
        converted: AtomicUsize,
        second_group: bool,
    }

    impl FixtureContacts {
        fn record(&self, action: ReadOp) {
            self.trace.lock().unwrap().push(action);
        }
    }

    fn account(identifier: &str, name: &str) -> ContainerReading {
        ContainerReading {
            identifier: identifier.into(),
            name: name.into(),
        }
    }

    fn group(identifier: &str) -> GroupReading {
        GroupReading {
            identifier: identifier.into(),
            name: "Friends".into(),
        }
    }

    fn record(identifier: &str, given_name: &str, email: &str) -> ContactReading {
        ContactReading {
            identifier: identifier.into(),
            given_name: given_name.into(),
            family_name: String::new(),
            organization_name: "Fixture Lab".into(),
            emails: vec![LabeledReading {
                label: Some("work".into()),
                value: email.into(),
            }],
            phones: vec![LabeledReading {
                label: None,
                value: "+1-202-555-0101".into(),
            }],
        }
    }

    impl ContactSource for FixtureContacts {
        fn group_readings(&self) -> Result<Vec<GroupReading>> {
            self.record(ReadOp::Groups);
            let mut groups = vec![group("local")];
            if self.second_group {
                groups.push(group("neighbor"));
            }
            Ok(groups)
        }

        fn account_readings(&self) -> Result<Vec<ContainerReading>> {
            self.record(ReadOp::Accounts);
            Ok(vec![
                account("neighbor", "Friends"),
                account("local", "Local"),
            ])
        }

        fn group_accounts(&self, id: &str) -> Result<Vec<ContainerReading>> {
            Ok(vec![match id {
                "local" => account("local", "Local"),
                "neighbor" => account("neighbor", "Friends"),
                _ => panic!("invented group: {id}"),
            }])
        }

        fn records(
            &self,
            container: &ContactContainer,
            only: Option<&str>,
        ) -> Result<Vec<ContactReading>> {
            let id = container.id();
            self.record(ReadOp::Records(id.clone()));
            let local = || record("10-linked-local", "Alex", "alex@bound.example");
            let neighbor = || record("11-linked-remote", "Alex", "alex@unbound.example");
            let mut records = match id.as_str() {
                "g:local" => vec![local()],
                "a:local" => vec![
                    record("20-account-only", "Alexander", "p@bound.example"),
                    local(),
                    record("00-nonmatching", "Sam", "sam@bound.example"),
                ],
                "g:neighbor" | "a:neighbor" => vec![neighbor()],
                _ => panic!("invented container: {id}"),
            };
            records.retain(|record| only.is_none_or(|only| only == record.identifier));
            self.converted.fetch_add(records.len(), Ordering::Relaxed);
            Ok(records)
        }

        #[cfg(organizer_changes_reviewed)]
        fn member_ids(
            &self,
            _: cerebellum_macos::ability_store::MembershipPlace<'_>,
        ) -> Result<Vec<String>> {
            Err(FAILED)
        }

        #[cfg(organizer_changes_reviewed)]
        fn details(
            &self,
            _: &[&str],
        ) -> Result<Vec<cerebellum_macos::ability_store::ContactDetails>> {
            Err(FAILED)
        }
    }

    struct FixtureFramework {
        statuses: [isize; 3],
        completion: Option<(isize, Result<AccessCompletion>)>,
        contacts: FixtureContacts,
    }

    impl FixtureFramework {
        fn new(status: isize) -> Self {
            Self {
                statuses: [status; 3],
                completion: None,
                contacts: FixtureContacts {
                    trace: Trace::default(),
                    converted: AtomicUsize::new(0),
                    second_group: false,
                },
            }
        }

        fn index(token: Token) -> usize {
            match token {
                Token::Calendar => 0,
                Token::Reminders => 1,
                Token::Contacts => 2,
                _ => panic!("not a PIM token: {token:?}"),
            }
        }
    }

    impl PimFramework for FixtureFramework {
        #[cfg(organizer_changes_reviewed)]
        fn inspect(
            &self,
            _: &cerebellum_ability::changes::Change,
            _: &BoundScope,
        ) -> super::inspect::InspectResult<cerebellum_ability::helper_server::pim_changes::Inspection>
        {
            panic!("the reader fixture does not inspect organizer changes")
        }

        #[cfg(organizer_changes_reviewed)]
        fn apply(
            &self,
            _: &cerebellum_ability::changes::Change,
            _: &BoundScope,
            _: &cerebellum_ability::helper_server::pim_changes::ApplyArgs,
            _: Instant,
        ) -> cerebellum_ability::helper_server::pim_changes::ApplyReply {
            panic!("the reader fixture does not apply organizer changes")
        }

        fn event_store(&mut self) -> &EventStore {
            panic!("synthetic tests must not open EventKit")
        }

        fn contacts_store(&mut self) -> &impl ContactSource {
            self.contacts.record(ReadOp::OpenContacts);
            &self.contacts
        }

        fn authorization_status(&self, token: Token) -> Option<isize> {
            self.contacts.record(ReadOp::Authorization(token));
            Some(self.statuses[Self::index(token)])
        }

        fn request_access(&mut self, token: Token) -> Result<AccessCompletion> {
            self.contacts.record(ReadOp::Prompt(token));
            let (after, result) = self.completion.take().expect("no prompt authorized");
            self.statuses[Self::index(token)] = after;
            result
        }
    }

    fn scope() -> Value {
        json!({"group": ["g:local", "a:local"]})
    }

    fn call(store: &mut PimStore<FixtureFramework>, op: &str, args: Value) -> Result<Value> {
        store.call(Token::Contacts, op, &args, &scope(), Instant::now())
    }

    fn ids(page: &Value) -> Vec<&str> {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect()
    }

    fn serve(framework: FixtureFramework) -> (UnixStream, JoinHandle<()>) {
        let (mut client, helper) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let server = thread::spawn(move || {
            Server::new(
                UnixTransport::new(helper).unwrap(),
                SystemClock,
                "fixture-revision".into(),
                || PimStore(framework),
                || Some(()),
                |_, ()| true,
            )
            .serve();
        });
        assert_eq!(
            read_reply(&mut client),
            json!({"type":"hello", "build_commit":"fixture-revision"})
        );
        (client, server)
    }

    fn send(client: &mut UnixStream, request: Request) {
        send_body(client, serde_json::to_vec(&request).unwrap());
    }

    fn send_body(client: &mut UnixStream, body: Vec<u8>) {
        client
            .write_all(&(body.len() as u32).to_be_bytes())
            .unwrap();
        client.write_all(&body).unwrap();
    }

    fn read_reply(client: &mut UnixStream) -> Value {
        let mut length = [0; 4];
        client.read_exact(&mut length).unwrap();
        let mut body = vec![0; u32::from_be_bytes(length) as usize];
        client.read_exact(&mut body).unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    fn change_frame(method: &str) -> Vec<u8> {
        let input = json!({"list":"picked", "id":"task", "revision":"seen"});
        let mut frame = json!({
            "method": method, "token": Token::Reminders, "op": "reminders.delete",
            "args": input, "scope": {"list":["picked"]}
        });
        if method == "apply" {
            frame["args"] = json!({
                "input": input, "expected": {"kind":"deleted"},
                "approved": {
                    "store": {"readable":[]},
                    "place": {"name":"List", "account":"", "name_unique":"yes"},
                    "subject": {"kind":"create", "destination":"reminders"}
                }
            });
        }
        serde_json::to_vec(&frame).unwrap()
    }

    #[cfg(organizer_changes_reviewed)]
    #[test]
    fn changes_need_a_granted_permission_and_never_prompt_for_it() {
        for method in ["inspect", "apply"] {
            for status in [0, 2, 4] {
                let framework = FixtureFramework::new(status);
                let trace = framework.contacts.trace.clone();
                let (mut client, server) = serve(framework);
                send_body(&mut client, change_frame(method));
                assert_eq!(
                    read_reply(&mut client),
                    json!({"type":"result", "value":{
                        "status":"refused", "code":"helper_unavailable"
                    }})
                );
                drop(client);
                server.join().unwrap();
                assert_eq!(
                    *trace.lock().unwrap(),
                    [ReadOp::Authorization(Token::Reminders)]
                );
            }
        }
    }

    #[cfg(not(organizer_changes_reviewed))]
    #[test]
    fn a_helper_built_without_the_key_ends_the_session_on_a_change_as_on_any_unknown_request() {
        for body in [
            change_frame("inspect"),
            change_frame("apply"),
            br#"{"method":"invented"}"#.to_vec(),
        ] {
            let framework = FixtureFramework::new(3);
            let trace = framework.contacts.trace.clone();
            let (mut client, server) = serve(framework);
            send_body(&mut client, body);
            assert_eq!(client.read(&mut [0]).unwrap(), 0);
            server.join().unwrap();
            assert!(trace.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn contact_choices_keep_group_accounts_but_do_not_self_qualify_accounts() {
        let mut framework = FixtureFramework::new(3);
        framework.contacts.second_group = true;
        let (mut client, server) = serve(framework);
        send(
            &mut client,
            Request::Choices {
                token: Token::Contacts,
                key: "group".into(),
                limit: None,
                cursor: None,
                saved: Vec::new(),
            },
        );
        assert_eq!(
            read_reply(&mut client),
            json!({
                "type": "result", "value": {"choices": [
                    {"id":"a:local", "label":"Local", "kind":"account"},
                    {"id":"a:neighbor", "label":"Friends", "kind":"account"},
                    {"id":"g:local", "label":"Friends", "kind":"group", "account":"Local"},
                    {"id":"g:neighbor", "label":"Friends", "kind":"group", "account":"Friends"}
                ]}
            })
        );
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn group_pages_walk_only_the_bound_group_and_account() {
        let mut store = PimStore(FixtureFramework::new(3));
        let first = call(&mut store, "groups.list", json!({"limit":1})).unwrap();
        assert_eq!(
            first["items"],
            json!([
                {"id":"a:local","kind":"account","title":"Local","truncated":[]}
            ])
        );
        let second = call(
            &mut store,
            "groups.list",
            json!({"cursor":first["next_cursor"],"limit":2}),
        )
        .unwrap();
        assert_eq!(
            second,
            json!({"items":[
                {"id":"g:local","kind":"group","title":"Friends","truncated":[]}
            ]})
        );
    }

    #[test]
    fn contact_pages_and_get_use_only_individual_records_from_bound_ids() {
        let mut store = PimStore(FixtureFramework::new(3));
        let first = call(&mut store, "contacts.list", json!({"limit":1})).unwrap();
        assert_eq!(ids(&first), ["00-nonmatching"]);
        let second = call(
            &mut store,
            "contacts.list",
            json!({"cursor":first["next_cursor"],"limit":2}),
        )
        .unwrap();
        assert_eq!(ids(&second), ["10-linked-local", "20-account-only"]);
        assert!(second.get("next_cursor").is_none());

        let shared = json!({
            "id":"10-linked-local", "groups":["a:local", "g:local"],
            "given_name":"Alex", "family_name":null, "organization":"Fixture Lab",
            "emails":[{"label":"work","value":"alex@bound.example"}],
            "phones":[{"label":null,"value":"+1-202-555-0101"}], "truncated":[]
        });
        assert_eq!(second["items"][0], shared);
        assert_eq!(second["items"][1]["groups"], json!(["a:local"]));
        let token = Token::Contacts;
        let bound = validate_scope(token, &scope()).unwrap();
        let list_args = validate_args(
            token,
            "contacts.list",
            &json!({"cursor":first["next_cursor"],"limit":2}),
        )
        .unwrap();
        let listed = cerebellum_ability::page::validate_result(
            token,
            "contacts.list",
            &list_args,
            &bound,
            second,
        )
        .unwrap();
        let get_input = json!({"id":"10-linked-local"});
        let get_args = validate_args(token, "contacts.get", &get_input).unwrap();
        let got = call(&mut store, "contacts.get", get_input).unwrap();
        assert_eq!(
            cerebellum_ability::page::validate_result(
                token,
                "contacts.get",
                &get_args,
                &bound,
                got
            )
            .expect("host accepts Contacts get")["item"],
            listed["items"][0]
        );

        let filtered = call(
            &mut store,
            "contacts.list",
            json!({"query":"LEX", "limit":1}),
        )
        .unwrap();
        assert_eq!(filtered["items"], json!([shared]));
        let rest = call(
            &mut store,
            "contacts.list",
            json!({
                "query":"LEX", "limit":2, "cursor":filtered["next_cursor"]
            }),
        )
        .unwrap();
        assert_eq!(ids(&rest), ["20-account-only"]);
        assert!(rest.get("next_cursor").is_none());
        assert_eq!(
            call(
                &mut store,
                "contacts.list",
                json!({"query":"unbound.example"})
            )
            .unwrap(),
            json!({"items":[]})
        );

        for id in ["11-linked-remote", "invented"] {
            let code = call(&mut store, "contacts.get", json!({"id":id})).unwrap_err();
            assert_eq!(
                serde_json::to_vec(&Reply::Error { code }).unwrap(),
                br#"{"type":"error","code":"ability_item_not_found"}"#
            );
        }
        let trace = store.0.contacts.trace.lock().unwrap();
        assert_eq!(trace.len(), 8 * 6);
        for call in trace.as_chunks::<6>().0 {
            assert_eq!(
                *call,
                [
                    ReadOp::Authorization(Token::Contacts),
                    ReadOp::OpenContacts,
                    ReadOp::Groups,
                    ReadOp::Accounts,
                    ReadOp::Records("a:local".into()),
                    ReadOp::Records("g:local".into()),
                ]
            );
        }
    }

    #[test]
    fn a_contact_lookup_converts_only_that_contact() {
        for (op, args, converted) in [
            ("contacts.list", json!({}), 4),
            // Once in the group and once in the account that both hold it.
            ("contacts.get", json!({"id":"10-linked-local"}), 2),
            ("contacts.get", json!({"id":"20-account-only"}), 1),
            ("contacts.get", json!({"id":"invented"}), 0),
        ] {
            let mut store = PimStore(FixtureFramework::new(3));
            let _ = call(&mut store, op, args.clone());
            assert_eq!(
                store.0.contacts.converted.load(Ordering::Relaxed),
                converted,
                "{op} {args}"
            );
        }
    }

    #[test]
    fn stale_scope_refuses_every_contact_call_before_any_record_fetch() {
        let mut store = PimStore(FixtureFramework::new(3));
        let stale_scope = json!({"group": ["a:local", "g:removed"]});
        for (op, args) in [
            ("groups.list", json!({})),
            ("contacts.list", json!({})),
            ("contacts.get", json!({"id":"10-linked-local"})),
        ] {
            assert!(matches!(
                store.call(Token::Contacts, op, &args, &stale_scope, Instant::now()),
                Err(ErrorCode::AbilityScopeStale)
            ));
        }
        assert_eq!(store.0.contacts.trace.lock().unwrap().len(), 3 * 4);
        assert!(!store
            .0
            .contacts
            .trace
            .lock()
            .unwrap()
            .iter()
            .any(|op| matches!(op, ReadOp::Records(_))));
    }

    #[test]
    fn status_and_setup_map_authorization_without_opening_a_store() {
        use PermissionStatus::*;

        let tokens = [Token::Calendar, Token::Reminders, Token::Contacts];
        for (raw, expected) in [
            (0, [Undecided; 3]),
            (1, [Restricted; 3]),
            (2, [Denied; 3]),
            (3, [Granted; 3]),
            (4, [WriteOnly, WriteOnly, Restricted]),
            (57, [Restricted; 3]),
        ] {
            let now = Instant::now();
            let mut store = PimStore(FixtureFramework::new(raw));
            for (reply, (token, status)) in store
                .status(&tokens, now)
                .unwrap()
                .into_iter()
                .zip(tokens.into_iter().zip(expected))
            {
                assert_eq!((reply.token, reply.status), (token, status));
                match store.setup(token, now).unwrap() {
                    Setup::Prompting => assert_eq!(status, Undecided),
                    Setup::Decided(decision) => {
                        assert_ne!(decision, Undecided);
                        assert_eq!(decision, status);
                    }
                }
            }
            if raw != 3 {
                assert!(matches!(
                    store.choices(Token::Contacts, &[], now),
                    Err(ErrorCode::AbilitySourceFailed)
                ));
                assert!(matches!(
                    call(&mut store, "contacts.list", json!({})),
                    Err(ErrorCode::AbilitySourceFailed)
                ));
            }
            assert!(store
                .0
                .contacts
                .trace
                .lock()
                .unwrap()
                .iter()
                .all(|op| matches!(op, ReadOp::Authorization(_))));
        }
    }

    #[test]
    fn setup_waits_for_proceed_and_rechecks_only_the_requested_permission() {
        let success = || {
            Ok(AccessCompletion {
                access: true,
                error: None,
            })
        };
        let failure = || {
            Ok(AccessCompletion {
                access: false,
                error: Some(FrameworkError {
                    domain: "fixture".into(),
                    code: 1,
                }),
            })
        };

        for (token, after, completion, expected) in [
            (Token::Calendar, 3, success(), "granted"),
            (Token::Reminders, 4, success(), "write_only"),
            (Token::Contacts, 4, success(), "restricted"),
            (Token::Contacts, 0, success(), "denied"),
            (Token::Contacts, 0, failure(), "denied"),
            (Token::Contacts, 3, failure(), "denied"),
            (Token::Contacts, 3, Err(FAILED), "denied"),
        ] {
            let mut framework = FixtureFramework::new(0);
            framework.completion = Some((after, completion));
            let trace = framework.contacts.trace.clone();
            let (mut client, server) = serve(framework);
            send(&mut client, Request::Setup { token });
            assert_eq!(read_reply(&mut client), json!({"type":"prompting"}));
            assert_eq!(*trace.lock().unwrap(), [ReadOp::Authorization(token)]);
            send(&mut client, Request::Proceed);
            assert_eq!(
                read_reply(&mut client),
                json!({"type":"setup", "status":expected})
            );
            drop(client);
            server.join().unwrap();
            assert_eq!(
                *trace.lock().unwrap(),
                [
                    ReadOp::Authorization(token),
                    ReadOp::Authorization(token),
                    ReadOp::Prompt(token),
                    ReadOp::Authorization(token),
                ]
            );
        }
    }

    #[test]
    fn setup_eof_and_unmatched_proceed_do_not_request_access() {
        let framework = FixtureFramework::new(0);
        let trace = framework.contacts.trace.clone();
        let (mut client, server) = serve(framework);
        send(&mut client, Request::Proceed);
        assert_eq!(
            read_reply(&mut client),
            json!({"type":"error", "code":"ability_source_failed"})
        );
        assert!(trace.lock().unwrap().is_empty());

        let token = Token::Contacts;
        send(&mut client, Request::Setup { token });
        assert_eq!(read_reply(&mut client), json!({"type":"prompting"}));
        drop(client);
        server.join().unwrap();
        assert_eq!(*trace.lock().unwrap(), [ReadOp::Authorization(token)]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cerebellum_ability::{helper_server::Reply, page::build_choices_page};
    use chrono::DateTime;
    use serde_json::json;

    const BOUNDS: (i64, i64) = (-10 * MAX_WINDOW_MS, 10 * MAX_WINDOW_MS);

    fn zone(name: &str) -> SourceTimeZone {
        SourceTimeZone::from_iana_name(Some(name)).unwrap()
    }

    fn seconds(iso: &str) -> f64 {
        DateTime::parse_from_rfc3339(iso).unwrap().timestamp() as f64
    }

    fn event(
        series: Option<&str>,
        calendar: &str,
        from: i64,
        to: i64,
        original: Option<i64>,
    ) -> EventReading {
        EventReading {
            event_identifier: series.map(str::to_owned),
            calendar_identifier: Some(calendar.into()),
            title: format!("{calendar} {from} {original:?}"),
            start_unix_seconds: from as f64 / 1000.0,
            end_unix_seconds: to as f64 / 1000.0,
            occurrence_unix_seconds: original.map(|ms| ms as f64 / 1000.0),
            all_day: false,
            has_recurrence_rules: false,
            detached: original.is_some(),
            location: Some("Room".into()),
            notes: None,
        }
    }

    fn calendar_scope() -> BoundScope {
        validate_scope(Token::Calendar, &json!({"calendar": ["personal", "work"]})).unwrap()
    }

    fn lookup(
        id: &str,
        bounds: (i64, i64),
        query: impl FnOnce(i64, i64) -> Vec<EventReading>,
    ) -> Result<Value> {
        let args = validate_args(Token::Calendar, "events.get", &json!({"id": id})).unwrap();
        event_call(
            "events.get",
            &args,
            &calendar_scope(),
            zone("Etc/UTC"),
            bounds,
            |from, to| query(from, to).into_iter(),
        )
    }

    #[test]
    fn distinct_original_starts_and_calendar_copies_round_trip() {
        let fixtures = || {
            vec![
                event(Some("single"), "work", 1000, 9000, None),
                event(Some("series"), "work", 2000, 9000, Some(10000)),
                event(Some("series"), "work", 2000, 9000, Some(11000)),
                event(Some("work-invitation"), "work", 3000, 9000, None),
                event(Some("personal-invitation"), "personal", 3000, 9000, None),
                event(None, "work", 1000, 9000, None),
                event(Some("another-calendar"), "unbound", 1000, 9000, None),
            ]
        };
        let args = validate_args(
            Token::Calendar,
            "events.list",
            &json!({"from_ms": 0, "to_ms": MAX_WINDOW_MS}),
        )
        .unwrap();
        let page = event_call(
            "events.list",
            &args,
            &calendar_scope(),
            zone("Etc/UTC"),
            BOUNDS,
            |from, to| {
                assert_eq!((from, to), (0, MAX_WINDOW_MS));
                fixtures().into_iter()
            },
        )
        .unwrap();
        let page = cerebellum_ability::page::validate_result(
            Token::Calendar,
            "events.list",
            &args,
            &calendar_scope(),
            page,
        )
        .unwrap();
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), 5);
        // The one without an identity is counted, the one of an unbound calendar isn't.
        assert_eq!(page["omitted"], 1);
        for (series, original, calendar, start) in [
            ("single", 1000, "work", 1000),
            ("series", 10000, "work", 2000),
            ("series", 11000, "work", 2000),
            ("work-invitation", 3000, "work", 3000),
            ("personal-invitation", 3000, "personal", 3000),
        ] {
            let id = occurrence_id(series, original).unwrap();
            let listed = items.iter().find(|item| item["id"] == id).unwrap();
            assert_eq!(listed["calendar"], calendar);
            assert_eq!(listed["start_ms"], start);
            let args = validate_args(Token::Calendar, "events.get", &json!({"id":id})).unwrap();
            let got = lookup(&id, BOUNDS, |_, _| fixtures()).unwrap();
            assert_eq!(
                cerebellum_ability::page::validate_result(
                    Token::Calendar,
                    "events.get",
                    &args,
                    &calendar_scope(),
                    got
                )
                .expect("host accepts Calendar get")["item"],
                *listed
            );
        }
    }

    #[test]
    fn lookup_clamps_the_span_and_keeps_occurrences_overlapping_the_lower_edge() {
        let id = occurrence_id("long", 0).unwrap();
        let item = lookup(&id, (BOUNDS.0, MAX_WINDOW_MS - 1), |from, to| {
            assert_eq!((from, to), (-MAX_WINDOW_MS, MAX_WINDOW_MS - 1));
            vec![event(
                Some("long"),
                "work",
                from - 1000,
                from + 1000,
                Some(0),
            )]
        })
        .unwrap();
        assert_eq!(item["item"]["start_ms"], -MAX_WINDOW_MS - 1000);
        assert_eq!(item["item"]["end_ms"], -MAX_WINDOW_MS + 1000);
        assert_eq!(occurrence_span(0, (-1000, 1000)), Some((-1000, 1000)));
    }

    fn refusal_bytes(result: Result<Value>) -> Vec<u8> {
        serde_json::to_vec(&Reply::Error {
            code: result.unwrap_err(),
        })
        .unwrap()
    }

    #[test]
    fn all_occurrence_misses_have_identical_wire_bytes() {
        let expected = br#"{"type":"error","code":"ability_item_not_found"}"#;
        for id in [
            occurrence_id("series", i64::MIN).unwrap(),
            occurrence_id("series", i64::MAX).unwrap(),
            "not-an-occurrence-id".into(),
        ] {
            assert_eq!(
                refusal_bytes(lookup(&id, BOUNDS, |_, _| panic!(
                    "invalid id reached EventKit"
                ))),
                expected
            );
        }
        let moved = || {
            event(
                Some("series"),
                "work",
                MAX_WINDOW_MS + 1000,
                MAX_WINDOW_MS + 2000,
                Some(0),
            )
        };
        let args = validate_args(
            Token::Calendar,
            "events.list",
            &json!({"from_ms": MAX_WINDOW_MS, "to_ms": MAX_WINDOW_MS + 3000}),
        )
        .unwrap();
        let page = event_call(
            "events.list",
            &args,
            &calendar_scope(),
            zone("Etc/UTC"),
            BOUNDS,
            |_, _| std::iter::once(moved()),
        )
        .unwrap();
        let id = occurrence_id("series", 0).unwrap();
        assert_eq!(page["items"][0]["id"], id);
        assert_eq!(
            refusal_bytes(lookup(&id, BOUNDS, |_, _| vec![moved()])),
            expected
        );
        assert_eq!(
            refusal_bytes(lookup(
                &occurrence_id("series", 1000).unwrap(),
                BOUNDS,
                |_, _| { vec![event(Some("series"), "work", 0, 2000, Some(0))] }
            )),
            expected
        );
        assert_eq!(
            refusal_bytes(lookup(&id, BOUNDS, |_, _| vec![event(
                Some("series"),
                "unbound",
                0,
                2000,
                Some(0)
            )])),
            expected
        );
    }

    #[test]
    fn event_list_counts_appointments_without_an_occurrence_identity() {
        let args = validate_args(
            Token::Calendar,
            "events.list",
            &json!({"from_ms":0,"to_ms":3000}),
        )
        .unwrap();
        let page = event_call(
            "events.list",
            &args,
            &calendar_scope(),
            zone("Etc/UTC"),
            BOUNDS,
            |_, _| {
                [
                    event(Some("known"), "work", 1000, 2000, Some(1000)),
                    event(None, "work", 1000, 2000, Some(1000)),
                    event(None, "unbound", 1000, 2000, Some(1000)),
                ]
                .into_iter()
            },
        )
        .unwrap();
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        assert_eq!(page["omitted"], 1);
    }

    #[test]
    fn all_day_event_list_converts_the_last_occupied_day_to_an_exclusive_end() {
        for (start, end, start_date, end_date) in [
            (
                "2025-03-01T00:00:00Z",
                "2025-03-01T23:59:59Z",
                "2025-03-01",
                "2025-03-02",
            ),
            (
                "2025-03-01T00:00:00Z",
                "2025-03-03T23:59:59Z",
                "2025-03-01",
                "2025-03-04",
            ),
            (
                "2025-03-01T00:00:00Z",
                "2025-03-04T00:00:00Z",
                "2025-03-01",
                "2025-03-04",
            ),
            (
                "2025-03-01T00:00:00Z",
                "2025-03-01T00:00:00Z",
                "2025-03-01",
                "2025-03-02",
            ),
        ] {
            let start_ms = seconds(start) as i64 * 1000;
            let end_ms = seconds(end) as i64 * 1000;
            let mut raw = event(Some("all-day"), "work", start_ms, end_ms, None);
            raw.all_day = true;
            let args = validate_args(
                Token::Calendar,
                "events.list",
                &json!({"from_ms": start_ms, "to_ms": end_ms + 1}),
            )
            .unwrap();
            let page = event_call(
                "events.list",
                &args,
                &calendar_scope(),
                zone("Etc/UTC"),
                (0, end_ms + 1),
                |_, _| std::iter::once(raw),
            )
            .unwrap_or_else(|error| {
                panic!("all-day event {start} through {end} refused: {error:?}")
            });
            let wire = &page["items"][0];
            assert_eq!(wire["start_date"], start_date);
            assert_eq!(wire["end_date"], end_date);
            assert_eq!(
                wire["end_ms"],
                seconds(&format!("{end_date}T00:00:00Z")) as i64 * 1000
            );
        }
    }

    #[test]
    fn all_day_events_project_spring_forward_and_fall_back_in_the_injected_zone() {
        for (start, end, start_date, end_date, hours) in [
            (
                "2025-10-04T14:00:00Z",
                "2025-10-05T12:59:59Z",
                "2025-10-05",
                "2025-10-06",
                23,
            ),
            (
                "2025-04-05T13:00:00Z",
                "2025-04-06T14:00:00Z",
                "2025-04-06",
                "2025-04-07",
                25,
            ),
        ] {
            let start_ms = seconds(start) as i64 * 1000;
            let end_ms = seconds(end) as i64 * 1000;
            let mut raw = event(Some("recurring"), "work", start_ms, end_ms, Some(start_ms));
            raw.all_day = true;
            raw.has_recurrence_rules = true;
            raw.detached = false;
            let args = validate_args(
                Token::Calendar,
                "events.list",
                &json!({"from_ms": start_ms, "to_ms": end_ms}),
            )
            .unwrap();
            let page = event_call(
                "events.list",
                &args,
                &calendar_scope(),
                zone("Australia/Sydney"),
                (0, end_ms + 1),
                |_, _| std::iter::once(raw),
            )
            .unwrap();
            let wire = &page["items"][0];
            assert_eq!(wire["id"], occurrence_id("recurring", start_ms).unwrap());
            assert_eq!(wire["recurring"], true);
            assert_eq!(wire["start_date"], start_date);
            assert_eq!(wire["end_date"], end_date);
            assert_eq!(wire["start_ms"], start_ms);
            assert_eq!(wire["end_ms"], start_ms + hours * 3_600_000);
        }
    }

    #[test]
    fn calendars_and_lists_supply_raw_titles_and_accounts_for_qualification() {
        let readings = || {
            [
                CalendarReading {
                    identifier: "personal".into(),
                    title: "Projects".into(),
                    source_title: Some("Home".into()),
                },
                CalendarReading {
                    identifier: "work".into(),
                    title: "Projects".into(),
                    source_title: Some("Office".into()),
                },
            ]
        };
        for (token, op) in [
            (Token::Calendar, "calendars.list"),
            (Token::Reminders, "lists.list"),
        ] {
            let key = token.info().scope_key;
            let scope = validate_scope(token, &json!({(key): ["personal", "work"]})).unwrap();
            let raw = readings().map(calendar_choice);
            assert_eq!(raw[0].label, "Projects");
            assert_eq!(raw[0].account.as_deref(), Some("Home"));
            assert_eq!(raw[1].label, "Projects");
            assert_eq!(raw[1].account.as_deref(), Some("Office"));
            let choices = build_choices_page(token, key, None, None, raw)
                .unwrap()
                .choices;
            assert_eq!(choices[0].label, "Projects (Home)");
            assert_eq!(choices[1].label, "Projects (Office)");

            let args = validate_args(token, op, &json!({})).unwrap();
            let bound = bound_calendars(&scope, readings().map(|reading| (reading, ()))).unwrap();
            let page = container_page(op, &args, &scope, bound).unwrap();
            assert_eq!(
                page["items"],
                json!([
                    {"id": "personal", "title": "Projects", "truncated": []},
                    {"id": "work", "title": "Projects", "truncated": []},
                ])
            );
            assert!(matches!(
                bound_calendars(
                    &scope,
                    readings().into_iter().take(1).map(|reading| (reading, ()))
                ),
                Err(ErrorCode::AbilityScopeStale)
            ));
        }
    }

    #[test]
    fn reminder_reads_filter_completed_and_project_due_dates_in_the_injected_zone() {
        let fixtures = || {
            let due = |hour, minute, day| DueDateComponents {
                year: Some(2025),
                month: Some(3),
                day: Some(day),
                hour,
                minute,
                second: None,
                nanosecond: None,
                time_zone: None,
            };
            [
                ReminderReading {
                    identifier: "date-only".into(),
                    calendar_identifier: Some("list".into()),
                    title: "All day".into(),
                    notes: Some("Note".into()),
                    due: Some(due(None, None, 10)),
                    completed: false,
                    completed_unix_seconds: None,
                },
                ReminderReading {
                    identifier: "floating-completed".into(),
                    calendar_identifier: Some("list".into()),
                    title: "Floating".into(),
                    notes: None,
                    due: Some(due(Some(2), Some(30), 9)),
                    completed: true,
                    completed_unix_seconds: Some(125.0),
                },
                ReminderReading {
                    identifier: "private".into(),
                    calendar_identifier: Some("unbound".into()),
                    title: "Private".into(),
                    notes: None,
                    due: None,
                    completed: false,
                    completed_unix_seconds: None,
                },
            ]
        };
        let scope = validate_scope(Token::Reminders, &json!({"list": ["list"]})).unwrap();
        let zone = zone("America/New_York");
        let list = |args| {
            let args = validate_args(Token::Reminders, "reminders.list", &args).unwrap();
            let page = reminder_call("reminders.list", &args, &scope, zone, fixtures()).unwrap();
            cerebellum_ability::page::validate_result(
                Token::Reminders,
                "reminders.list",
                &args,
                &scope,
                page,
            )
            .unwrap()
        };
        let default = list(json!({}));
        let with_completed = list(json!({"include_completed": true}));
        let visible = default["items"].as_array().unwrap();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0]["id"], "date-only");
        assert_eq!(
            visible[0]["due_ms"],
            seconds("2025-03-10T04:00:00Z") as i64 * 1000
        );
        let all = with_completed["items"].as_array().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0]["id"], "floating-completed");
        assert_eq!(
            all[0]["due_ms"],
            seconds("2025-03-09T07:00:00Z") as i64 * 1000
        );
        assert_eq!(all[0]["completed_ms"], 125_000);
        assert_eq!(all[1], visible[0]);

        let args = validate_args(
            Token::Reminders,
            "reminders.get",
            &json!({"id": "floating-completed"}),
        )
        .unwrap();
        assert_eq!(
            cerebellum_ability::page::validate_result(
                Token::Reminders,
                "reminders.get",
                &args,
                &scope,
                reminder_call("reminders.get", &args, &scope, zone, fixtures()).unwrap()
            )
            .expect("host accepts Reminders get")["item"],
            all[0]
        );
        let miss = |id| {
            let args =
                validate_args(Token::Reminders, "reminders.get", &json!({"id": id})).unwrap();
            refusal_bytes(reminder_call(
                "reminders.get",
                &args,
                &scope,
                zone,
                fixtures(),
            ))
        };
        assert_eq!(
            miss("private"),
            br#"{"type":"error","code":"ability_item_not_found"}"#
        );
        assert_eq!(miss("invented"), miss("private"));
    }
}
