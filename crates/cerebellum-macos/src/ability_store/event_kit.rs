use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::mpsc;

use block2::RcBlock;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::Bool;
use objc2::sel;
use objc2_event_kit::{EKCalendar, EKEntityType, EKEvent, EKEventStore, EKReminder};
use objc2_foundation::{
    NSArray, NSDate, NSDateComponentUndefined, NSDateComponents, NSObjectProtocol,
};

use super::{wait_for_access_request, AccessCompletion, AccessRequestError};

#[cfg(all(feature = "organizer-readings", organizer_changes_reviewed))]
mod details;
#[cfg(all(feature = "organizer-readings", organizer_changes_reviewed))]
pub use details::{
    AlertReading, CalendarDetails, EventDetails, EventOccurrence, ParticipantReading,
    ReminderDetails, ReminderItem, StructuredLocationReading,
};

#[cfg(all(feature = "organizer-changes", organizer_changes_reviewed))]
mod changes;
#[cfg(all(feature = "organizer-changes", organizer_changes_reviewed))]
pub use changes::{EventSpanWrite, EventWrite, ReminderWrite};

#[cfg(all(
    feature = "organizer-changes",
    feature = "desk-probe",
    organizer_changes_reviewed
))]
mod desk_places;

/// A reference that the linker sees. Everything else here finds its classes by
/// name at runtime, so a linker that drops unused libraries would drop these
/// two frameworks, and then no class would be found.
#[used]
static KEEPS_FRAMEWORKS: Frameworks = Frameworks(
    (&raw const EKErrorDomain).cast(),
    (&raw const NSFoundationVersionNumber).cast(),
);

#[expect(dead_code, reason = "only the linker looks at the two addresses")]
struct Frameworks(*const c_void, *const c_void);

// SAFETY: nothing reads through these addresses.
unsafe impl Sync for Frameworks {}

#[link(name = "EventKit", kind = "framework")]
extern "C" {
    static EKErrorDomain: *const c_void;
}

#[link(name = "Foundation", kind = "framework")]
extern "C" {
    static NSFoundationVersionNumber: f64;
}

/// Foundation's distant date sentinels, as Unix seconds.
pub fn event_date_bounds() -> (f64, f64) {
    autoreleasepool(|_| {
        (
            NSDate::distantPast().timeIntervalSince1970(),
            NSDate::distantFuture().timeIntervalSince1970(),
        )
    })
}

pub struct EventStore(Retained<EKEventStore>);

impl EventStore {
    pub fn open() -> Self {
        // SAFETY: EKEventStore supports ordinary `new` initialization.
        Self(autoreleasepool(|_| unsafe { EKEventStore::new() }))
    }

    /// The raw EKAuthorizationStatus for events. Does not open a store or prompt.
    pub fn event_authorization_status() -> isize {
        autoreleasepool(|_| {
            // SAFETY: Event is a defined EKEntityType.
            unsafe { EKEventStore::authorizationStatusForEntityType(EKEntityType::Event) }.0
        })
    }

    /// The raw EKAuthorizationStatus for reminders. Does not open a store or prompt.
    pub fn reminder_authorization_status() -> isize {
        autoreleasepool(|_| {
            // SAFETY: Reminder is a defined EKEntityType.
            unsafe { EKEventStore::authorizationStatusForEntityType(EKEntityType::Reminder) }.0
        })
    }

    /// May prompt. Call only on the helper's store worker after the host sends
    /// `proceed` to authorize the system prompt. The helper does not put its
    /// usual per-request deadline on that consent wait.
    pub fn request_full_access_to_events(&self) -> Result<AccessCompletion, AccessRequestError> {
        if !self
            .0
            .respondsToSelector(sel!(requestFullAccessToEventsWithCompletion:))
        {
            return Err(AccessRequestError::SelectorUnavailable);
        }
        wait_for_access_request(|block| {
            // SAFETY: the selector exists and `block` is a live heap block
            // that EventKit can copy for its asynchronous completion.
            unsafe {
                self.0
                    .requestFullAccessToEventsWithCompletion(RcBlock::as_ptr(block))
            };
        })
    }

    /// May prompt. Call only on the helper's store worker after the host sends
    /// `proceed` to authorize the system prompt. The helper does not put its
    /// usual per-request deadline on that consent wait.
    pub fn request_full_access_to_reminders(&self) -> Result<AccessCompletion, AccessRequestError> {
        if !self
            .0
            .respondsToSelector(sel!(requestFullAccessToRemindersWithCompletion:))
        {
            return Err(AccessRequestError::SelectorUnavailable);
        }
        wait_for_access_request(|block| {
            // SAFETY: the selector exists and `block` is a live heap block
            // that EventKit can copy for its asynchronous completion.
            unsafe {
                self.0
                    .requestFullAccessToRemindersWithCompletion(RcBlock::as_ptr(block))
            };
        })
    }

