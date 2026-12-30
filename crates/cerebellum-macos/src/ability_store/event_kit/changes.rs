//! Saves and removals of one event or reminder.
//!
//! Each call consumes the handle whose fields the caller read, changes that
//! same object and starts at most one framework save, committed at once. The
//! caller decides beforehand whether the change may be made, and interprets
//! the error afterwards.
//!
//! EventKit has no compare-and-save: another program can still change the item
//! between the fetch that produced the handle and the save here. What iCloud,
//! Google or Exchange accounts then do to a saved item, such as adding an
//! alert, can't be seen from this process either.

use objc2_event_kit::{EKAlarm, EKSpan};
use objc2_foundation::{NSCalendar, NSCalendarIdentifierGregorian, NSError, NSString, NSTimeZone};

use super::*;
use crate::ability_store::{FrameworkError, SaveError};

/// New values for an event. For every field, `None` leaves it alone; for a
/// field that can be empty, `Some(None)` clears it.
#[derive(Default)]
pub struct EventWrite {
    pub title: Option<String>,
    pub notes: Option<Option<String>>,
    /// Also removes a location's map place, which EventKit keeps separately.
    pub location: Option<Option<String>>,
    pub span: Option<EventSpanWrite>,
    /// An IANA name. An event without a time zone moves with the computer's.
    pub time_zone: Option<String>,
}

pub struct EventSpanWrite {
    pub all_day: bool,
    pub start_unix_seconds: f64,
    pub end_unix_seconds: f64,
}

impl<'store> EventCalendar<'store> {
    /// A new event in this calendar, in memory only until it is saved.
    pub fn new_event(&self) -> EventOccurrence<'store> {
        autoreleasepool(|_| {
            // SAFETY: the event is made for the store that owns the calendar.
            let event = unsafe {
                let event = EKEvent::eventWithEventStore(&self.0.store.0);
                event.setCalendar(Some(&self.0.calendar));
                event
            };
            EventOccurrence {
                event,
                store: self.0.store,
            }
        })
    }
}

impl EventOccurrence<'_> {
    /// Set the given fields and save this event only, never a series. Returns
    /// the calendar item identifier the event has after the save.
    pub fn save(self, write: &EventWrite) -> Result<String, SaveError> {
        autoreleasepool(|_| {
            write_event(&self.event, write)?;
            // SAFETY: this same store made the event, and the handle keeps it
            // borrowed. No other reference changes the event during the save.
            unsafe {
                self.store
                    .0
                    .saveEvent_span_commit_error(&self.event, EKSpan::ThisEvent, true)
                    .map_err(|error| reported(&error))?;
                Ok(self.event.calendarItemIdentifier().to_string())
            }
        })
    }

    /// Remove this event only, never a series. Returns the calendar item
    /// identifier it had, because EventKit clears the object.
    pub fn remove(self) -> Result<String, SaveError> {
        autoreleasepool(|_| {
            // SAFETY: as in `save`; the identifier is copied before EventKit
            // clears the removed event.
            unsafe {
                let id = self.event.calendarItemIdentifier().to_string();
                self.store
                    .0
                    .removeEvent_span_commit_error(&self.event, EKSpan::ThisEvent, true)
                    .map_err(|error| reported(&error))?;
                Ok(id)
            }
        })
    }
}

fn write_event(event: &EKEvent, write: &EventWrite) -> Result<(), SaveError> {
    // SAFETY: every value is a live Foundation object of the declared type,
    // and EventKit copies it.
    unsafe {
        if let Some(title) = &write.title {
            event.setTitle(Some(&NSString::from_str(title)));
        }
        if let Some(notes) = &write.notes {
            event.setNotes(string(notes).as_deref());
        }
        if let Some(location) = &write.location {
            event.setStructuredLocation(None);
            event.setLocation(string(location).as_deref());
        }
        if let Some(name) = &write.time_zone {
            event.setTimeZone(Some(&*time_zone(name)?));
        }
        if let Some(span) = &write.span {
            if event.isAllDay() != span.all_day {
                event.setAllDay(span.all_day);
            }
            let date = NSDate::dateWithTimeIntervalSince1970;
            event.setStartDate(Some(&date(span.start_unix_seconds)));
            event.setEndDate(Some(&date(span.end_unix_seconds)));
        }
    }
    Ok(())
}

/// New values for a reminder, with the same meaning of `None` as [`EventWrite`].
#[derive(Default)]
pub struct ReminderWrite {
    pub title: Option<String>,
    pub notes: Option<Option<String>>,
    pub due: Option<Option<DueDateComponents>>,
    /// EventKit assigns the completion date, or removes it.
    pub completed: Option<bool>,
    /// Alerts to change, by their position in `ReminderDetails::alerts` of the
    /// same handle: a new absolute time in Unix seconds, or `None` to remove.
    pub alerts: Vec<(usize, Option<f64>)>,
}

