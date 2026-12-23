use cerebellum_ability::helper_server::pim_changes::{
    Alert, AlertProximity, CompletionDate, EventTiming, EventValues, Invitee,
    ReminderDue as WireDue, ReminderValues, WholeSecondMs,
};
use cerebellum_macos::ability_store::{
    AlertReading, CalendarDetails, EventDetails, ReminderDetails,
};

use super::{
    super::{
        event_date_bounds, event_dates, event_identity, occurrence_span, overlaps_window,
        parse_occurrence_id, reminder_due, revisions, system_zone, unix_ms, EventReading,
        ReminderDue, SourceTimeZone,
    },
    readback::NativeItem,
    *,
};
use crate::framework::{EventCalendar, EventOccurrence, ReminderItem, ReminderList};

pub(super) enum EventKitTarget<'store> {
    Event(EventOccurrence<'store>),
    NewEvent(EventCalendar<'store>),
    Reminder(ReminderItem<'store>),
    NewReminder(ReminderList<'store>),
}

type Subject<T> = (InspectedSubject, Option<NativeItem>, T);

struct CalendarPlace {
    place: Place,
    unsupported: bool,
}

impl CalendarPlace {
    fn new(details: CalendarDetails, kind: ResolvedPlaceKind) -> Self {
        Self {
            place: Place {
                id: details.reading.identifier,
                name: details.reading.title,
                account: details.reading.source_title,
                source: details.source_id,
                kind,
                access: if details.allows_changes {
                    Access::Write
                } else {
                    Access::ReadOnly
                },
                // EventKit supplies no public sharing state for a calendar or list.
                sharing: Sharing::Unknown,
            },
            unsupported: details.is_birthday_calendar || details.is_subscribed,
        }
    }
}

fn calendar_inspection<T>(
    change: &Change,
    entries: Vec<CalendarPlace>,
    subject: impl FnOnce(usize, &Place) -> InspectResult<Subject<T>>,
) -> InspectResult<Resolved<T>> {
    let (all, unsupported): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .map(|entry| (entry.place, entry.unsupported))
        .unzip();
    let place = requested_place(&all, change)?;
    let index = all
        .iter()
        .position(|row| row.id == place.id)
        .expect("requested place is in the catalogue");
    let (subject, before, target) = subject(index, place)?;
    if unsupported[index] {
        return Err(ChangeRefusal::KindMismatch);
    }
    Ok(Resolved {
        inspection: Inspection {
            store: TargetStore::Readable(vec![place.fact()]),
            subject,
            place: place.display(&all),
            other_groups: Vec::new(),
        },
        before,
        target,
    })
}

pub(super) fn event<'store>(
    store: &'store EventStore,
    change: &Change,
) -> InspectResult<Resolved<EventKitTarget<'store>>> {
    let mut calendars = store.event_calendars();
    let all = calendars
        .iter()
        .map(|calendar| CalendarPlace::new(calendar.details(), ResolvedPlaceKind::Calendar))
        .collect();
    calendar_inspection(change, all, |index, place| {
        let Some(selection) = change.existing() else {
            // The input shape supplies no recurrence, organizer or attendees.
            let subject = InspectedSubject::Create {
                destination: Destination::Events(Some(EventProjection {
                    recurring: KnownBool::No,
                    role: EventRole::Organizer,
                    invitees: KnownBool::No,
                })),
            };
            let calendar = calendars.swap_remove(index);
            return Ok((subject, None, EventKitTarget::NewEvent(calendar)));
        };
        let (series, original) =
            parse_occurrence_id(&selection.id).map_err(|_| ChangeRefusal::ItemNotFound)?;
        let (min, max) = event_date_bounds();
        let bounds = (
            unix_ms(min).ok_or(ChangeRefusal::HelperUnavailable)?,
            unix_ms(max).ok_or(ChangeRefusal::HelperUnavailable)?,
        );
        let (from, to) = occurrence_span(original, bounds).ok_or(ChangeRefusal::ItemNotFound)?;
        let matches = |reading: &EventReading| {
            reading.calendar_identifier.as_deref() == Some(place.id.as_str())
                && event_identity(reading) == Some((series.as_str(), original))
                && overlaps_window(
                    unix_ms(reading.start_unix_seconds),
                    unix_ms(reading.end_unix_seconds),
                    from,
                    to,
                )
        };
        let mut occurrences = calendars[index]
            .occurrences_for_revision(from, to)
            .into_iter()
            .filter(|entry| matches(&entry.reading()));
        let occurrence = occurrences.next().ok_or(ChangeRefusal::ItemNotFound)?;
        if occurrences.next().is_some() {
            return Err(ChangeRefusal::ItemUnverifiable);
        }
        let details = occurrence
            .details()
            .ok_or(ChangeRefusal::ItemUnverifiable)?;
        if !matches(&details.reading) {
            return Err(ChangeRefusal::ItemNotFound);
        }
        let zone = system_zone().map_err(|_| ChangeRefusal::HelperUnavailable)?;
        let subject = event_subject(place, &selection.id, &details, zone)?;
        let before = NativeItem::Event {
            details: Box::new(details),
            zone,
        };
        Ok((subject, Some(before), EventKitTarget::Event(occurrence)))
    })
}

pub(super) fn reminder<'store>(
    store: &'store EventStore,
    change: &Change,
) -> InspectResult<Resolved<EventKitTarget<'store>>> {
    let mut lists = store.reminder_lists();
    let all = lists
        .iter()
        .map(|list| CalendarPlace::new(list.details(), ResolvedPlaceKind::List))
        .collect();
    calendar_inspection(change, all, |index, place| {
        let Some(selection) = change.existing() else {
            let subject = InspectedSubject::Create {
                destination: Destination::Reminders,
            };
            let list = lists.swap_remove(index);
            return Ok((subject, None, EventKitTarget::NewReminder(list)));
        };
        let item = lists[index]
            .reminder_item(&selection.id)
            .ok_or(ChangeRefusal::ItemNotFound)?;
        let details = item.details().ok_or(ChangeRefusal::ItemUnverifiable)?;
        if details.reading.identifier != selection.id
            || details.reading.calendar_identifier.as_deref() != Some(place.id.as_str())
        {
            return Err(ChangeRefusal::ItemNotFound);
        }
        let subject = reminder_subject(place, &selection.id, &details)?;
        let before = NativeItem::Reminder(Box::new(details));
        Ok((subject, Some(before), EventKitTarget::Reminder(item)))
    })
}

