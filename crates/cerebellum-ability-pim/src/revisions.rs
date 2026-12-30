use std::collections::{BTreeMap, BTreeSet};

use cerebellum_ability::{page::build_organizer_page, pim_revision};
use cerebellum_macos::ability_store::{
    AlertReading, ContactDetails, EventDetails, MembershipPlace, ParticipantReading,
    ReminderDetails, StructuredLocationReading,
};
use serde_json::json;

use super::*;
use crate::framework::EventOccurrence;

type Revisions = BTreeMap<String, String>;

pub(super) fn reply(
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
    originals: Vec<Item>,
    fetch: impl FnOnce(&[&Item]) -> Revisions,
) -> Result<Value> {
    let get = args.as_json()["id"].is_string();
    let mut by_id = BTreeMap::new();
    for item in &originals {
        // An ambiguous identity must not authorize a change to either item.
        by_id
            .entry(item.id())
            .and_modify(|entry| *entry = None)
            .or_insert(Some(item));
    }
    let tagged = || originals.iter().cloned().map(TaggedItem::from_item);
    let (page, next_cursor) = if get {
        let item = scoped_get(scope, tagged().next())
            .map_err(|_| FAILED)?
            .ok_or(NOT_FOUND)?;
        (vec![item], None)
    } else {
        let page = build_organizer_page(op, args, scope, tagged()).map_err(|_| FAILED)?;
        (page.items, page.next_cursor)
    };
    let selected: Vec<_> = page.iter().filter_map(|item| by_id[item.id()]).collect();
    let revisions = if selected.is_empty() {
        BTreeMap::new()
    } else {
        fetch(&selected)
    };
    let mut items = page
        .into_iter()
        .map(|item| {
            let mut value = serde_json::to_value(&item).map_err(|_| FAILED)?;
            if let Some(revision) = revisions.get(item.id()) {
                value["revision"] = json!(revision);
            }
            Ok(value)
        })
        .collect::<Result<Vec<_>>>()?;
    if get {
        Ok(json!({"item": items.pop().expect("one get item")}))
    } else {
        let mut value = json!({"items":items});
        if let Some(cursor) = next_cursor {
            value["next_cursor"] = json!(cursor);
        }
        Ok(value)
    }
}

pub(super) trait Occurrence {
    fn reading(&self) -> EventReading;
    fn details(&self) -> Option<EventDetails>;
}

impl Occurrence for EventOccurrence<'_> {
    fn reading(&self) -> EventReading {
        self.reading()
    }

    fn details(&self) -> Option<EventDetails> {
        self.details()
    }
}

pub(super) fn event_reply<T: Occurrence>(
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
    zone: SourceTimeZone,
    bounds: (i64, i64),
    query: impl FnOnce(i64, i64) -> Vec<T>,
) -> Result<Value> {
    let mut handles = BTreeMap::new();
    let track = |event: T| {
        let reading = event.reading();
        if let Some(id) =
            event_identity(&reading).and_then(|(series, start)| occurrence_id(series, start).ok())
        {
            handles.insert((id, reading.calendar_identifier.clone()), event);
        }
        reading
    };
    let (originals, omitted) = event_items(op, args, scope, zone, bounds, |from, to| {
        query(from, to).into_iter().map(track)
    })?;
    let mut reply = reply(op, args, scope, originals, |page| {
        page.iter()
            .filter_map(|&original| {
                let Item::Event(item) = original else {
                    return None;
                };
                let details = handles
                    .get(&(item.id.clone(), Some(item.calendar.clone())))?
                    .details()?;
                event_revision(original, zone, details).map(|revision| (item.id.clone(), revision))
            })
            .collect()
    })?;
    if omitted != 0 {
        reply["omitted"] = json!(omitted);
    }
    Ok(reply)
}

