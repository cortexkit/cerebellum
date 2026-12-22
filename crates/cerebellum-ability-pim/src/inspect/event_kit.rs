use cerebellum_ability::helper_server::pim_changes::{
    Alert, AlertProximity, CompletionDate, EventTiming, EventValues, Invitee,
    ReminderDue as WireDue, ReminderValues, WholeSecondMs,
};
use cerebellum_macos::ability_store::{
    AlertReading, CalendarDetails, EventDetails, ReminderDetails,
};

use super::{
    super::{
        event_date_bounds, event_identity, occurrence_span, overlaps_window, parse_occurrence_id,
        project_event, reminder_due, revisions, system_zone, unix_ms, EventReading, Item,
        ReminderDue, SourceTimeZone,
    },
    *,
};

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

fn calendar_inspection(
    change: &Change,
    entries: Vec<CalendarPlace>,
    subject: impl FnOnce(usize, &Place) -> InspectResult<InspectedSubject>,
) -> InspectResult<Inspection> {
    let (all, unsupported): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .map(|entry| (entry.place, entry.unsupported))
        .unzip();
    let place = requested_place(&all, change)?;
    let index = all
        .iter()
        .position(|row| row.id == place.id)
        .expect("requested place is in the catalogue");
    let subject = subject(index, place)?;
    if unsupported[index] {
        return Err(ChangeRefusal::KindMismatch);
    }
    Ok(Inspection {
        store: TargetStore::Readable(vec![place.fact()]),
        subject,
        place: place.display(&all),
    })
}

pub(super) fn event(store: &EventStore, change: &Change) -> InspectResult<Inspection> {
    let calendars = store.event_calendars();
    let all = calendars
        .iter()
        .map(|calendar| CalendarPlace::new(calendar.details(), ResolvedPlaceKind::Calendar))
        .collect();
    calendar_inspection(change, all, |index, place| {
        let Some(selection) = change.existing() else {
            // The input shape supplies no recurrence, organizer or attendees.
            return Ok(InspectedSubject::Create {
                destination: Destination::Events(Some(EventProjection {
                    recurring: KnownBool::No,
                    role: EventRole::Organizer,
                    invitees: KnownBool::No,
                })),
            });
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
        event_subject(
            place,
            &selection.id,
            details,
            system_zone().map_err(|_| ChangeRefusal::HelperUnavailable)?,
        )
    })
}

pub(super) fn reminder(store: &EventStore, change: &Change) -> InspectResult<Inspection> {
    let lists = store.reminder_lists();
    let all = lists
        .iter()
        .map(|list| CalendarPlace::new(list.details(), ResolvedPlaceKind::List))
        .collect();
    calendar_inspection(change, all, |index, place| {
        let Some(selection) = change.existing() else {
            return Ok(InspectedSubject::Create {
                destination: Destination::Reminders,
            });
        };
        let details = lists[index]
            .reminder_details(&selection.id)
            .ok_or(ChangeRefusal::ItemNotFound)?
            .ok_or(ChangeRefusal::ItemUnverifiable)?;
        if details.reading.identifier != selection.id
            || details.reading.calendar_identifier.as_deref() != Some(place.id.as_str())
        {
            return Err(ChangeRefusal::ItemNotFound);
        }
        reminder_subject(place, &selection.id, details)
    })
}

pub(super) fn event_subject(
    place: &Place,
    id: &str,
    details: EventDetails,
    zone: SourceTimeZone,
) -> InspectResult<InspectedSubject> {
    let bad = ChangeRefusal::ItemUnverifiable;
    let revision = revisions::event_digest(&details).ok_or(bad)?;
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
    let reading = details.reading;
    let title = Text::new(Some(&reading.title));
    let notes = Text::new(reading.notes.as_deref());
    let location = Text::new(reading.location.as_deref());
    let map_place = details.structured_location.is_some();
    let (span_kind, span) = if reading.all_day {
        let Item::Event(item) =
            project_event(reading, zone, place.id.clone(), id.to_owned()).map_err(|_| bad)?
        else {
            return Err(bad);
        };
        (
            SpanKind::Date,
            EventTiming::AllDay {
                start_date: item.start_date.ok_or(bad)?,
                end_date: item.end_date.ok_or(bad)?,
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
    Ok(existing(
        place,
        id,
        revision,
        TargetDetails::Events(EventFacts {
            role,
            recurring,
            invitees: has_invitees,
            span_kind,
        }),
        ItemValues::Event(EventValues {
            title,
            notes,
            location,
            span,
            original_start_ms: Some(original_start_ms),
            invitees,
            alerts,
            map_place,
        }),
    ))
}

pub(super) fn reminder_subject(
    place: &Place,
    id: &str,
    details: ReminderDetails,
) -> InspectResult<InspectedSubject> {
    let bad = ChangeRefusal::ItemUnverifiable;
    let revision = revisions::reminder_digest(&details).ok_or(bad)?;
    let reading = details.reading;
    let clock = reading
        .due
        .as_ref()
        .map(|value| [value.hour, value.minute, value.second]);
    let (due, due_kind) = match reading.due.map(reminder_due).transpose().map_err(|_| bad)? {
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
    Ok(existing(
        place,
        id,
        revision,
        TargetDetails::Reminders(ReminderFacts {
            recurring: known(details.recurring),
            due: due_kind,
        }),
        ItemValues::Reminder(ReminderValues {
            title: Text::new(Some(&reading.title)),
            notes: Text::new(reading.notes.as_deref()),
            due,
            alerts: alerts(&details.alerts)?,
            done: reading.completed,
            completion,
        }),
    ))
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
