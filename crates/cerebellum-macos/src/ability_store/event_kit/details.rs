use objc2_event_kit::{
    EKAlarm, EKCalendarItem, EKCalendarType, EKParticipant, EKStructuredLocation,
};
use objc2_foundation::NSString;

use super::*;

pub struct CalendarDetails {
    pub reading: CalendarReading,
    pub source_id: Option<String>,
    pub allows_changes: bool,
    pub is_birthday_calendar: bool,
    pub is_subscribed: bool,
}

impl Calendar<'_> {
    fn details(&self) -> CalendarDetails {
        autoreleasepool(|_| {
            // SAFETY: the retained calendar and its source stay live while
            // their public EventKit properties are copied.
            unsafe {
                CalendarDetails {
                    reading: self.reading(),
                    source_id: self
                        .calendar
                        .source()
                        .map(|source| source.sourceIdentifier().to_string()),
                    allows_changes: self.calendar.allowsContentModifications(),
                    is_birthday_calendar: self.calendar.r#type() == EKCalendarType::Birthday,
                    is_subscribed: self.calendar.isSubscribed(),
                }
            }
        })
    }
}

/// A retained occurrence, used on its store worker after the page is chosen.
pub struct EventOccurrence<'store> {
    event: Retained<EKEvent>,
    _store: &'store EventStore,
}

impl EventCalendar<'_> {
    pub fn details(&self) -> CalendarDetails {
        self.0.details()
    }

    pub fn occurrences_for_revision(&self, start_ms: i64, end_ms: i64) -> Vec<EventOccurrence<'_>> {
        autoreleasepool(|_| {
            let store = &self.0.store.0;
            let start = NSDate::dateWithTimeIntervalSince1970(start_ms as f64 / 1000.0);
            let end = NSDate::dateWithTimeIntervalSince1970(end_ms as f64 / 1000.0);
            // SAFETY: the predicate is made by this same store, with its own
            // calendar. The returned objects stay on the store worker.
            unsafe {
                let predicate = store.predicateForEventsWithStartDate_endDate_calendars(
                    &start,
                    &end,
                    Some(&self.0.singleton()),
                );
                store
                    .eventsMatchingPredicate(&predicate)
                    .iter()
                    .map(|event| EventOccurrence {
                        event,
                        _store: self.0.store,
                    })
                    .collect()
            }
        })
    }
}

pub struct EventDetails {
    pub reading: EventReading,
    pub item_identifier: String,
    pub modified_unix_seconds: Option<f64>,
    pub time_zone: Option<String>,
    pub organizer: Option<ParticipantReading>,
    pub invitees: Vec<ParticipantReading>,
    pub alerts: Vec<AlertReading>,
    pub structured_location: Option<StructuredLocationReading>,
}

impl EventOccurrence<'_> {
    pub fn reading(&self) -> EventReading {
        read_event(&self.event)
    }

    pub fn details(&self) -> Option<EventDetails> {
        autoreleasepool(|_| {
            let event = &self.event;
            // SAFETY: the retained event and its store are live, and all
            // properties are copied while their owners are live.
            unsafe {
                let invitees: Vec<_> = event
                    .attendees()
                    .iter()
                    .flat_map(|array| array.iter())
                    .map(|person| read_participant(&person))
                    .collect();
                if event.hasAttendees() && invitees.is_empty() {
                    return None;
                }
                let alerts = alerts(event)?;
                let item_identifier = event.calendarItemIdentifier().to_string();
                let modified_unix_seconds = event
                    .lastModifiedDate()
                    .map(|date| date.timeIntervalSince1970());
                let time_zone = event.timeZone().map(|zone| zone.name().to_string());
                let organizer = event.organizer().map(|person| read_participant(&person));
                let structured_location = event
                    .structuredLocation()
                    .map(|location| read_location(&location));
                Some(EventDetails {
                    reading: read_event(event),
                    item_identifier,
                    modified_unix_seconds,
                    time_zone,
                    organizer,
                    invitees,
                    alerts,
                    structured_location,
                })
            }
        })
    }
}

pub struct ReminderDetails {
    pub reading: ReminderReading,
    pub modified_unix_seconds: Option<f64>,
    pub recurring: bool,
    pub alerts: Vec<AlertReading>,
}