fn event_revision(original: &Item, zone: SourceTimeZone, details: EventDetails) -> Option<String> {
    let revision = event_digest(&details)?;
    let (series, start) = event_identity(&details.reading)?;
    let id = occurrence_id(series, start).ok()?;
    let calendar = details.reading.calendar_identifier.clone()?;
    let projected = project_event(details.reading, zone, calendar, id).ok()?;
    (&projected == original).then_some(revision)
}

pub(super) fn reminder_reply(
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
    zone: SourceTimeZone,
    readings: impl IntoIterator<Item = ReminderReading>,
    detail: impl Fn(&str) -> Option<ReminderDetails>,
) -> Result<Value> {
    let originals = reminder_items(args, scope, zone, readings)?;
    reply(op, args, scope, originals, |page| {
        page.iter()
            .filter_map(|&original| {
                reminder_revision(original, zone, detail(original.id())?)
                    .map(|revision| (original.id().to_owned(), revision))
            })
            .collect()
    })
}

fn reminder_revision(
    original: &Item,
    zone: SourceTimeZone,
    details: ReminderDetails,
) -> Option<String> {
    let revision = reminder_digest(&details)?;
    let list = details.reading.calendar_identifier.clone()?;
    let projected = project_reminder(details.reading, zone, list).ok()?;
    (&projected == original).then_some(revision)
}

pub(super) fn contact_revisions(
    source: &impl ContactSource,
    places: &[String],
    scope: &BoundScope,
    page: &[&Item],
) -> Revisions {
    let mut memberships: BTreeMap<_, BTreeSet<String>> = page
        .iter()
        .map(|item| (item.id(), BTreeSet::new()))
        .collect();
    for place in places {
        let membership_place = if let Some(raw) = place.strip_prefix("g:") {
            MembershipPlace::Group(raw)
        } else if let Some(raw) = place.strip_prefix("a:") {
            MembershipPlace::Account(raw)
        } else {
            return Revisions::new();
        };
        let Ok(ids) = source.member_ids(membership_place) else {
            // Failure in any place could hide a membership of any page item.
            return Revisions::new();
        };
        for id in ids {
            if let Some(places) = memberships.get_mut(id.as_str()) {
                places.insert(place.clone());
            }
        }
    }
    let eligible: BTreeMap<_, _> = page
        .iter()
        .filter_map(|&original| {
            let Item::Contact(contact) = original else {
                return None;
            };
            let places = &memberships[contact.id.as_str()];
            let picked: Vec<_> = places.intersection(scope.ids()).cloned().collect();
            (picked == contact.groups
                && places.iter().filter(|id| id.starts_with("a:")).count() == 1)
                .then_some((contact.id.as_str(), (contact, places)))
        })
        .collect();
    if eligible.is_empty() {
        return Revisions::new();
    }
    let Ok(details) = source.details(&eligible.keys().copied().collect::<Vec<_>>()) else {
        return Revisions::new();
    };
    let mut seen = BTreeSet::new();
    let mut revisions = Revisions::new();
    for details in details {
        let id = details.reading.identifier.as_str();
        let Some(&(original, places)) = eligible.get(id) else {
            continue;
        };
        if !seen.insert(id.to_owned()) {
            revisions.remove(id);
            continue;
        }
        let revision = contact_digest(&details, places);
        let mut fresh = project_contact(details.reading);
        fresh.groups = places.intersection(scope.ids()).cloned().collect();
        if same_contact(original, &fresh) {
            revisions.insert(fresh.id, revision);
        }
    }
    revisions
}

fn same_contact(original: &Contact, fresh: &Contact) -> bool {
    // Compare the full labeled values before reply truncation, including
    // duplicates. Keep their original display order in the reply.
    let compare = |contact: &Contact| {
        let mut contact = contact.clone();
        for values in [&mut contact.emails, &mut contact.phones] {
            values.sort_unstable_by(|a, b| (&a.label, &a.value).cmp(&(&b.label, &b.value)));
        }
        contact
    };
    compare(original) == compare(fresh)
}