impl<'store> ReminderList<'store> {
    /// A new reminder in this list, in memory only until it is saved.
    pub fn new_reminder(&self) -> ReminderItem<'store> {
        autoreleasepool(|_| {
            // SAFETY: the reminder is made for the store that owns the list.
            let reminder = unsafe {
                let reminder = EKReminder::reminderWithEventStore(&self.0.store.0);
                reminder.setCalendar(Some(&self.0.calendar));
                reminder
            };
            ReminderItem::new(reminder, self.0.store)
        })
    }
}

impl ReminderItem<'_> {
    /// Set the given fields and save the reminder. Returns its identifier.
    pub fn save(self, write: &ReminderWrite) -> Result<String, SaveError> {
        autoreleasepool(|_| {
            self.write(write)?;
            // SAFETY: this same store made the reminder, and the handle keeps
            // it borrowed. No other reference changes it during the save.
            unsafe {
                self.store
                    .0
                    .saveReminder_commit_error(&self.reminder, true)
                    .map_err(|error| reported(&error))?;
                Ok(self.reminder.calendarItemIdentifier().to_string())
            }
        })
    }

    /// Remove the reminder. Returns the identifier it had.
    pub fn remove(self) -> Result<String, SaveError> {
        autoreleasepool(|_| {
            // SAFETY: as in `save`; the identifier is copied before the removal.
            unsafe {
                let id = self.reminder.calendarItemIdentifier().to_string();
                self.store
                    .0
                    .removeReminder_commit_error(&self.reminder, true)
                    .map_err(|error| reported(&error))?;
                Ok(id)
            }
        })
    }

    fn write(&self, write: &ReminderWrite) -> Result<(), SaveError> {
        let reminder = &self.reminder;
        let due = match &write.due {
            Some(Some(due)) => Some(Some(due_date(due)?)),
            Some(None) => Some(None),
            None => None,
        };
        // SAFETY: every value is a live object of the declared type, the
        // alarms belong to this reminder, and the due date has the Gregorian
        // calendar that EventKit requires.
        unsafe {
            if let Some(title) = &write.title {
                reminder.setTitle(Some(&NSString::from_str(title)));
            }
            if let Some(notes) = &write.notes {
                reminder.setNotes(string(notes).as_deref());
            }
            if let Some(due) = due {
                reminder.setDueDateComponents(due.as_deref());
            }
            if let Some(completed) = write.completed {
                reminder.setCompleted(completed);
            }
            for &(index, at) in &write.alerts {
                let alarm = self
                    .alarms
                    .as_ref()
                    .and_then(|alarms| alarms.get(index))
                    .ok_or(SaveError::NotStarted)?;
                let moved = at.map(|at| moved_alarm(alarm, at)).transpose()?;
                reminder.removeAlarm(alarm);
                if let Some(moved) = moved {
                    reminder.addAlarm(&moved);
                }
            }
        }
        Ok(())
    }
}

