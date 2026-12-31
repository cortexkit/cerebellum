use super::*;
use crate::changes::{
    ChangeData, ContactFields, EventFields, EventSpan, NullableField, Operation, Refuse,
    ReminderFields,
};
use std::collections::BTreeMap;

/// Project the single result used by the approval preview and by readback.
/// Call this with the inspection used for target validation; the projection
/// does not authorize the change or substitute for validating the target.
pub fn expected_result(change: &Change, inspection: &Inspection) -> Result<ExpectedResult, Refuse> {
    use Operation::*;
    let before = match (&inspection.subject, change.existing()) {
        (InspectedSubject::Existing { fresh, before }, Some(item)) => {
            if fresh.place != change.place()
                || fresh.item != item.id
                || fresh.revision != item.revision
            {
                return Err(Refuse::StaleRead);
            }
            if fresh.complete != target::KnownBool::Yes {
                return Err(Refuse::IncompleteTarget);
            }
            Some(before.as_ref())
        }
        (InspectedSubject::Create { .. }, None) => None,
        _ => return Err(Refuse::Projection),
    };
    let values = match (change.operation(), change.data(), before) {
        #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
        (NotesDelete, _, Some(ItemValues::Note(_))) => return Ok(ExpectedResult::Deleted),
        #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
        (NotesAppend | NotesEdit, _, Some(ItemValues::Note(values))) => {
            ItemValues::Note(values.clone())
        }
        #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
        (NotesCreate, ChangeData::Notes(fields), None)
            if matches!(
                inspection.subject,
                InspectedSubject::Create {
                    destination: target::Destination::Notes
                }
            ) =>
        {
            ItemValues::Note(NoteValues {
                title: Text::new(fields.title.as_deref()),
                change: NotePreview::Create {
                    body: Text::new(fields.body.as_deref()),
                },
            })
        }
        (RemindersDelete, _, Some(ItemValues::Reminder(_)))
        | (EventsDelete, _, Some(ItemValues::Event(_)))
        | (ContactsDelete, _, Some(ItemValues::Contact(_))) => return Ok(ExpectedResult::Deleted),
        (RemindersComplete | RemindersReopen, _, Some(ItemValues::Reminder(before))) => {
            let mut result = before.clone();
            result.done = change.operation() == RemindersComplete;
            result.completion = if result.done {
                CompletionDate::AssignedBySave
            } else {
                CompletionDate::None
            };
            ItemValues::Reminder(result)
        }
        (RemindersEdit, ChangeData::Reminders(fields), Some(ItemValues::Reminder(before))) => {
            ItemValues::Reminder(reminder(before.clone(), fields)?)
        }
        (RemindersCreate, ChangeData::Reminders(fields), None)
            if matches!(
                inspection.subject,
                InspectedSubject::Create {
                    destination: target::Destination::Reminders
                }
            ) =>
        {
            ItemValues::Reminder(reminder(
                ReminderValues {
                    title: empty(),
                    notes: empty(),
                    due: ReminderDue::None,
                    alerts: Vec::new(),
                    alerts_at_due: 0,
                    done: false,
                    completion: CompletionDate::None,
                },
                fields,
            )?)
        }
        (EventsEdit, ChangeData::Events(fields), Some(ItemValues::Event(before))) => {
            ItemValues::Event(event(before.clone(), fields)?)
        }
        (EventsCreate, ChangeData::Events(fields), None)
            if matches!(
                inspection.subject,
                InspectedSubject::Create {
                    destination: target::Destination::Events(Some(target::EventProjection {
                        recurring: target::KnownBool::No,
                        role: target::EventRole::Organizer,
                        invitees: target::KnownBool::No,
                    }))
                }
            ) =>
        {
            ItemValues::Event(EventValues {
                title: Text::new(fields.title.as_deref()),
                notes: text(&fields.notes, empty()),
                location: text(&fields.location, empty()),
                span: timing(fields.span.as_ref().ok_or(Refuse::Projection)?)?,
                original_start_ms: None,
                invitees: Vec::new(),
                alerts: Vec::new(),
                map_place: false,
            })
        }
        (ContactsEdit, ChangeData::Contacts(fields), Some(ItemValues::Contact(before))) => {
            ItemValues::Contact(Box::new(contact(*before.clone(), fields)?))
        }
        (ContactsCreate, ChangeData::Contacts(fields), None) => {
            ItemValues::Contact(Box::new(contact(new_contact(change, inspection)?, fields)?))
        }
        _ => return Err(Refuse::Projection),
    };
    Ok(ExpectedResult::Present {
        values: Box::new(values),
    })
}

fn empty() -> Text {
    Text::new(None)
}