    /// Read event calendars on the helper's store worker, which bounds the request.
    pub fn event_calendars(&self) -> Vec<EventCalendar<'_>> {
        self.calendars(EKEntityType::Event)
            .into_iter()
            .map(EventCalendar)
            .collect()
    }

    /// Read reminder lists on the helper's store worker, which bounds the request.
    pub fn reminder_lists(&self) -> Vec<ReminderList<'_>> {
        self.calendars(EKEntityType::Reminder)
            .into_iter()
            .map(ReminderList)
            .collect()
    }

    fn calendars(&self, entity: EKEntityType) -> Vec<Calendar<'_>> {
        autoreleasepool(|_| {
            // SAFETY: both callers pass a defined EKEntityType, and the
            // retained handles stay tied to the store that returned them.
            unsafe { self.0.calendarsForEntityType(entity) }
                .iter()
                .map(|calendar| Calendar {
                    store: self,
                    calendar,
                })
                .collect()
        })
    }
}

struct Calendar<'store> {
    store: &'store EventStore,
    calendar: Retained<EKCalendar>,
}

pub struct CalendarReading {
    pub identifier: String,
    pub title: String,
    pub source_title: Option<String>,
}

impl Calendar<'_> {
    fn reading(&self) -> CalendarReading {
        autoreleasepool(|_| {
            // SAFETY: the calendar is retained and its originating store is
            // borrowed for the lifetime of the handle.
            unsafe {
                CalendarReading {
                    identifier: self.calendar.calendarIdentifier().to_string(),
                    title: self.calendar.title().to_string(),
                    source_title: self
                        .calendar
                        .source()
                        .map(|source| source.title().to_string()),
                }
            }
        })
    }

    fn singleton(&self) -> Retained<NSArray<EKCalendar>> {
        NSArray::from_slice(&[&self.calendar])
    }
}

pub struct EventCalendar<'store>(Calendar<'store>);

impl EventCalendar<'_> {
    pub fn reading(&self) -> CalendarReading {
        self.0.reading()
    }

    /// Enumerate EventKit occurrences for this calendar only. The caller
    /// supplies the date range in Unix milliseconds. Run on the helper's store
    /// worker, which bounds the request; this framework call can block.
    pub fn occurrences(&self, start_ms: i64, end_ms: i64) -> Vec<EventReading> {
        autoreleasepool(|_| {
            let store = &self.0.store.0;
            let start = NSDate::dateWithTimeIntervalSince1970(start_ms as f64 / 1000.0);
            let end = NSDate::dateWithTimeIntervalSince1970(end_ms as f64 / 1000.0);
            let calendars = self.0.singleton();
            let (sender, receiver) = mpsc::channel();
            let block = RcBlock::new(move |event: NonNull<EKEvent>, _: NonNull<Bool>| {
                // SAFETY: EventKit supplies a live event for this invocation.
                let reading = read_event(unsafe { event.as_ref() });
                let _ = sender.send(reading);
            });
            // SAFETY: the predicate is made by this same store, with its own
            // calendar. EventKit enumerates synchronously with a live block.
            unsafe {
                let predicate = store.predicateForEventsWithStartDate_endDate_calendars(
                    &start,
                    &end,
                    Some(&calendars),
                );
                store.enumerateEventsMatchingPredicate_usingBlock(
                    &predicate,
                    RcBlock::as_ptr(&block),
                );
            }
            receiver.try_iter().collect()
        })
    }
}

pub struct EventReading {
    pub event_identifier: Option<String>,
    pub calendar_identifier: Option<String>,
    pub title: String,
    pub start_unix_seconds: f64,
    pub end_unix_seconds: f64,
    pub occurrence_unix_seconds: Option<f64>,
    pub all_day: bool,
    pub has_recurrence_rules: bool,
    pub detached: bool,
    pub location: Option<String>,
    pub notes: Option<String>,
}

fn read_event(event: &EKEvent) -> EventReading {
    autoreleasepool(|_| {
        // SAFETY: the event was returned by the event store. All values are
        // copied while the event and the objects it returns are live.
        unsafe {
            EventReading {
                event_identifier: event.eventIdentifier().map(|id| id.to_string()),
                calendar_identifier: event
                    .calendar()
                    .map(|calendar| calendar.calendarIdentifier().to_string()),
                title: event.title().to_string(),
                start_unix_seconds: event.startDate().timeIntervalSince1970(),
                end_unix_seconds: event.endDate().timeIntervalSince1970(),
                occurrence_unix_seconds: event
                    .occurrenceDate()
                    .map(|date| date.timeIntervalSince1970()),
                all_day: event.isAllDay(),
                has_recurrence_rules: event.hasRecurrenceRules(),
                detached: event.isDetached(),
                location: event.location().map(|value| value.to_string()),
                notes: event.notes().map(|value| value.to_string()),
            }
        }
    })
}