/// A new alarm at another absolute time, with the sound and email address of
/// the old one. `EKAlarm`'s own copy drops the sound. An alarm that still turns
/// out to be of another kind, such as one that opens a file, can't be moved.
fn moved_alarm(alarm: &EKAlarm, unix_seconds: f64) -> Result<Retained<EKAlarm>, SaveError> {
    // SAFETY: both alarms are live, and EventKit copies the strings.
    unsafe {
        let moved =
            EKAlarm::alarmWithAbsoluteDate(&NSDate::dateWithTimeIntervalSince1970(unix_seconds));
        if let Some(sound) = alarm.soundName() {
            moved.setSoundName(Some(&sound));
        }
        if let Some(address) = alarm.emailAddress() {
            moved.setEmailAddress(Some(&address));
        }
        (moved.r#type() == alarm.r#type())
            .then_some(moved)
            .ok_or(SaveError::NotStarted)
    }
}

fn due_date(due: &DueDateComponents) -> Result<Retained<NSDateComponents>, SaveError> {
    let date = NSDateComponents::new();
    // SAFETY: Foundation defines this constant calendar identifier.
    let gregorian = NSCalendar::calendarWithIdentifier(unsafe { NSCalendarIdentifierGregorian })
        .ok_or(SaveError::NotStarted)?;
    date.setCalendar(Some(&gregorian));
    if let Some(name) = &due.time_zone {
        date.setTimeZone(Some(&*time_zone(name)?));
    }
    let set = |value: Option<isize>, setter: fn(&NSDateComponents, isize)| {
        if let Some(value) = value {
            setter(&date, value);
        }
    };
    set(due.year, NSDateComponents::setYear);
    set(due.month, NSDateComponents::setMonth);
    set(due.day, NSDateComponents::setDay);
    set(due.hour, NSDateComponents::setHour);
    set(due.minute, NSDateComponents::setMinute);
    set(due.second, NSDateComponents::setSecond);
    set(due.nanosecond, NSDateComponents::setNanosecond);
    Ok(date)
}

/// A name Foundation doesn't know must not become a time that moves with the
/// computer's zone, so nothing is saved.
fn time_zone(name: &str) -> Result<Retained<NSTimeZone>, SaveError> {
    NSTimeZone::timeZoneWithName(&NSString::from_str(name)).ok_or(SaveError::NotStarted)
}

fn string(value: &Option<String>) -> Option<Retained<NSString>> {
    value.as_deref().map(NSString::from_str)
}

fn reported(error: &NSError) -> SaveError {
    SaveError::Reported(FrameworkError::read(error))
}

impl EventStore {
    /// Look up an event by its calendar item identifier. The outer `None` is
    /// EventKit's nil, which it returns for a miss and for a store it can't
    /// read alike; the inner `None` is an item that isn't an event.
    pub fn event_item(&self, id: &str) -> Option<Option<EventOccurrence<'_>>> {
        autoreleasepool(|_| {
            // SAFETY: EventKit looks up an item for a live string, and the
            // downcast checks the class of the returned item.
            let item = unsafe { self.0.calendarItemWithIdentifier(&NSString::from_str(id)) }?;
            Some(
                item.downcast::<EKEvent>()
                    .ok()
                    .map(|event| EventOccurrence { event, store: self }),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use objc2::{
        msg_send,
        rc::Allocated,
        runtime::{AnyClass, AnyObject},
    };
    use objc2_event_kit::{EKErrorDomain, EKStructuredLocation};

    use super::*;

    #[test]
    fn a_written_due_date_reads_back_with_its_time_zone() {
        autoreleasepool(|_| {
            let due = DueDateComponents {
                year: Some(2027),
                month: Some(3),
                day: Some(4),
                hour: Some(0),
                minute: Some(5),
                second: Some(6),
                nanosecond: None,
                time_zone: Some("Europe/Paris".into()),
            };
            let written = due_date(&due).unwrap();
            assert!(written.calendar().is_some());
            let read = read_due_date(&written);
            assert_eq!(
                (read.year, read.month, read.day),
                (due.year, due.month, due.day)
            );
            assert_eq!(
                (read.hour, read.minute, read.second, read.nanosecond),
                (due.hour, due.minute, due.second, None)
            );
            assert_eq!(read.time_zone, due.time_zone);
            assert!(matches!(
                due_date(&DueDateComponents {
                    time_zone: Some("Not/AZone".into()),
                    ..due
                }),
                Err(SaveError::NotStarted)
            ));
        });
    }

    #[test]
    fn a_plain_location_has_no_coordinates_and_a_map_place_reports_them() {
        autoreleasepool(|_| {
            let title = NSString::from_str("Room");
            // SAFETY: structured locations and CLLocation are plain value
            // objects; neither opens a store or asks for a permission.
            unsafe {
                let location = EKStructuredLocation::locationWithTitle(&title);
                assert_eq!(details::read_location(&location).coordinates, None);

                let class = AnyClass::get(c"CLLocation").expect("EventKit loads Core Location");
                let place: Allocated<AnyObject> = msg_send![class, alloc];
                let place: Retained<AnyObject> = msg_send![
                    place,
                    initWithLatitude: 41.5f64,
                    longitude: 29.25f64
                ];
                let () = msg_send![&*location, setGeoLocation: &*place];
                assert_eq!(
                    details::read_location(&location).coordinates,
                    Some((41.5, 29.25))
                );
            }
        });
    }

    #[test]
    fn a_moved_alert_keeps_everything_but_its_time() {
        autoreleasepool(|_| {
            for (sound, email) in [
                (None, None),
                (Some("Glass"), None),
                (None, Some("person@example.test")),
            ] {
                // SAFETY: an alarm outside any item is a plain value object.
                let alarm = unsafe {
                    let alarm = EKAlarm::alarmWithAbsoluteDate(
                        &NSDate::dateWithTimeIntervalSince1970(100.0),
                    );
                    if let Some(sound) = sound {
                        alarm.setSoundName(Some(&NSString::from_str(sound)));
                    }
                    if let Some(email) = email {
                        alarm.setEmailAddress(Some(&NSString::from_str(email)));
                    }
                    alarm
                };
                let before = details::read_alert(&alarm);
                assert_eq!(before.sound_name.as_deref(), sound);
                assert_eq!(before.email_address.as_deref(), email);
                let moved = details::read_alert(&moved_alarm(&alarm, 200.0).unwrap());
                assert_eq!(moved.absolute_unix_seconds, Some(200.0));
                assert_eq!(moved.sound_name, before.sound_name);
                assert_eq!(moved.email_address, before.email_address);
                assert_eq!(moved.kind, before.kind);
                assert_eq!(moved.proximity, before.proximity);
                assert_eq!(moved.relative_seconds, before.relative_seconds);
                assert!(moved.location.is_none());
            }
        });
    }

    #[test]
    fn the_error_domain_constant_has_its_documented_name() {
        // SAFETY: EventKit defines this constant.
        let domain = unsafe { EKErrorDomain }.expect("EventKit exports its error domain");
        assert_eq!(domain.to_string(), "EKErrorDomain");
    }
}