pub(super) fn event_digest(details: &EventDetails) -> Option<String> {
    let event = &details.reading;
    let (series, start) = event_identity(event)?;
    let places = BTreeSet::from([event.calendar_identifier.clone()?]);
    let fields = json!([
        details.item_identifier,
        event.title,
        event.start_unix_seconds.to_bits(),
        event.end_unix_seconds.to_bits(),
        event.occurrence_unix_seconds.map(f64::to_bits),
        details.time_zone,
        event.all_day,
        event.has_recurrence_rules,
        event.detached,
        event.location,
        event.notes,
        details.organizer.as_ref().map(participant),
        unordered(&details.invitees, participant),
        unordered(&details.alerts, alert),
        details.structured_location.as_ref().map(location),
    ]);
    Some(pim_revision::digest(
        Token::Calendar,
        &occurrence_id(series, start).ok()?,
        &places,
        details.modified_unix_seconds,
        fields,
    ))
}

pub(super) fn reminder_digest(details: &ReminderDetails) -> Option<String> {
    let reminder = &details.reading;
    let places = BTreeSet::from([reminder.calendar_identifier.clone()?]);
    let due = reminder.due.as_ref().map(|due| {
        json!([
            due.year,
            due.month,
            due.day,
            due.hour,
            due.minute,
            due.second,
            due.nanosecond,
            due.time_zone,
        ])
    });
    let fields = json!([
        reminder.title,
        reminder.notes,
        due,
        reminder.completed,
        reminder.completed_unix_seconds.map(f64::to_bits),
        details.recurring,
        unordered(&details.alerts, alert),
    ]);
    Some(pim_revision::digest(
        Token::Reminders,
        &reminder.identifier,
        &places,
        details.modified_unix_seconds,
        fields,
    ))
}

pub(super) fn contact_digest(details: &ContactDetails, places: &BTreeSet<String>) -> String {
    let contact = &details.reading;
    let names = &details.names;
    let fields = json!([
        contact.given_name,
        contact.family_name,
        contact.organization_name,
        names.prefix,
        names.middle,
        names.previous_family,
        names.suffix,
        names.nickname,
        names.phonetic_given,
        names.phonetic_middle,
        names.phonetic_family,
        names.phonetic_organization,
        unordered(&contact.emails, labeled_value),
        unordered(&contact.phones, labeled_value),
        unordered(&details.addresses, |address| json!([
            address.label,
            address.street,
            address.sub_locality,
            address.city,
            address.sub_administrative_area,
            address.state,
            address.postal_code,
            address.country,
            address.iso_country_code,
        ])),
    ]);
    // Contacts has no native modification date.
    pim_revision::digest(Token::Contacts, &contact.identifier, places, None, fields)
}

fn unordered<T>(values: &[T], encode: impl Fn(&T) -> Value) -> Vec<Value> {
    let mut values: Vec<_> = values.iter().map(encode).collect();
    values.sort_by_cached_key(Value::to_string);
    values
}

fn labeled_value(value: &LabeledReading) -> Value {
    json!([value.label, value.value])
}

fn participant(person: &ParticipantReading) -> Value {
    json!([
        person.url,
        person.name,
        person.role,
        person.status,
        person.kind,
        person.current_user
    ])
}

fn location(value: &StructuredLocationReading) -> Value {
    json!([
        value.title,
        value.radius.to_bits(),
        value.coordinates.map(|(a, b)| [a.to_bits(), b.to_bits()]),
    ])
}

fn alert(value: &AlertReading) -> Value {
    json!([
        value.absolute_unix_seconds.map(f64::to_bits),
        value.relative_seconds.to_bits(),
        value.location.as_ref().map(location),
        value.proximity,
        value.kind,
        value.email_address,
        value.sound_name,
    ])
}

#[cfg(test)]
mod tests;