pub(super) fn event_subject(
    place: &Place,
    id: &str,
    details: &EventDetails,
    zone: SourceTimeZone,
) -> InspectResult<InspectedSubject> {
    let bad = ChangeRefusal::ItemUnverifiable;
    let revision = revisions::event_digest(details).ok_or(bad)?;
    let (facts, values) = event_values(details, zone)?;
    Ok(existing(
        place,
        id,
        revision,
        TargetDetails::Events(facts),
        ItemValues::Event(values),
    ))
}

pub(super) fn event_values(
    details: &EventDetails,
    zone: SourceTimeZone,
) -> InspectResult<(EventFacts, EventValues)> {
    let bad = ChangeRefusal::ItemUnverifiable;
    let original_start_ms = event_identity(&details.reading)
        .and_then(|(_, start)| WholeSecondMs::new(start))
        .ok_or(bad)?;
    let role = match &details.organizer {
        Some(organizer) if organizer.current_user => EventRole::Organizer,
        Some(organizer) if !organizer.url.trim().is_empty() => EventRole::Invitee,
        None if details.invitees.is_empty() => EventRole::Organizer,
        _ => EventRole::Unknown,
    };
    let mut invitees = details
        .invitees
        .iter()
        .map(|person| Invitee {
            name: Text::new(person.name.as_deref()),
            address: Text::new(Some(&person.url)),
        })
        .collect::<Vec<_>>();
    invitees.sort_by_cached_key(|person| {
        (
            person.name.as_str().to_owned(),
            person.address.as_str().to_owned(),
        )
    });
    let has_invitees = if invitees.iter().any(|person| {
        person.name.as_str().trim().is_empty() && person.address.as_str().trim().is_empty()
    }) {
        KnownBool::Unknown
    } else {
        known(!invitees.is_empty())
    };
    let alerts = alerts(&details.alerts)?;
    let recurring = known(details.reading.has_recurrence_rules || details.reading.detached);
    let reading = &details.reading;
    let title = Text::new(Some(&reading.title));
    let notes = Text::new(reading.notes.as_deref());
    let location = Text::new(reading.location.as_deref());
    // EventKit reports a location typed as plain text as a structured location
    // too. Only one with coordinates is a map place that an edit would lose.
    let map_place = details
        .structured_location
        .as_ref()
        .is_some_and(|location| location.coordinates.is_some());
    let (span_kind, span) = if reading.all_day {
        let (start, end) = event_dates(
            zone,
            unix_ms(reading.start_unix_seconds).ok_or(bad)?,
            unix_ms(reading.end_unix_seconds).ok_or(bad)?,
        )
        .map_err(|_| bad)?;
        (
            SpanKind::Date,
            EventTiming::AllDay {
                start_date: start.to_string(),
                end_date: end.to_string(),
            },
        )
    } else {
        (
            SpanKind::Timed,
            EventTiming::Timed {
                start_ms: whole_seconds(reading.start_unix_seconds)?,
                end_ms: whole_seconds(reading.end_unix_seconds)?,
            },
        )
    };
    Ok((
        EventFacts {
            role,
            recurring,
            invitees: has_invitees,
            span_kind,
        },
        EventValues {
            title,
            notes,
            location,
            span,
            original_start_ms: Some(original_start_ms),
            invitees,
            alerts,
            map_place,
        },
    ))
}