impl EventStore {
    pub fn reminder_details(&self, id: &str) -> Option<ReminderDetails> {
        self.read_reminder_details(id, None).flatten()
    }

    fn read_reminder_details(
        &self,
        id: &str,
        list: Option<&str>,
    ) -> Option<Option<ReminderDetails>> {
        autoreleasepool(|_| {
            // SAFETY: EventKit looks up an item for a live string, then the
            // downcast checks that the returned calendar item is a reminder.
            let item = unsafe { self.0.calendarItemWithIdentifier(&NSString::from_str(id)) }?;
            let reminder = item.downcast::<EKReminder>().ok()?;
            // SAFETY: the reminder belongs to this live store and its returned
            // properties are copied before they leave the pool.
            unsafe {
                if let Some(list) = list {
                    let calendar = reminder.calendar()?;
                    if calendar.calendarIdentifier().to_string() != list {
                        return None;
                    }
                }
                let Some(alerts) = alerts(&reminder) else {
                    return Some(None);
                };
                let modified_unix_seconds = reminder
                    .lastModifiedDate()
                    .map(|date| date.timeIntervalSince1970());
                let recurring = reminder.hasRecurrenceRules();
                Some(Some(ReminderDetails {
                    reading: read_reminder(&reminder),
                    modified_unix_seconds,
                    recurring,
                    alerts,
                }))
            }
        })
    }
}

impl ReminderList<'_> {
    pub fn details(&self) -> CalendarDetails {
        self.0.details()
    }

    /// Outer None is a miss in this list; inner None is an incomplete reading.
    pub fn reminder_details(&self, id: &str) -> Option<Option<ReminderDetails>> {
        self.0
            .store
            .read_reminder_details(id, Some(&self.reading().identifier))
    }
}

pub struct ParticipantReading {
    pub url: String,
    pub name: Option<String>,
    pub role: isize,
    pub status: isize,
    pub kind: isize,
    pub current_user: bool,
}

fn read_participant(participant: &EKParticipant) -> ParticipantReading {
    // SAFETY: the organizer or attendee is live throughout the read.
    unsafe {
        ParticipantReading {
            url: participant
                .URL()
                .absoluteString()
                .map_or_else(String::new, |url| url.to_string()),
            name: participant.name().map(|name| name.to_string()),
            role: participant.participantRole().0,
            status: participant.participantStatus().0,
            kind: participant.participantType().0,
            current_user: participant.isCurrentUser(),
        }
    }
}

pub struct StructuredLocationReading {
    pub title: Option<String>,
    pub radius: f64,
}

fn read_location(location: &EKStructuredLocation) -> StructuredLocationReading {
    // SAFETY: the structured location is retained for these reads.
    unsafe {
        StructuredLocationReading {
            title: location.title().map(|title| title.to_string()),
            radius: location.radius(),
        }
    }
}

pub struct AlertReading {
    pub absolute_unix_seconds: Option<f64>,
    pub relative_seconds: f64,
    pub location: Option<StructuredLocationReading>,
    pub proximity: isize,
    pub kind: isize,
    pub email_address: Option<String>,
    pub sound_name: Option<String>,
}

fn alerts(item: &EKCalendarItem) -> Option<Vec<AlertReading>> {
    // SAFETY: this is a live EventKit item and the returned array retains its
    // alarms until their fields have been copied.
    unsafe {
        let alerts: Vec<_> = item
            .alarms()
            .iter()
            .flat_map(|array| array.iter())
            .map(|alarm| read_alert(&alarm))
            .collect();
        (!item.hasAlarms() || !alerts.is_empty()).then_some(alerts)
    }
}

fn read_alert(alarm: &EKAlarm) -> AlertReading {
    // SAFETY: the alarm is live and no returned framework object escapes.
    unsafe {
        AlertReading {
            absolute_unix_seconds: alarm
                .absoluteDate()
                .map(|date| date.timeIntervalSince1970()),
            relative_seconds: alarm.relativeOffset(),
            location: alarm
                .structuredLocation()
                .map(|location| read_location(&location)),
            proximity: alarm.proximity().0,
            kind: alarm.r#type().0,
            email_address: alarm.emailAddress().map(|email| email.to_string()),
            sound_name: alarm.soundName().map(|sound| sound.to_string()),
        }
    }
}