fn text(patch: &NullableField<String>, before: Text) -> Text {
    match patch {
        NullableField::Absent => before,
        NullableField::Clear => empty(),
        NullableField::Set(value) => Text::new(Some(value)),
    }
}

fn second(ms: i64) -> Result<WholeSecondMs, Refuse> {
    WholeSecondMs::new(ms).ok_or(Refuse::Projection)
}

/// The due edit also moves or removes absolute alerts at precisely the old
/// due instant. The adapter supplies the exact match, not a rounded comparison.
pub fn move_due_alert(
    fields: &ReminderFields,
    exact_match: bool,
) -> Result<NullableField<WholeSecondMs>, Refuse> {
    match (&fields.due_ms, exact_match) {
        (NullableField::Set(ms), true) => Ok(NullableField::Set(second(*ms)?)),
        (NullableField::Clear, true) => Ok(NullableField::Clear),
        _ => Ok(NullableField::Absent),
    }
}

fn reminder(mut result: ReminderValues, fields: &ReminderFields) -> Result<ReminderValues, Refuse> {
    if let Some(title) = &fields.title {
        result.title = Text::new(Some(title));
    }
    result.notes = text(&fields.notes, result.notes);
    if matches!(fields.due_ms, NullableField::Absent) {
        return Ok(result);
    }
    let old = match result.due {
        ReminderDue::Instant { due_ms } => Some(due_ms),
        ReminderDue::None => None,
        _ => return Err(Refuse::DueKind),
    };
    let mut at_due = result.alerts_at_due;
    result.alerts = result
        .alerts
        .into_iter()
        .filter_map(|alert| {
            if at_due != 0 && matches!(alert, Alert::Absolute { at_ms } if Some(at_ms) == old) {
                at_due -= 1;
                match move_due_alert(fields, true) {
                    Ok(NullableField::Set(at_ms)) => Some(Ok(Alert::Absolute { at_ms })),
                    Ok(NullableField::Clear) => None,
                    Ok(NullableField::Absent) => Some(Ok(alert)),
                    Err(error) => Some(Err(error)),
                }
            } else {
                Some(Ok(alert))
            }
        })
        .collect::<Result<_, _>>()?;
    if at_due != 0 {
        return Err(Refuse::IncompleteTarget);
    }
    result.alerts_at_due = 0;
    result.due = match fields.due_ms {
        NullableField::Set(ms) => ReminderDue::Instant {
            due_ms: second(ms)?,
        },
        NullableField::Clear => ReminderDue::None,
        NullableField::Absent => unreachable!(),
    };
    canonicalize(&mut result.alerts);
    Ok(result)
}

fn timing(span: &EventSpan) -> Result<EventTiming, Refuse> {
    Ok(match span {
        EventSpan::Timed { start_ms, end_ms } => {
            let (start_ms, end_ms) = (second(*start_ms)?, second(*end_ms)?);
            if start_ms >= end_ms {
                return Err(Refuse::SpanKind);
            }
            EventTiming::Timed { start_ms, end_ms }
        }
        EventSpan::Date {
            start_date,
            end_date,
        } => EventTiming::AllDay {
            start_date: start_date.clone(),
            end_date: end_date.clone(),
        },
    })
}

fn event(mut result: EventValues, fields: &EventFields) -> Result<EventValues, Refuse> {
    if let Some(title) = &fields.title {
        result.title = Text::new(Some(title));
    }
    result.notes = text(&fields.notes, result.notes);
    if !matches!(fields.location, NullableField::Absent) {
        result.map_place = false;
        result.location = text(&fields.location, result.location);
    }
    if let Some(span) = &fields.span {
        let span = timing(span)?;
        if std::mem::discriminant(&span) != std::mem::discriminant(&result.span) {
            return Err(Refuse::SpanKind);
        }
        result.span = span;
        result.original_start_ms = None;
    }
    Ok(result)
}

fn new_contact(change: &Change, inspection: &Inspection) -> Result<ContactValues, Refuse> {
    let InspectedSubject::Create {
        destination:
            target::Destination::Contacts {
                owning_account: Some(owner),
                projected: Some(projected),
            },
    } = &inspection.subject
    else {
        return Err(Refuse::Projection);
    };
    if owner != &projected.owning_account
        || owner.trim().is_empty()
        || !match projected.memberships.as_slice() {
            [] => change.place() == owner,
            [group] => {
                group.kind == target::ResolvedPlaceKind::ContactGroup && group.id == change.place()
            }
            _ => false,
        }
    {
        return Err(Refuse::Projection);
    }
    Ok(ContactValues {
        name_prefix: empty(),
        given_name: empty(),
        middle_name: empty(),
        family_name: empty(),
        previous_family_name: empty(),
        name_suffix: empty(),
        nickname: empty(),
        phonetic_given_name: empty(),
        phonetic_middle_name: empty(),
        phonetic_family_name: empty(),
        organization: empty(),
        phonetic_organization: empty(),
        phones: Vec::new(),
        emails: Vec::new(),
        addresses: Vec::new(),
        account_id: owner.clone(),
        group_ids: projected
            .memberships
            .iter()
            .map(|group| group.id.clone())
            .collect(),
    })
}

