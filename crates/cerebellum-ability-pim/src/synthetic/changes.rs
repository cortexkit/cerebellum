//! What only a helper that can make changes reads and saves.

use cerebellum_macos::ability_store::{
    AlertReading, CalendarDetails, ContactDetails, ContactNameDetails, ContactWrite, EventDetails,
    EventWrite, MembershipPlace, ParticipantReading, PostalAddressReading, ReminderDetails,
    ReminderWrite, SaveError, StructuredLocationReading,
};

use super::*;

mod desk_places;
pub use desk_places::ON_MY_MAC;

/// Runs around the next save. It can change the contents, as another program
/// or an account does, or make the save report this framework domain and code.
/// It can also end the store thread, as when the helper process is killed.
pub type Step = Box<dyn FnOnce(&mut Contents) -> Result<(), (&'static str, isize)> + Send>;

#[derive(Default)]
pub(super) struct Saving {
    saves: usize,
    before: Option<Step>,
    after: Option<Step>,
}

impl World {
    /// How often a framework save was called, whatever became of it.
    pub fn saves(&self) -> usize {
        self.lock().saving.saves
    }

    /// Runs when the next save is called and has saved nothing yet. If it
    /// reports an error, nothing is saved.
    pub fn before_next_save(&self, step: Step) {
        self.lock().saving.before = Some(step);
    }

    /// Runs when the next save has saved the item. The item stays saved even
    /// if this reports an error.
    pub fn after_next_save(&self, step: Step) {
        self.lock().saving.after = Some(step);
    }

    fn save(
        &self,
        change: impl FnOnce(&mut Contents, u32) -> Option<String>,
    ) -> Result<String, SaveError> {
        let mut state = self.lock();
        let State { contents, saving } = &mut *state;
        saving.saves += 1;
        let modified = u32::try_from(saving.saves).expect("few saves");
        let error = |(domain, code): (&str, isize)| {
            SaveError::Reported(FrameworkError {
                domain: domain.into(),
                code,
            })
        };
        if let Some(step) = saving.before.take() {
            step(contents).map_err(error)?;
        }
        // Another program removed the item after it was fetched.
        let id = change(contents, modified).ok_or_else(|| error(("Synthetic", 0)))?;
        if let Some(step) = saving.after.take() {
            step(contents).map_err(error)?;
        }
        Ok(id)
    }
}

fn new_id(save: u32) -> String {
    format!("new-{save}")
}

impl Calendar {
    fn details(&self) -> CalendarDetails {
        CalendarDetails {
            reading: self.reading(),
            source_id: Some(format!("source of {}", self.account)),
            allows_changes: !self.read_only,
            is_birthday_calendar: false,
            is_subscribed: false,
        }
    }
}

fn alert(absolute: Option<i64>, relative: i64) -> AlertReading {
    AlertReading {
        absolute_unix_seconds: absolute.map(|at| at as f64),
        relative_seconds: relative as f64,
        location: None,
        proximity: 0,
        kind: 0,
        email_address: None,
        sound_name: None,
    }
}

/// An event as it was when it was fetched.
pub(crate) struct EventOccurrence<'store> {
    store: &'store EventStore,
    event: Event,
}

impl<'store> EventCalendar<'store> {
    pub(crate) fn details(&self) -> CalendarDetails {
        self.calendar.details()
    }

    pub(crate) fn occurrences_for_revision(
        &self,
        start_ms: i64,
        end_ms: i64,
    ) -> Vec<EventOccurrence<'store>> {
        let events = self.events(start_ms, end_ms).into_iter();
        events
            .map(|event| EventOccurrence {
                store: self.store,
                event,
            })
            .collect()
    }

    pub(crate) fn new_event(&self) -> EventOccurrence<'store> {
        EventOccurrence {
            store: self.store,
            event: Event {
                calendar: self.calendar.id.clone(),
                ..Default::default()
            },
        }
    }
}

impl EventOccurrence<'_> {
    pub(crate) fn reading(&self) -> EventReading {
        self.event.reading()
    }

    pub(crate) fn details(&self) -> Option<EventDetails> {
        let event = &self.event;
        let person = |address: &str, current_user| ParticipantReading {
            url: format!("mailto:{address}"),
            name: None,
            role: 0,
            status: 0,
            kind: 1,
            current_user,
        };
        Some(EventDetails {
            reading: event.reading(),
            item_identifier: event.id.clone(),
            modified_unix_seconds: Some(event.modified.into()),
            time_zone: event.time_zone.clone(),
            organizer: (!event.invitees.is_empty()).then(|| person("me@example.test", true)),
            invitees: event
                .invitees
                .iter()
                .map(|address| person(address, false))
                .collect(),
            alerts: event.alerts.iter().map(|&at| alert(None, at)).collect(),
            // EventKit reports a plain text location here too.
            structured_location: event
                .location
                .as_ref()
                .map(|title| StructuredLocationReading {
                    title: Some(title.clone()),
                    radius: 0.0,
                    coordinates: event.map_place,
                }),
        })
    }

    pub(crate) fn save(self, write: &EventWrite) -> Result<String, SaveError> {
        self.store.0.save(|contents, modified| {
            let events = &mut contents.events;
            let id = if self.event.id.is_empty() {
                let id = new_id(modified);
                events.push(Event {
                    id: id.clone(),
                    series: format!("series-{id}"),
                    ..self.event
                });
                id
            } else {
                self.event.id
            };
            let event = events.iter_mut().find(|event| event.id == id)?;
            event.modified = modified;
            set(&mut event.title, &write.title);
            set(&mut event.notes, &write.notes);
            if let Some(location) = &write.location {
                event.location = location.clone();
                event.map_place = None;
            }
            if let Some(span) = &write.span {
                event.all_day = span.all_day;
                event.start = span.start_unix_seconds as i64;
                event.end = span.end_unix_seconds as i64;
            }
            if write.time_zone.is_some() {
                event.time_zone = write.time_zone.clone();
            }
            Some(id)
        })
    }

    pub(crate) fn remove(self) -> Result<String, SaveError> {
        self.store.0.save(|contents, _| {
            let events = &mut contents.events;
            let index = events.iter().position(|event| event.id == self.event.id)?;
            Some(events.remove(index).id)
        })
    }
}

