//! Creates and removes whole calendars and reminder lists, for the desk
//! driver only: a program that a person starts by hand to try real saves. No
//! shipped build has the `desk-probe` feature that compiles this module.

use objc2_event_kit::EKSourceType;
use objc2_foundation::{NSError, NSString};

use super::*;
use crate::ability_store::{FrameworkError, SaveError};

impl EventStore {
    /// The identifier and the raw `EKSourceType` of every account.
    pub fn calendar_sources(&self) -> Vec<(String, isize)> {
        autoreleasepool(|_| {
            // SAFETY: the array owns the sources while their fields are copied.
            unsafe {
                self.0
                    .sources()
                    .iter()
                    .map(|source| {
                        let EKSourceType(kind) = source.sourceType();
                        (source.sourceIdentifier().to_string(), kind)
                    })
                    .collect()
            }
        })
    }

    /// Save a new, empty calendar for events and return its identifier.
    pub fn add_calendar(&self, source_id: &str, title: &str) -> Result<String, SaveError> {
        self.add_place(EKEntityType::Event, source_id, title)
    }

    /// Save a new, empty reminder list and return its identifier.
    pub fn add_reminder_list(&self, source_id: &str, title: &str) -> Result<String, SaveError> {
        self.add_place(EKEntityType::Reminder, source_id, title)
    }

    fn add_place(
        &self,
        entity: EKEntityType,
        source_id: &str,
        title: &str,
    ) -> Result<String, SaveError> {
        autoreleasepool(|_| {
            // SAFETY: the source and the new calendar belong to this store, and
            // nothing else uses the calendar until it is saved.
            unsafe {
                let source = self
                    .0
                    .sourceWithIdentifier(&NSString::from_str(source_id))
                    .ok_or(SaveError::NotStarted)?;
                let calendar = EKCalendar::calendarForEntityType_eventStore(entity, &self.0);
                calendar.setTitle(&NSString::from_str(title));
                calendar.setSource(Some(&source));
                self.0
                    .saveCalendar_commit_error(&calendar, true)
                    .map_err(|error| reported(&error))?;
                Ok(calendar.calendarIdentifier().to_string())
            }
        })
    }
}

impl EventCalendar<'_> {
    /// Remove this calendar with every event in it.
    pub fn remove_with_contents(self) -> Result<(), SaveError> {
        self.0.remove_with_contents()
    }
}

impl ReminderList<'_> {
    /// Remove this list with every reminder in it.
    pub fn remove_with_contents(self) -> Result<(), SaveError> {
        self.0.remove_with_contents()
    }
}

impl Calendar<'_> {
    fn remove_with_contents(self) -> Result<(), SaveError> {
        autoreleasepool(|_| {
            // SAFETY: the handle keeps its calendar and the store that
            // returned it alive for the whole call.
            unsafe {
                self.store
                    .0
                    .removeCalendar_commit_error(&self.calendar, true)
            }
            .map_err(|error| reported(&error))
        })
    }
}

fn reported(error: &NSError) -> SaveError {
    SaveError::Reported(FrameworkError::read(error))
}