pub(super) fn reminder_subject(
    place: &Place,
    id: &str,
    details: &ReminderDetails,
) -> InspectResult<InspectedSubject> {
    let bad = ChangeRefusal::ItemUnverifiable;
    let revision = revisions::reminder_digest(details).ok_or(bad)?;
    let (facts, values) = reminder_values(details)?;
    Ok(existing(
        place,
        id,
        revision,
        TargetDetails::Reminders(facts),
        ItemValues::Reminder(values),
    ))
}

pub(super) fn reminder_values(
    details: &ReminderDetails,
) -> InspectResult<(ReminderFacts, ReminderValues)> {
    let bad = ChangeRefusal::ItemUnverifiable;
    let reading = &details.reading;
    let clock = reading
        .due
        .as_ref()
        .map(|value| [value.hour, value.minute, value.second]);
    let (due, due_kind) = match reading
        .due
        .as_ref()
        .map(reminder_due)
        .transpose()
        .map_err(|_| bad)?
    {
        None => (WireDue::None, DueKind::None),
        Some(ReminderDue::Date(date)) => (
            WireDue::Date {
                date: date.to_string(),
            },
            DueKind::Date,
        ),
        Some(ReminderDue::InstantMs(ms)) => (
            WireDue::Instant {
                due_ms: WholeSecondMs::new(ms).ok_or(bad)?,
            },
            DueKind::Instant,
        ),
        Some(ReminderDue::LocalDateTime(local)) => {
            let [hour, minute, second] = clock.ok_or(bad)?;
            let component =
                |value: Option<isize>| u8::try_from(value.unwrap_or_default()).map_err(|_| bad);
            (
                WireDue::Floating {
                    date: local.date().to_string(),
                    hour: component(hour)?,
                    minute: component(minute)?,
                    second: component(second)?,
                },
                DueKind::Floating,
            )
        }
    };
    let completion = match reading.completed_unix_seconds {
        Some(value) => CompletionDate::At {
            completed_ms: whole_seconds(value)?,
        },
        None => CompletionDate::None,
    };
    let due_instant = due_instant(details);
    Ok((
        ReminderFacts {
            recurring: known(details.recurring),
            due: due_kind,
        },
        ReminderValues {
            title: Text::new(Some(&reading.title)),
            notes: Text::new(reading.notes.as_deref()),
            due,
            alerts: alerts(&details.alerts)?,
            alerts_at_due: details
                .alerts
                .iter()
                .filter(|alert| alert_at_due(alert, due_instant))
                .count(),
            done: reading.completed,
            completion,
        },
    ))
}

pub(super) fn due_instant(details: &ReminderDetails) -> Option<f64> {
    let due = details.reading.due.as_ref()?;
    let ReminderDue::InstantMs(ms) = reminder_due(due).ok()? else {
        return None;
    };
    Some(ms.div_euclid(1000) as f64 + (due.nanosecond.unwrap_or_default() as f64 / 1e9))
}

pub(super) fn alert_at_due(alert: &AlertReading, due: Option<f64>) -> bool {
    alert.location.is_none() && due.is_some() && alert.absolute_unix_seconds == due
}

fn whole_seconds(seconds: f64) -> InspectResult<WholeSecondMs> {
    unix_ms(seconds.floor())
        .and_then(WholeSecondMs::new)
        .ok_or(ChangeRefusal::ItemUnverifiable)
}

fn alerts(values: &[AlertReading]) -> InspectResult<Vec<Alert>> {
    let mut projected = values
        .iter()
        .map(|value| {
            if let Some(location) = &value.location {
                // Public EKAlarmProximity enum: enter = 1, leave = 2.
                let proximity = match value.proximity {
                    1 => AlertProximity::Enter,
                    2 => AlertProximity::Leave,
                    _ => return Err(ChangeRefusal::ItemUnverifiable),
                };
                Ok(Alert::Location {
                    place: Text::new(location.title.as_deref()),
                    proximity,
                })
            } else if let Some(at) = value.absolute_unix_seconds {
                Ok(Alert::Absolute {
                    at_ms: whole_seconds(at)?,
                })
            } else {
                Ok(Alert::Relative {
                    offset_ms: whole_seconds(value.relative_seconds)?,
                })
            }
        })
        .collect::<InspectResult<Vec<_>>>()?;
    // Framework collection order alone should not change an approval snapshot.
    projected.sort_by_cached_key(|value| {
        serde_json::to_string(value).expect("an alert is serializable")
    });
    Ok(projected)
}