fn set<T: Clone>(field: &mut T, value: &Option<T>) {
    if let Some(value) = value {
        field.clone_from(value);
    }
}

impl EventStore {
    pub(crate) fn event_item(&self, id: &str) -> Option<Option<EventOccurrence<'_>>> {
        let mut events = self.0.contents().events.into_iter();
        let event = events.find(|event| event.id == id)?;
        Some(Some(EventOccurrence { store: self, event }))
    }

    pub(crate) fn reminder_item(&self, id: &str) -> Option<Option<ReminderItem<'_>>> {
        let mut reminders = self.0.contents().reminders.into_iter();
        let reminder = reminders.find(|reminder| reminder.id == id)?;
        Some(Some(ReminderItem {
            store: self,
            reminder,
        }))
    }

    pub(crate) fn reminder_details(&self, id: &str) -> Option<ReminderDetails> {
        self.reminder_item(id).flatten()?.details()
    }
}

/// A reminder as it was when it was fetched.
pub(crate) struct ReminderItem<'store> {
    store: &'store EventStore,
    reminder: Reminder,
}

impl<'store> ReminderList<'store> {
    pub(crate) fn details(&self) -> CalendarDetails {
        self.list.details()
    }

    pub(crate) fn reminder_item(&self, id: &str) -> Option<ReminderItem<'store>> {
        let item = self.store.reminder_item(id).flatten()?;
        (item.reminder.list == self.list.id).then_some(item)
    }

    pub(crate) fn new_reminder(&self) -> ReminderItem<'store> {
        ReminderItem {
            store: self.store,
            reminder: Reminder {
                list: self.list.id.clone(),
                ..Default::default()
            },
        }
    }
}

impl ReminderItem<'_> {
    pub(crate) fn details(&self) -> Option<ReminderDetails> {
        let reminder = &self.reminder;
        Some(ReminderDetails {
            reading: reminder.reading(),
            modified_unix_seconds: Some(reminder.modified.into()),
            recurring: false,
            alerts: reminder
                .alerts
                .iter()
                .map(|&at| alert(Some(at), 0))
                .collect(),
        })
    }

    pub(crate) fn save(self, write: &ReminderWrite) -> Result<String, SaveError> {
        self.store.0.save(|contents, modified| {
            let reminders = &mut contents.reminders;
            let id = if self.reminder.id.is_empty() {
                let id = new_id(modified);
                reminders.push(Reminder {
                    id: id.clone(),
                    ..self.reminder
                });
                id
            } else {
                self.reminder.id
            };
            let reminder = reminders.iter_mut().find(|reminder| reminder.id == id)?;
            reminder.modified = modified;
            set(&mut reminder.title, &write.title);
            set(&mut reminder.notes, &write.notes);
            if let Some(due) = &write.due {
                reminder.due = due.as_ref().map(|due| {
                    let time = [
                        due.year, due.month, due.day, due.hour, due.minute, due.second,
                    ];
                    (time, due.time_zone.clone())
                });
            }
            if let Some(completed) = write.completed {
                reminder.completed_at = completed.then_some(1_000_000 + i64::from(modified));
            }
            let mut alerts: Vec<_> = reminder.alerts.iter().copied().map(Some).collect();
            for &(index, at) in &write.alerts {
                *alerts.get_mut(index)? = at.map(|at| at as i64);
            }
            reminder.alerts = alerts.into_iter().flatten().collect();
            Some(id)
        })
    }

    pub(crate) fn remove(self) -> Result<String, SaveError> {
        self.store.0.save(|contents, _| {
            let reminders = &mut contents.reminders;
            let id = &self.reminder.id;
            let index = reminders.iter().position(|reminder| reminder.id == *id)?;
            Some(reminders.remove(index).id)
        })
    }
}

/// A contact as it was when it was fetched.
pub(crate) struct ContactItem(Contact);