fn contact(mut result: ContactValues, fields: &ContactFields) -> Result<ContactValues, Refuse> {
    result.given_name = text(&fields.given_name, result.given_name);
    result.family_name = text(&fields.family_name, result.family_name);
    result.organization = text(&fields.organization, result.organization);
    let labels = |values: &[changes::LabeledValueChange]| {
        values
            .iter()
            .map(|entry| LabeledValue {
                label: Text::new(entry.label.as_deref()),
                value: Text::new(Some(&entry.value)),
            })
            .collect::<Vec<_>>()
    };
    if let Some(phones) = &fields.phones {
        result.phones = labels(phones);
    }
    if let Some(emails) = &fields.emails {
        result.emails = labels(emails);
    }
    if let Some(addresses) = &fields.addresses {
        let mut codes = BTreeMap::new();
        for value in &result.addresses {
            let name = value.country.as_str();
            let code = value.country_code.as_str();
            if !value.sub_locality.as_str().is_empty()
                || !value.sub_administrative_area.as_str().is_empty()
                || (name.trim().is_empty() && !code.is_empty())
                || codes.insert(name, code).is_some_and(|old| old != code)
            {
                return Err(Refuse::PostalFacts);
            }
        }
        let value = |text: &str| Text::new(Some(text));
        result.addresses = addresses
            .iter()
            .map(|row| {
                let country = value(&row.country);
                let country_code = Text::new(codes.get(country.as_str()).copied());
                Address {
                    label: Text::new(row.label.as_deref()),
                    street: value(&row.street),
                    city: value(&row.city),
                    sub_locality: empty(),
                    region: value(&row.region),
                    sub_administrative_area: empty(),
                    postal_code: value(&row.postal_code),
                    country,
                    country_code,
                }
            })
            .collect();
    }
    Ok(result)
}

fn canonicalize<T: Serialize>(values: &mut [T]) {
    values.sort_by_cached_key(|value| {
        serde_json::to_string(value).expect("wire value is serializable")
    });
}

/// Compare fresh projected values to the approved result. `Some(true)` means
/// a create acquired native default alerts. The caller must separately check
/// the saved object's identity, places and native fields not shown in the approved result.
pub fn matching_values(
    change: &Change,
    expected: &ItemValues,
    observed: ItemValues,
) -> Option<bool> {
    let mut expected = expected.clone();
    let mut observed = observed;
    let create = change.operation().is_create();
    let mut added_alerts = false;
    match (&mut expected, &mut observed) {
        (ItemValues::Reminder(expected), ItemValues::Reminder(actual)) => {
            if matches!(expected.completion, CompletionDate::AssignedBySave) {
                if !matches!(actual.completion, CompletionDate::At { .. }) {
                    return None;
                }
                actual.completion = CompletionDate::AssignedBySave;
            }
            // This count helps project due edits, but other alerts can happen
            // to match the new due time too. Compare the resulting alerts instead.
            actual.alerts_at_due = expected.alerts_at_due;
            if create && expected.alerts.is_empty() {
                added_alerts = !actual.alerts.is_empty();
                actual.alerts.clear();
            }
            canonicalize(&mut expected.alerts);
            canonicalize(&mut actual.alerts);
        }
        (ItemValues::Event(expected), ItemValues::Event(actual)) => {
            if expected.original_start_ms.is_none() {
                actual.original_start_ms = None;
            }
            if create && expected.alerts.is_empty() {
                added_alerts = !actual.alerts.is_empty();
                actual.alerts.clear();
            }
            canonicalize(&mut expected.alerts);
            canonicalize(&mut actual.alerts);
            canonicalize(&mut expected.invitees);
            canonicalize(&mut actual.invitees);
        }
        (ItemValues::Contact(expected), ItemValues::Contact(actual)) => {
            for value in [expected, actual] {
                canonicalize(&mut value.phones);
                canonicalize(&mut value.emails);
                canonicalize(&mut value.addresses);
                value.group_ids.sort();
            }
        }
        _ => return None,
    }
    (expected == observed).then_some(added_alerts)
}

#[cfg(test)]
mod tests;