pub struct ReminderList<'store>(Calendar<'store>);

impl ReminderList<'_> {
    pub fn reading(&self) -> CalendarReading {
        self.0.reading()
    }

    /// Fetch reminders for this list only. `Ok(None)` preserves a nil callback
    /// result. Call on the helper's store worker: its dispatcher bounds the
    /// request, so this completion wait does not start a second timer.
    pub fn reminders(&self) -> Result<Option<Vec<ReminderReading>>, mpsc::RecvError> {
        let (sender, receiver) = mpsc::channel();
        let _fetch_identifier = autoreleasepool(|_| {
            let store = &self.0.store.0;
            let calendars = self.0.singleton();
            let block = RcBlock::new(move |reminders: *mut NSArray<EKReminder>| {
                let readings = autoreleasepool(|_| {
                    // SAFETY: the completion supplies nil or a live array of
                    // reminders for this invocation. Only Rust values escape.
                    unsafe { reminders.as_ref() }.map(|reminders| {
                        reminders
                            .iter()
                            .map(|reminder| read_reminder(&reminder))
                            .collect()
                    })
                });
                let _ = sender.send(readings);
            });
            // SAFETY: the predicate and its calendar both come from this
            // store, and the heap block can be copied by EventKit.
            unsafe {
                let predicate = store.predicateForRemindersInCalendars(Some(&calendars));
                store.fetchRemindersMatchingPredicate_completion(&predicate, &block)
            }
        });
        receiver.recv()
    }
}

pub struct ReminderReading {
    pub identifier: String,
    pub calendar_identifier: Option<String>,
    pub title: String,
    pub notes: Option<String>,
    pub due: Option<DueDateComponents>,
    pub completed: bool,
    pub completed_unix_seconds: Option<f64>,
}

/// A reminder's original date components. An unset component is distinct
/// from zero, and a floating due date has no time zone.
pub struct DueDateComponents {
    pub year: Option<isize>,
    pub month: Option<isize>,
    pub day: Option<isize>,
    pub hour: Option<isize>,
    pub minute: Option<isize>,
    pub second: Option<isize>,
    pub nanosecond: Option<isize>,
    pub time_zone: Option<String>,
}

fn read_reminder(reminder: &EKReminder) -> ReminderReading {
    // SAFETY: the reminder is live in the completion callback; the returned
    // objects are only used to construct owned Rust values.
    unsafe {
        ReminderReading {
            identifier: reminder.calendarItemIdentifier().to_string(),
            calendar_identifier: reminder
                .calendar()
                .map(|calendar| calendar.calendarIdentifier().to_string()),
            title: reminder.title().to_string(),
            notes: reminder.notes().map(|value| value.to_string()),
            due: reminder.dueDateComponents().map(|due| read_due_date(&due)),
            completed: reminder.isCompleted(),
            completed_unix_seconds: reminder
                .completionDate()
                .map(|date| date.timeIntervalSince1970()),
        }
    }
}

fn read_due_date(due: &NSDateComponents) -> DueDateComponents {
    fn component(value: isize) -> Option<isize> {
        (value != NSDateComponentUndefined).then_some(value)
    }

    DueDateComponents {
        year: component(due.year()),
        month: component(due.month()),
        day: component(due.day()),
        hour: component(due.hour()),
        minute: component(due.minute()),
        second: component(due.second()),
        nanosecond: component(due.nanosecond()),
        time_zone: due.timeZone().map(|zone| zone.name().to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_components_preserve_missing_time_and_explicit_midnight() {
        autoreleasepool(|_| {
            let date = NSDateComponents::new();
            date.setYear(2026);
            date.setMonth(12);
            date.setDay(1);
            let date_only = read_due_date(&date);
            assert_eq!(
                (date_only.year, date_only.month, date_only.day),
                (Some(2026), Some(12), Some(1))
            );
            assert_eq!(
                (date_only.hour, date_only.minute, date_only.second),
                (None, None, None)
            );
            assert_eq!(date_only.time_zone, None);

            date.setHour(0);
            date.setMinute(0);
            date.setSecond(0);
            let midnight = read_due_date(&date);
            assert_eq!(
                (midnight.hour, midnight.minute, midnight.second),
                (Some(0), Some(0), Some(0))
            );
            assert_eq!(midnight.time_zone, None);
        });
    }
}