impl ContactItem {
    pub(crate) fn details(&self) -> Option<ContactDetails> {
        let contact = &self.0;
        let addresses = contact.addresses.iter().cloned();
        Some(ContactDetails {
            reading: contact.reading(),
            names: ContactNameDetails {
                nickname: contact.nickname.clone(),
                ..Default::default()
            },
            addresses: addresses
                .map(|(label, lines)| {
                    let [street, sub_locality, city, sub_administrative_area, state, postal_code, country, iso_country_code] =
                        lines;
                    PostalAddressReading {
                        label,
                        street,
                        sub_locality,
                        city,
                        sub_administrative_area,
                        state,
                        postal_code,
                        country,
                        iso_country_code,
                    }
                })
                .collect(),
        })
    }
}

/// The id of an existing group.
pub(crate) struct ContactGroup(String);

impl ContactsStore {
    pub(crate) fn member_ids(
        &self,
        place: MembershipPlace<'_>,
    ) -> Result<Vec<String>, Option<FrameworkError>> {
        let members = match place {
            MembershipPlace::Group(id) => self.contacts_in_group(id, None)?,
            MembershipPlace::Account(id) => self.contacts_in_container(id, None)?,
        };
        let members = members.into_iter();
        Ok(members.map(|contact| contact.identifier).collect())
    }

    pub(crate) fn contact_items(
        &self,
        ids: &[&str],
    ) -> Result<Vec<ContactItem>, Option<FrameworkError>> {
        let mut contacts = self.0.contents().contacts;
        contacts.retain(|contact| ids.contains(&contact.id.as_str()));
        Ok(contacts.into_iter().map(ContactItem).collect())
    }

    pub(crate) fn contact_details(
        &self,
        ids: &[&str],
    ) -> Result<Vec<ContactDetails>, Option<FrameworkError>> {
        let items = self.contact_items(ids)?;
        Ok(items.iter().filter_map(ContactItem::details).collect())
    }

    pub(crate) fn stored_ids(&self, ids: &[&str]) -> Result<Vec<String>, Option<FrameworkError>> {
        let items = self.contact_items(ids)?.into_iter();
        Ok(items.map(|item| item.0.id).collect())
    }

    pub(crate) fn unified_identifier(&self, id: &str) -> Result<String, FrameworkError> {
        let mut contacts = self.0.contents().contacts.into_iter();
        contacts
            .find(|contact| contact.id == id)
            .map(|contact| contact.linked_to.unwrap_or(contact.id))
            .ok_or_else(|| FrameworkError {
                domain: "CNErrorDomain".into(),
                code: 200,
            })
    }

    pub(crate) fn group_item(&self, id: &str) -> Result<Option<ContactGroup>, FrameworkError> {
        let groups = self.0.contents().groups;
        let found = groups.iter().any(|group| group.id == id);
        Ok(found.then(|| ContactGroup(id.into())))
    }

    pub(crate) fn add_contact(
        &self,
        account: &str,
        group: Option<&ContactGroup>,
        write: &ContactWrite,
        _: &str,
    ) -> Result<String, SaveError> {
        self.0.save(|contents, save| {
            let mut contact = Contact {
                id: new_id(save),
                account: account.into(),
                groups: group.map(|group| group.0.clone()).into_iter().collect(),
                ..Default::default()
            };
            contact.write(write);
            let id = contact.id.clone();
            contents.contacts.push(contact);
            Some(id)
        })
    }

    pub(crate) fn update_contact(
        &self,
        item: ContactItem,
        write: &ContactWrite,
        _: &str,
    ) -> Result<String, SaveError> {
        self.0.save(|contents, _| {
            let mut contacts = contents.contacts.iter_mut();
            let contact = contacts.find(|contact| contact.id == item.0.id)?;
            contact.write(write);
            Some(item.0.id)
        })
    }

    pub(crate) fn delete_contact(&self, item: ContactItem, _: &str) -> Result<String, SaveError> {
        self.0.save(|contents, _| {
            let contacts = &mut contents.contacts;
            let index = contacts
                .iter()
                .position(|contact| contact.id == item.0.id)?;
            Some(contacts.remove(index).id)
        })
    }
}

impl Contact {
    fn write(&mut self, write: &ContactWrite) {
        let labeled = |values: &[LabeledValue]| {
            let values = values.iter();
            values
                .map(|entry| (entry.label.clone(), entry.value.clone()))
                .collect()
        };
        set(&mut self.given_name, &write.given_name);
        set(&mut self.family_name, &write.family_name);
        set(&mut self.organization, &write.organization_name);
        if let Some(phones) = &write.phones {
            self.phones = labeled(phones);
        }
        if let Some(emails) = &write.emails {
            self.emails = labeled(emails);
        }
        if let Some(addresses) = &write.addresses {
            let addresses = addresses.iter();
            self.addresses = addresses
                .map(|address| {
                    let lines = [
                        &address.street,
                        &address.sub_locality,
                        &address.city,
                        &address.sub_administrative_area,
                        &address.state,
                        &address.postal_code,
                        &address.country,
                        &address.iso_country_code,
                    ];
                    (address.label.clone(), lines.map(Clone::clone))
                })
                .collect();
        }
    }
}
