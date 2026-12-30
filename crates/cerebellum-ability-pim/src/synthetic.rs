//! EventKit and Contacts in memory, for tests that run the real helper code.
//!
//! This is a test tool, not a second EventKit: it holds only what those tests
//! need. The code that decodes, checks, saves and reads back is the shipped
//! one. It works on the types here instead of the real stores, see
//! [`crate::framework`].

use std::{
    cell::RefCell,
    sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError},
};

use cerebellum_ability::helper_server::Store;
use cerebellum_macos::ability_store::{
    AccessCompletion, AccessRequestError, CalendarReading, ContactReading, ContainerReading,
    DueDateComponents, EventReading, FrameworkError, GroupReading, LabeledValue, ReminderReading,
};

#[cfg(organizer_changes_reviewed)]
mod changes;
#[cfg(organizer_changes_reviewed)]
pub(crate) use changes::{ContactItem, EventOccurrence, ReminderItem};
#[cfg(organizer_changes_reviewed)]
pub use changes::{Step, ON_MY_MAC};

/// Full access, as EventKit and Contacts number it.
const GRANTED: isize = 3;

/// A label and a value, such as a phone number.
pub type Labeled = (Option<String>, String);
/// A label, then the street, sub-locality, city, sub-administrative area,
/// state, postal code, country and ISO country code.
pub type Address = (Option<String>, [String; 8]);

/// A calendar or a reminder list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Calendar {
    pub id: String,
    pub name: String,
    pub account: String,
    pub read_only: bool,
}

/// An event that doesn't repeat. Times are Unix seconds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Event {
    /// The identifier that a time change leaves alone.
    pub id: String,
    /// The part of the public id before the original start time.
    pub series: String,
    pub calendar: String,
    pub title: String,
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
    pub location: Option<String>,
    /// The coordinates of a map place.
    pub map_place: Option<(f64, f64)>,
    pub notes: Option<String>,
    pub invitees: Vec<String>,
    /// Seconds from the start.
    pub alerts: Vec<i64>,
    pub time_zone: Option<String>,
    pub modified: u32,
}

/// The year, month, day, hour, minute and second, and the time zone.
pub type Due = ([Option<isize>; 6], Option<String>);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reminder {
    pub id: String,
    pub list: String,
    pub title: String,
    pub notes: Option<String>,
    pub due: Option<Due>,
    /// Unix seconds.
    pub alerts: Vec<i64>,
    pub completed_at: Option<i64>,
    pub modified: u32,
}

/// A group of contacts, named by its account's id.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub account: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Contact {
    pub id: String,
    pub account: String,
    pub groups: Vec<String>,
    pub given_name: String,
    pub family_name: String,
    pub organization: String,
    pub nickname: String,
    pub phones: Vec<Labeled>,
    pub emails: Vec<Labeled>,
    pub addresses: Vec<Address>,
    /// The id of the unified contact, if the record is linked to another one.
    pub linked_to: Option<String>,
}

/// Everything the synthetic Mac holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Contents {
    pub calendars: Vec<Calendar>,
    pub events: Vec<Event>,
    pub lists: Vec<Calendar>,
    pub reminders: Vec<Reminder>,
    /// The id and the name of each account of contacts.
    pub accounts: Vec<(String, String)>,
    pub groups: Vec<Group>,
    pub contacts: Vec<Contact>,
}

#[derive(Default)]
struct State {
    contents: Contents,
    #[cfg(organizer_changes_reviewed)]
    saving: changes::Saving,
}

/// The synthetic Mac. Clones share it, so a test can look at it and change it
/// while the helper runs.
#[derive(Clone, Default)]
pub struct World(Arc<Mutex<State>>);

thread_local! {
    static OPENED: RefCell<Option<World>> = const { RefCell::new(None) };
}

impl World {
    pub fn new(contents: Contents) -> Self {
        let world = Self::default();
        world.lock().contents = contents;
        world
    }

    pub fn contents(&self) -> Contents {
        self.lock().contents.clone()
    }

    /// Change something from outside, as another program does.
    pub fn edit<T>(&self, change: impl FnOnce(&mut Contents) -> T) -> T {
        change(&mut self.lock().contents)
    }

    /// The helper's own store over this world. Call it on the thread that then
    /// uses the store, as the helper's server does.
    pub fn open_store(self) -> impl Store {
        OPENED.set(Some(self));
        crate::open_store()
    }

    /// The helper opens its framework stores without an argument, so the world
    /// they belong to is a property of the helper's store thread.
    fn of_this_thread() -> Self {
        OPENED
            .with_borrow(Clone::clone)
            .expect("only `World::open_store` serves a synthetic store")
    }

    /// A test may end the store thread in the middle of a save.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) struct EventStore(World);

impl EventStore {
    pub(crate) fn open() -> Self {
        Self(World::of_this_thread())
    }

    pub(crate) fn event_authorization_status() -> isize {
        GRANTED
    }

    pub(crate) fn reminder_authorization_status() -> isize {
        GRANTED
    }

    pub(crate) fn request_full_access_to_events(
        &self,
    ) -> Result<AccessCompletion, AccessRequestError> {
        Err(AccessRequestError::SelectorUnavailable)
    }

    pub(crate) fn request_full_access_to_reminders(
        &self,
    ) -> Result<AccessCompletion, AccessRequestError> {
        Err(AccessRequestError::SelectorUnavailable)
    }

    pub(crate) fn event_calendars(&self) -> Vec<EventCalendar<'_>> {
        let calendars = self.0.contents().calendars.into_iter();
        calendars
            .map(|calendar| EventCalendar {
                store: self,
                calendar,
            })
            .collect()
    }

