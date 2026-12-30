//! Turns the approved result into the values to set on the native object.
//! Only fields named in the change are written, each with exactly the value
//! that was approved and that the readback will compare.

use cerebellum_ability::{
    changes::{ChangeData, NullableField, Operation},
    helper_server::pim_changes::{
        move_due_alert, EventTiming, EventValues, ExpectedResult, LabeledValue, ReminderDue,
        ReminderValues, WholeSecondMs,
    },
    time::{NaiveDate, SourceTimeZone},
};
use cerebellum_macos::ability_store::{
    ContactWrite, DueDateComponents, EventSpanWrite, EventWrite, LabeledValue as LabeledReading,
    PostalAddressReading, ReminderWrite,
};
use chrono::{Datelike, Timelike};

use super::{
    super::{
        event_kit::{alert_at_due, due_instant},
        readback::NativeItem,
        ChangeRefusal, InspectResult, ItemValues, Text,
    },
    Change,
};
use crate::reminder_due;

pub(super) enum Write {
    Event(EventWrite),
    Reminder(ReminderWrite),
    Contact(ContactWrite),
    Delete,
}

pub(super) fn planned_write(
    change: &Change,
    expected: &ExpectedResult,
    before: Option<&NativeItem>,
    zone: Option<&str>,
) -> InspectResult<Write> {
    let ExpectedResult::Present { values } = expected else {
        return Ok(Write::Delete);
    };
    match (change.operation(), change.data(), values.as_ref()) {
        (Operation::RemindersComplete | Operation::RemindersReopen, _, _) => {
            Ok(Write::Reminder(ReminderWrite {
                completed: Some(change.operation() == Operation::RemindersComplete),
                ..Default::default()
            }))
        }
        (_, ChangeData::Reminders(fields), ItemValues::Reminder(values)) => {
            let changes_due = !matches!(fields.due_ms, NullableField::Absent);
            Ok(Write::Reminder(ReminderWrite {
                title: fields.title.as_ref().map(|_| full(&values.title)),
                notes: nullable(&fields.notes, &values.notes),
                due: changes_due.then(|| due(values, zone)).transpose()?,
                completed: None,
                alerts: match before {
                    Some(NativeItem::Reminder(old)) => {
                        let old_due = due_instant(old);
                        let mut moved = Vec::new();
                        for (index, alert) in old.alerts.iter().enumerate() {
                            match move_due_alert(fields, alert_at_due(alert, old_due))? {
                                NullableField::Absent => {}
                                NullableField::Clear => moved.push((index, None)),
                                NullableField::Set(ms) => moved.push((index, Some(seconds(ms)))),
                            }
                        }
                        moved
                    }
                    _ => Vec::new(),
                },
            }))
        }
        (operation, ChangeData::Events(fields), ItemValues::Event(values)) => {
            let span = fields
                .span
                .as_ref()
                .map(|_| span(values, zone))
                .transpose()?;
            // EventKit leaves the zone of an existing event alone. A new timed
            // event gets this computer's, so that it doesn't float.
            let timed_create = operation == Operation::EventsCreate
                && matches!(values.span, EventTiming::Timed { .. });
            Ok(Write::Event(EventWrite {
                title: fields.title.as_ref().map(|_| full(&values.title)),
                notes: nullable(&fields.notes, &values.notes),
                location: nullable(&fields.location, &values.location),
                span,
                time_zone: timed_create
                    .then(|| zone.map(str::to_owned).ok_or(ChangeRefusal::NotSaved))
                    .transpose()?,
            }))
        }
        (_, ChangeData::Contacts(fields), ItemValues::Contact(values)) => {
            let name = |field: &NullableField<String>, value: &Text| {
                (!matches!(field, NullableField::Absent)).then(|| full(value))
            };
            Ok(Write::Contact(ContactWrite {
                given_name: name(&fields.given_name, &values.given_name),
                family_name: name(&fields.family_name, &values.family_name),
                organization_name: name(&fields.organization, &values.organization),
                phones: fields.phones.as_ref().map(|_| labeled(&values.phones)),
                emails: fields.emails.as_ref().map(|_| labeled(&values.emails)),
                addresses: fields.addresses.as_ref().map(|_| {
                    values
                        .addresses
                        .iter()
                        .map(|address| PostalAddressReading {
                            label: optional(&address.label),
                            street: full(&address.street),
                            sub_locality: full(&address.sub_locality),
                            city: full(&address.city),
                            sub_administrative_area: full(&address.sub_administrative_area),
                            state: full(&address.region),
                            postal_code: full(&address.postal_code),
                            country: full(&address.country),
                            iso_country_code: full(&address.country_code),
                        })
                        .collect()
                }),
            }))
        }
        _ => Err(ChangeRefusal::InvalidRequest),
    }
}

