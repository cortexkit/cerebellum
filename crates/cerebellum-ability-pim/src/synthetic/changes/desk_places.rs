//! Creating and removing whole places, which only the desk driver does.

use super::*;

/// The name of the account that syncs with nothing, for contacts and for
/// calendars and lists.
pub const ON_MY_MAC: &str = "On My Mac";

impl World {
    /// Like [`World::open_store`], confined as in a desk build of the helper.
    pub fn open_desk_store(self) -> impl Store {
        crate::desk::Confined::new(self.open_store())
    }
}

/// The raw types of a local and of a synced source in EventKit, then those of
/// a container in Contacts.
const SOURCE_TYPES: [isize; 2] = [0, 2];
const CONTAINER_TYPES: [isize; 2] = [1, 3];

impl Contents {
    fn kinds(&self, [local, synced]: [isize; 2]) -> Vec<(&(String, String), isize)> {
        let accounts = self.accounts.iter();
        accounts
            .map(|account| {
                (
                    account,
                    if account.1 == ON_MY_MAC {
                        local
                    } else {
                        synced
                    },
                )
            })
            .collect()
    }
}

impl EventStore {
    pub(crate) fn calendar_sources(&self) -> Vec<(String, isize)> {
        let contents = self.0.contents();
        let sources = contents.kinds(SOURCE_TYPES).into_iter();
        sources
            .map(|((_, name), kind)| (format!("source of {name}"), kind))
            .collect()
    }

    pub(crate) fn add_calendar(&self, source: &str, title: &str) -> Result<String, SaveError> {
        self.add_place(source, title, |contents| &mut contents.calendars)
    }

    pub(crate) fn add_reminder_list(&self, source: &str, title: &str) -> Result<String, SaveError> {
        self.add_place(source, title, |contents| &mut contents.lists)
    }

    fn add_place(
        &self,
        source: &str,
        title: &str,
        places: impl FnOnce(&mut Contents) -> &mut Vec<Calendar>,
    ) -> Result<String, SaveError> {
        self.0.save(|contents, save| {
            let id = new_id(save);
            places(contents).push(Calendar {
                id: id.clone(),
                name: title.into(),
                account: source.strip_prefix("source of ")?.into(),
                read_only: false,
            });
            Some(id)
        })
    }
}

impl EventCalendar<'_> {
    pub(crate) fn remove_with_contents(self) -> Result<(), SaveError> {
        let id = self.calendar.id;
        let removed = self.store.0.save(|contents, _| {
            contents.calendars.retain(|calendar| calendar.id != id);
            contents.events.retain(|event| event.calendar != id);
            Some(id)
        });
        removed.map(drop)
    }
}

impl ReminderList<'_> {
    pub(crate) fn remove_with_contents(self) -> Result<(), SaveError> {
        let id = self.list.id;
        let removed = self.store.0.save(|contents, _| {
            contents.lists.retain(|list| list.id != id);
            contents.reminders.retain(|reminder| reminder.list != id);
            Some(id)
        });
        removed.map(drop)
    }
}

impl ContactsStore {
    pub(crate) fn account_types(&self) -> Result<Vec<(String, isize)>, FrameworkError> {
        let contents = self.0.contents();
        let accounts = contents.kinds(CONTAINER_TYPES).into_iter();
        Ok(accounts.map(|((id, _), kind)| (id.clone(), kind)).collect())
    }

    pub(crate) fn add_group(
        &self,
        account: &str,
        name: &str,
        _: &str,
    ) -> Result<String, SaveError> {
        self.0.save(|contents, save| {
            let id = new_id(save);
            contents.groups.push(Group {
                id: id.clone(),
                name: name.into(),
                account: account.into(),
            });
            Some(id)
        })
    }

    pub(crate) fn remove_group(&self, group: ContactGroup, _: &str) -> Result<(), SaveError> {
        let removed = self.0.save(|contents, _| {
            contents.groups.retain(|other| other.id != group.0);
            for contact in &mut contents.contacts {
                contact.groups.retain(|id| *id != group.0);
            }
            Some(group.0)
        });
        removed.map(drop)
    }
}
