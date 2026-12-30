//! Post-save verification over complete native readings, without a write API.
//!
//! What iCloud, Google or Exchange accounts do to an item after it was saved,
//! such as adding an alert, is not verified: this compares only what the
//! frameworks report on this computer right after the save.

use std::collections::BTreeSet;

use cerebellum_ability::{
    changes::{Change, ChangeData, NullableField, Operation},
    helper_server::pim_changes::{
        matching_values, move_due_alert, ApplyReply, ExpectedResult, ItemValues, Text,
    },
    time::SourceTimeZone,
};
use cerebellum_macos::ability_store::{
    AlertReading, ContactDetails, DueDateComponents, EventDetails, ParticipantReading,
    ReminderDetails, StructuredLocationReading,
};
use serde_json::{json, Value};

use super::{
    contacts::contact_values,
    event_kit::{alert_at_due, due_instant, event_values, reminder_values},
    ContactLocation, LinkedContacts,
};
use crate::{event_identity, occurrence_id, revisions};

/// A full reading from one framework object, not a paged or formatted item.
pub enum NativeItem {
    Event {
        details: Box<EventDetails>,
        zone: SourceTimeZone,
    },
    Reminder(Box<ReminderDetails>),
    Contact {
        details: Box<ContactDetails>,
        location: ContactLocation,
        linked: LinkedContacts,
    },
}

pub enum Lookup {
    Found(NativeItem),
    /// A successful lookup proved the item absent from the store, not merely
    /// absent from the picked place. A partial lookup cannot return this.
    NotFound,
    Unreadable,
}

/// Call exactly once after the framework confirmed the save or removal. Open
/// a new framework store in `open`; `lookup` reads by the framework identifier
/// from the saved/removed object (`framework_id`), never by the request's id
/// or the old occurrence id. `before` is the complete reading of the object
/// revalidated before mutation and is required for edits, complete and reopen.
///
/// A matching complete reading returns `Done` with its current public id and
/// revision. A different, partial or unreadable reading returns `Unknown`.
/// A successful miss is `Done` only for confirmed deletion; it returns the
/// deleted public id without a revision. A miss for any other operation, or
/// finding an item after deletion, is `Unknown`. Nothing here can retry a save.
pub fn verify_after_save<S>(
    change: &Change,
    expected: &ExpectedResult,
    before: Option<&NativeItem>,
    framework_id: &str,
    open: impl FnOnce() -> Option<S>,
    lookup: impl FnOnce(&S, &str) -> Lookup,
) -> ApplyReply {
    if framework_id.trim().is_empty() {
        return ApplyReply::Unknown;
    }
    let Some(store) = open() else {
        return ApplyReply::Unknown;
    };
    let found = lookup(&store, framework_id);
    match (expected, found) {
        (ExpectedResult::Deleted, Lookup::NotFound)
            if matches!(
                change.operation(),
                Operation::EventsDelete | Operation::RemindersDelete | Operation::ContactsDelete
            ) =>
        {
            let Some(item) = change.existing() else {
                return ApplyReply::Unknown;
            };
            ApplyReply::Done {
                id: item.id.clone(),
                revision: None,
                added_alerts: false,
            }
        }
        (ExpectedResult::Present { values }, Lookup::Found(after)) => {
            verified_item(change, values, before, framework_id, &after)
                .unwrap_or(ApplyReply::Unknown)
        }
        _ => ApplyReply::Unknown,
    }
}

fn verified_item(
    change: &Change,
    expected: &ItemValues,
    before: Option<&NativeItem>,
    framework_id: &str,
    after: &NativeItem,
) -> Option<ApplyReply> {
    use Operation::*;
    let (observed, id, revision) = match (change.operation(), before, after) {
        (EventsCreate | EventsEdit, before, NativeItem::Event { details, zone }) => {
            let event = &details.reading;
            if details.item_identifier != framework_id
                || event.calendar_identifier.as_deref() != Some(change.place())
            {
                return None;
            }
            let (facts, values) = event_values(details, *zone).ok()?;
            match (change.operation(), before) {
                (EventsCreate, None)
                    if !event.has_recurrence_rules
                        && !event.detached
                        && facts.role == super::EventRole::Organizer => {}
                (EventsEdit, Some(NativeItem::Event { details: old, .. }))
                    if event_preserved(change, old, details) => {}
                _ => return None,
            }
            let (series, original) = event_identity(event)?;
            (
                ItemValues::Event(values),
                occurrence_id(series, original).ok()?,
                revisions::event_digest(details)?,
            )
        }
        (
            RemindersCreate | RemindersEdit | RemindersComplete | RemindersReopen,
            before,
            NativeItem::Reminder(details),
        ) => {
            let reminder = &details.reading;
            if reminder.identifier != framework_id
                || reminder.calendar_identifier.as_deref() != Some(change.place())
            {
                return None;
            }
            match (change.operation(), before) {
                (RemindersCreate, None) if !details.recurring => {}
                (
                    RemindersEdit | RemindersComplete | RemindersReopen,
                    Some(NativeItem::Reminder(old)),
                ) if reminder_preserved(change, old, details) => {}
                _ => return None,
            }
            let (_, values) = reminder_values(details).ok()?;
            (
                ItemValues::Reminder(values),
                reminder.identifier.clone(),
                revisions::reminder_digest(details)?,
            )
        }
        (
            ContactsCreate | ContactsEdit,
            before,
            NativeItem::Contact {
                details,
                location,
                linked,
            },
        ) => {
            let id = &details.reading.identifier;
            let places: BTreeSet<_> = std::iter::once(location.owning_account.clone())
                .chain(location.memberships.iter().map(|member| member.id.clone()))
                .collect();
            if id != framework_id
                || !places.contains(change.place())
                || *linked != LinkedContacts::AllInScope
                || location.owning_account.trim().is_empty()
                || places.len() != 1 + location.memberships.len()
                || location
                    .memberships
                    .iter()
                    .any(|member| member.kind != super::ResolvedPlaceKind::ContactGroup)
            {
                return None;
            }
            match (change.operation(), before) {
                (ContactsCreate, None) => {}
                (ContactsEdit, Some(NativeItem::Contact { details: old, .. }))
                    if old.reading.identifier == *id => {}
                _ => return None,
            }
            // All native contact fields used for the revision are in the
            // projection, including the owning account and every group.
            (
                ItemValues::Contact(Box::new(contact_values(details, location))),
                id.clone(),
                revisions::contact_digest(details, &places),
            )
        }
        _ => return None,
    };
    let added_alerts = matching_values(change, expected, observed)?;
    Some(ApplyReply::Done {
        id,
        revision: Some(revision),
        added_alerts,
    })
}