    pub(crate) fn reminder_lists(&self) -> Vec<ReminderList<'_>> {
        let lists = self.0.contents().lists.into_iter();
        lists
            .map(|list| ReminderList { store: self, list })
            .collect()
    }
}

impl Calendar {
    fn reading(&self) -> CalendarReading {
        CalendarReading {
            identifier: self.id.clone(),
            title: self.name.clone(),
            source_title: Some(self.account.clone()),
        }
    }
}

pub(crate) struct EventCalendar<'store> {
    store: &'store EventStore,
    calendar: Calendar,
}

impl EventCalendar<'_> {
    pub(crate) fn reading(&self) -> CalendarReading {
        self.calendar.reading()
    }

    #[cfg(not(organizer_changes_reviewed))]
    pub(crate) fn occurrences(&self, start_ms: i64, end_ms: i64) -> Vec<EventReading> {
        let events = self.events(start_ms, end_ms).into_iter();
        events.map(|event| event.reading()).collect()
    }

    fn events(&self, start_ms: i64, end_ms: i64) -> Vec<Event> {
        let mut events = self.store.0.contents().events;
        events.retain(|event| {
            event.calendar == self.calendar.id
                && event.start * 1000 < end_ms
                && event.end * 1000 > start_ms
        });
        events
    }
}

impl Event {
    fn reading(&self) -> EventReading {
        EventReading {
            event_identifier: Some(self.series.clone()),
            calendar_identifier: Some(self.calendar.clone()),
            title: self.title.clone(),
            start_unix_seconds: self.start as f64,
            end_unix_seconds: self.end as f64,
            occurrence_unix_seconds: Some(self.start as f64),
            all_day: self.all_day,
            has_recurrence_rules: false,
            detached: false,
            location: self.location.clone(),
            notes: self.notes.clone(),
        }
    }
}

pub(crate) struct ReminderList<'store> {
    store: &'store EventStore,
    list: Calendar,
}

impl ReminderList<'_> {
    pub(crate) fn reading(&self) -> CalendarReading {
        self.list.reading()
    }

    pub(crate) fn reminders(&self) -> Result<Option<Vec<ReminderReading>>, mpsc::RecvError> {
        let mut reminders = self.store.0.contents().reminders;
        reminders.retain(|reminder| reminder.list == self.list.id);
        Ok(Some(reminders.iter().map(Reminder::reading).collect()))
    }
}

impl Reminder {
    fn reading(&self) -> ReminderReading {
        ReminderReading {
            identifier: self.id.clone(),
            calendar_identifier: Some(self.list.clone()),
            title: self.title.clone(),
            notes: self.notes.clone(),
            due: self
                .due
                .clone()
                .map(
                    |([year, month, day, hour, minute, second], time_zone)| DueDateComponents {
                        year,
                        month,
                        day,
                        hour,
                        minute,
                        second,
                        nanosecond: None,
                        time_zone,
                    },
                ),
            completed: self.completed_at.is_some(),
            completed_unix_seconds: self.completed_at.map(|at| at as f64),
        }
    }
}

pub(crate) struct ContactsStore(World);

impl ContactsStore {
    pub(crate) fn open() -> Self {
        Self(World::of_this_thread())
    }

    pub(crate) fn authorization_status() -> isize {
        GRANTED
    }

    pub(crate) fn request_access(&self) -> Result<AccessCompletion, AccessRequestError> {
        Err(AccessRequestError::SelectorUnavailable)
    }

    pub(crate) fn groups(&self) -> Result<Vec<GroupReading>, FrameworkError> {
        let groups = self.0.contents().groups.into_iter();
        Ok(groups
            .map(|group| GroupReading {
                identifier: group.id,
                name: group.name,
            })
            .collect())
    }

    pub(crate) fn containers(&self) -> Result<Vec<ContainerReading>, FrameworkError> {
        let accounts = self.0.contents().accounts.into_iter();
        Ok(accounts
            .map(|(identifier, name)| ContainerReading { identifier, name })
            .collect())
    }

    pub(crate) fn containers_for_group(
        &self,
        id: &str,
    ) -> Result<Vec<ContainerReading>, FrameworkError> {
        let groups = self.0.contents().groups;
        let mut accounts = self.containers()?;
        accounts.retain(|account| {
            groups
                .iter()
                .any(|group| group.id == id && group.account == account.identifier)
        });
        Ok(accounts)
    }

    pub(crate) fn contacts_in_group(
        &self,
        id: &str,
        only: Option<&str>,
    ) -> Result<Vec<ContactReading>, Option<FrameworkError>> {
        Ok(self.contacts(only, |contact| {
            contact.groups.iter().any(|group| group == id)
        }))
    }

    pub(crate) fn contacts_in_container(
        &self,
        id: &str,
        only: Option<&str>,
    ) -> Result<Vec<ContactReading>, Option<FrameworkError>> {
        Ok(self.contacts(only, |contact| contact.account == id))
    }

    fn contacts(
        &self,
        only: Option<&str>,
        matches: impl Fn(&Contact) -> bool,
    ) -> Vec<ContactReading> {
        let contacts = self.0.contents().contacts;
        let matching = contacts
            .iter()
            .filter(|contact| only.is_none_or(|id| id == contact.id) && matches(contact));
        matching.map(Contact::reading).collect()
    }
}

impl Contact {
    fn reading(&self) -> ContactReading {
        let labeled = |values: &[Labeled]| {
            let values = values.iter().cloned();
            values
                .map(|(label, value)| LabeledValue { label, value })
                .collect()
        };
        ContactReading {
            identifier: self.id.clone(),
            given_name: self.given_name.clone(),
            family_name: self.family_name.clone(),
            organization_name: self.organization.clone(),
            emails: labeled(&self.emails),
            phones: labeled(&self.phones),
        }
    }
}
