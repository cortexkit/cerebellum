//! The real stores behind [`ChangeStore`].

use cerebellum_macos::ability_store::{FrameworkError, SaveError};

use super::{
    super::{
        contacts::{self, ContactTarget},
        event_kit::{self, EventKitTarget},
        readback::{Lookup, NativeItem},
        BoundScope, ChangeRefusal, ContactsStore, EventStore, InspectResult, Resolved, Token,
    },
    Change, ChangeStore, Write,
};
use crate::{framework::ContactItem, system_zone};

/// Marks these saves in the Contacts change history.
const TRANSACTION_AUTHOR: &str = "ck-cerebellum-pim";

impl ChangeStore for EventStore {
    type Target<'store> = EventKitTarget<'store>;

    fn resolve<'store>(
        &'store self,
        change: &Change,
        scope: &BoundScope,
    ) -> InspectResult<Resolved<EventKitTarget<'store>>> {
        match scope.token() {
            Token::Calendar => event_kit::event(self, change),
            Token::Reminders => event_kit::reminder(self, change),
            _ => Err(ChangeRefusal::InvalidRequest),
        }
    }

    fn save<'store>(
        &'store self,
        target: EventKitTarget<'store>,
        write: Write,
    ) -> Result<String, SaveError> {
        match (target, write) {
            (EventKitTarget::Event(event), Write::Event(write)) => event.save(&write),
            (EventKitTarget::NewEvent(calendar), Write::Event(write)) => {
                calendar.new_event().save(&write)
            }
            (EventKitTarget::Event(event), Write::Delete) => event.remove(),
            (EventKitTarget::Reminder(reminder), Write::Reminder(write)) => reminder.save(&write),
            (EventKitTarget::NewReminder(list), Write::Reminder(write)) => {
                list.new_reminder().save(&write)
            }
            (EventKitTarget::Reminder(reminder), Write::Delete) => reminder.remove(),
            _ => Err(SaveError::NotStarted),
        }
    }

    fn lookup(&self, change: &Change, id: &str) -> Lookup {
        let (found, place_listed) = match change.ability() {
            cerebellum_ability::changes::Ability::Calendar => (
                self.event_item(id).map(|event| {
                    Some(NativeItem::Event {
                        details: Box::new(event?.details()?),
                        zone: system_zone().ok()?,
                    })
                }),
                self.event_calendars()
                    .iter()
                    .any(|calendar| calendar.reading().identifier == change.place()),
            ),
            _ => (
                self.reminder_item(id)
                    .map(|item| Some(NativeItem::Reminder(Box::new(item?.details()?)))),
                self.reminder_lists()
                    .iter()
                    .any(|list| list.reading().identifier == change.place()),
            ),
        };
        match found {
            Some(Some(item)) => Lookup::Found(item),
            // EventKit returns nil both for a missing item and for a store it
            // can't read. A store that still lists the item's place was read.
            None if place_listed => Lookup::NotFound,
            _ => Lookup::Unreadable,
        }
    }
}

impl ChangeStore for ContactsStore {
    type Target<'store> = ContactTarget<ContactItem>;

    fn resolve<'store>(
        &'store self,
        change: &Change,
        scope: &BoundScope,
    ) -> InspectResult<Resolved<Self::Target<'store>>> {
        contacts::resolve(self, change, scope)
    }

    fn save<'store>(
        &'store self,
        target: Self::Target<'store>,
        write: Write,
    ) -> Result<String, SaveError> {
        match (target, write) {
            (ContactTarget::Existing(item), Write::Contact(write)) => {
                self.update_contact(item, &write, TRANSACTION_AUTHOR)
            }
            (ContactTarget::Existing(item), Write::Delete) => {
                self.delete_contact(item, TRANSACTION_AUTHOR)
            }
            (ContactTarget::New { account, group }, Write::Contact(write)) => {
                let group = match group {
                    Some(id) => Some(
                        self.group_item(&id)
                            .ok()
                            .flatten()
                            .ok_or(SaveError::NotStarted)?,
                    ),
                    None => None,
                };
                self.add_contact(&account, group.as_ref(), &write, TRANSACTION_AUTHOR)
            }
            _ => Err(SaveError::NotStarted),
        }
    }

    fn lookup(&self, change: &Change, id: &str) -> Lookup {
        match self.stored_ids(&[id]) {
            Ok(ids) if ids.is_empty() => return Lookup::NotFound,
            Ok(_) => {}
            // CNErrorCodeRecordDoesNotExist answers the lookup; any other
            // error leaves it unanswered.
            Err(Some(FrameworkError { domain, code: 200 })) if domain == "CNErrorDomain" => {
                return Lookup::NotFound
            }
            Err(_) => return Lookup::Unreadable,
        }
        contacts::read_saved(
            self,
            change,
            id,
            |id| self.unified_identifier(id).ok(),
            |id| contacts::fetch(self, id),
        )
        .map_or(Lookup::Unreadable, Lookup::Found)
    }
}