fn event_preserved(change: &Change, old: &EventDetails, after: &EventDetails) -> bool {
    let ChangeData::Events(fields) = change.data() else {
        return false;
    };
    let (a, b) = (&old.reading, &after.reading);
    a.has_recurrence_rules == b.has_recurrence_rules
        && a.detached == b.detached
        && old.time_zone == after.time_zone
        && old.organizer.as_ref().map(participant) == after.organizer.as_ref().map(participant)
        && ordered(old.invitees.iter().map(participant))
            == ordered(after.invitees.iter().map(participant))
        && ordered(
            old.alerts
                .iter()
                .map(|alert| alarm(alert, alert.absolute_unix_seconds)),
        ) == ordered(
            after
                .alerts
                .iter()
                .map(|alert| alarm(alert, alert.absolute_unix_seconds)),
        )
        && (fields.span.is_some()
            || (old.item_identifier == after.item_identifier
                && a.event_identifier == b.event_identifier
                && a.start_unix_seconds.to_bits() == b.start_unix_seconds.to_bits()
                && a.end_unix_seconds.to_bits() == b.end_unix_seconds.to_bits()
                && a.occurrence_unix_seconds.map(f64::to_bits)
                    == b.occurrence_unix_seconds.map(f64::to_bits)))
        && (!matches!(fields.location, NullableField::Absent)
            || old.structured_location.as_ref().map(location)
                == after.structured_location.as_ref().map(location))
}

fn reminder_preserved(change: &Change, old: &ReminderDetails, after: &ReminderDetails) -> bool {
    let (a, b) = (&old.reading, &after.reading);
    if a.identifier != b.identifier || old.recurring != after.recurring {
        return false;
    }
    if change.operation() == Operation::RemindersEdit
        && a.completed_unix_seconds.map(f64::to_bits) != b.completed_unix_seconds.map(f64::to_bits)
    {
        return false;
    }
    let fields = match change.data() {
        ChangeData::Reminders(fields) if !matches!(fields.due_ms, NullableField::Absent) => {
            Some(fields)
        }
        _ => None,
    };
    if fields.is_none() && a.due.as_ref().map(due_components) != b.due.as_ref().map(due_components)
    {
        return false;
    }
    let old_due = due_instant(old);
    let mut expected = Vec::new();
    for alert in &old.alerts {
        let seconds = if let Some(fields) = fields {
            match move_due_alert(fields, alert_at_due(alert, old_due)) {
                Ok(NullableField::Absent) => alert.absolute_unix_seconds,
                Ok(NullableField::Set(ms)) => Some(ms.get() as f64 / 1000.0),
                Ok(NullableField::Clear) => continue,
                Err(_) => return false,
            }
        } else {
            alert.absolute_unix_seconds
        };
        expected.push(alarm(alert, seconds));
    }
    ordered(expected)
        == ordered(
            after
                .alerts
                .iter()
                .map(|alert| alarm(alert, alert.absolute_unix_seconds)),
        )
}

fn due_components(due: &DueDateComponents) -> Value {
    json!([
        due.year,
        due.month,
        due.day,
        due.hour,
        due.minute,
        due.second,
        due.nanosecond,
        due.time_zone
    ])
}

fn participant(person: &ParticipantReading) -> Value {
    json!([
        Text::new(Some(&person.url)),
        Text::new(person.name.as_deref()),
        person.role,
        person.status,
        person.kind,
        person.current_user
    ])
}

fn location(value: &StructuredLocationReading) -> Value {
    json!([
        Text::new(value.title.as_deref()),
        value.radius.to_bits(),
        value.coordinates.map(|(a, b)| [a.to_bits(), b.to_bits()]),
    ])
}

fn alarm(alert: &AlertReading, seconds: Option<f64>) -> Value {
    json!([
        seconds.map(f64::to_bits),
        alert.relative_seconds.to_bits(),
        alert.location.as_ref().map(location),
        alert.proximity,
        alert.kind,
        Text::new(alert.email_address.as_deref()),
        Text::new(alert.sound_name.as_deref())
    ])
}

fn ordered(values: impl IntoIterator<Item = Value>) -> Vec<Value> {
    let mut values: Vec<_> = values.into_iter().collect();
    values.sort_by_cached_key(Value::to_string);
    values
}

#[cfg(test)]
mod tests;