fn full(text: &Text) -> String {
    text.as_str().to_owned()
}

fn optional(text: &Text) -> Option<String> {
    (!text.as_str().is_empty()).then(|| full(text))
}

fn nullable(field: &NullableField<String>, value: &Text) -> Option<Option<String>> {
    (!matches!(field, NullableField::Absent)).then(|| optional(value))
}

fn labeled(values: &[LabeledValue]) -> Vec<LabeledReading> {
    values
        .iter()
        .map(|entry| LabeledReading {
            label: optional(&entry.label),
            value: full(&entry.value),
        })
        .collect()
}

fn seconds(ms: WholeSecondMs) -> f64 {
    ms.get() as f64 / 1000.0
}

fn source_zone(zone: Option<&str>) -> InspectResult<SourceTimeZone> {
    SourceTimeZone::from_iana_name(zone).map_err(|_| ChangeRefusal::NotSaved)
}

/// Date components can't express the second of two equal wall-clock times when
/// a clock change repeats an hour. Such a due time would read back an hour
/// earlier, so refuse it before anything is saved.
fn due(values: &ReminderValues, zone: Option<&str>) -> InspectResult<Option<DueDateComponents>> {
    let due_ms = match values.due {
        ReminderDue::None => return Ok(None),
        ReminderDue::Instant { due_ms } => due_ms.get(),
        _ => return Err(ChangeRefusal::KindMismatch),
    };
    let local = source_zone(zone)?
        .local_datetime_at_ms(due_ms)
        .map_err(|_| ChangeRefusal::NotSaved)?;
    let part = |value: u32| isize::try_from(value).ok();
    let due = DueDateComponents {
        year: isize::try_from(local.year()).ok(),
        month: part(local.month()),
        day: part(local.day()),
        hour: part(local.hour()),
        minute: part(local.minute()),
        second: part(local.second()),
        nanosecond: None,
        time_zone: zone.map(str::to_owned),
    };
    match reminder_due(&due) {
        Ok(cerebellum_ability::time::ReminderDue::InstantMs(ms)) if ms == due_ms => Ok(Some(due)),
        _ => Err(ChangeRefusal::NotSaved),
    }
}

fn span(values: &EventValues, zone: Option<&str>) -> InspectResult<EventSpanWrite> {
    match &values.span {
        EventTiming::Timed { start_ms, end_ms } => Ok(EventSpanWrite {
            all_day: false,
            start_unix_seconds: seconds(*start_ms),
            end_unix_seconds: seconds(*end_ms),
        }),
        EventTiming::AllDay {
            start_date,
            end_date,
        } => {
            let zone = source_zone(zone)?;
            let first = |date: &str| {
                date.parse::<NaiveDate>()
                    .ok()
                    .and_then(|date| zone.first_instant_ms(date).ok())
                    .map(|ms| ms as f64 / 1000.0)
                    .ok_or(ChangeRefusal::NotSaved)
            };
            Ok(EventSpanWrite {
                all_day: true,
                start_unix_seconds: first(start_date)?,
                // The approved end date is exclusive. EventKit ends an all-day
                // event inside its last day, so stop one second before it.
                end_unix_seconds: first(end_date)? - 1.0,
            })
        }
    }
}
