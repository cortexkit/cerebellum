use std::cell::Cell;

use cerebellum_ability::{
    changes::decode,
    helper_server::pim_changes::{expected_result, InspectedSubject, Inspection, PlaceDisplay},
};
use cerebellum_macos::ability_store::{
    ContactNameDetails, EventReading, PostalAddressReading, ReminderReading,
};

use super::*;
use crate::{
    inspect::{
        event_kit, Access, ContactMembership, Destination, KnownBool, Place, ResolvedPlaceKind,
        Sharing, TargetStore,
    },
    ContactReading,
};

fn request(store: &str, action: &str, args: Value) -> Change {
    decode(
        &format!("@cortexkit/ability-{store}"),
        action,
        &serde_json::to_vec(&args).unwrap(),
    )
    .unwrap()
}

fn place(kind: ResolvedPlaceKind) -> Place {
    Place {
        id: "P".into(),
        name: "Place".into(),
        account: None,
        source: Some("owner".into()),
        kind,
        access: Access::Write,
        sharing: Sharing::Unknown,
    }
}

fn inspection(subject: InspectedSubject) -> Inspection {
    Inspection {
        store: TargetStore::Readable(vec![]),
        subject,
        place: PlaceDisplay {
            name: Text::new(Some("Place")),
            account: Text::new(None),
            name_unique: KnownBool::Unknown,
        },
        other_groups: Vec::new(),
    }
}

fn fake_read(
    change: &Change,
    expected: &ExpectedResult,
    before: Option<&NativeItem>,
    native_id: &str,
    value: Lookup,
) -> Value {
    let opens = Cell::new(0);
    let reads = Cell::new(0);
    let reply = verify_after_save(
        change,
        expected,
        before,
        native_id,
        || {
            opens.set(opens.get() + 1);
            Some(17)
        },
        |store, id| {
            assert_eq!(*store, 17);
            assert_eq!(id, native_id);
            reads.set(reads.get() + 1);
            value
        },
    );
    assert_eq!((opens.get(), reads.get()), (1, 1));
    serde_json::to_value(reply).unwrap()
}

fn reminder() -> ReminderDetails {
    ReminderDetails {
        reading: ReminderReading {
            identifier: "r".into(),
            calendar_identifier: Some("P".into()),
            title: "Task".into(),
            notes: None,
            due: None,
            completed: false,
            completed_unix_seconds: None,
        },
        recurring: false,
        modified_unix_seconds: None,
        alerts: vec![],
    }
}

fn reminder_change(
    action: &str,
    old: &ReminderDetails,
    patch: Option<Value>,
) -> (Change, ExpectedResult) {
    let revision = revisions::reminder_digest(old).unwrap();
    let mut args = json!({"list": "P", "id": "r", "revision": revision});
    if let Some(fields) = patch {
        args["fields"] = fields;
    }
    let change = request("reminders", action, args);
    let approved =
        inspection(event_kit::reminder_subject(&place(ResolvedPlaceKind::List), "r", old).unwrap());
    let expected = expected_result(&change, &approved).unwrap();
    (change, expected)
}

#[test]
fn completion_and_reopening_verify_date_state_and_preservation() {
    for (action, was_done, new_date) in [
        ("reminders.complete", false, Some(77.0)),
        ("reminders.reopen", true, None),
    ] {
        let mut old = reminder();
        old.reading.completed = was_done;
        old.reading.completed_unix_seconds = was_done.then_some(42.0);
        let (change, expected) = reminder_change(action, &old, None);
        let before = NativeItem::Reminder(Box::new(old));
        for (date, changed_title, succeeds) in [
            (new_date, false, true),
            (if was_done { Some(77.0) } else { None }, false, false),
            (new_date, true, false),
        ] {
            let mut after = reminder();
            after.reading.completed = !was_done;
            after.reading.completed_unix_seconds = date;
            after.modified_unix_seconds = Some(88.0);
            if changed_title {
                after.reading.title = "Not approved".into();
            }
            let revision = revisions::reminder_digest(&after).unwrap();
            let observed = fake_read(
                &change,
                &expected,
                Some(&before),
                "r",
                Lookup::Found(NativeItem::Reminder(Box::new(after))),
            );
            assert_eq!(
                observed,
                if succeeds {
                    json!({"status":"done", "id":"r", "revision": revision})
                } else {
                    json!({"status":"unknown"})
                }
            );
        }
    }
}

fn due(second: isize) -> DueDateComponents {
    DueDateComponents {
        year: Some(1970),
        month: Some(1),
        day: Some(1),
        hour: Some(0),
        minute: Some(0),
        second: Some(second),
        nanosecond: Some(0),
        time_zone: Some("UTC".into()),
    }
}

fn alarm_at(seconds: f64) -> AlertReading {
    AlertReading {
        absolute_unix_seconds: Some(seconds),
        relative_seconds: 0.0,
        location: None,
        proximity: 0,
        kind: 0,
        email_address: None,
        sound_name: None,
    }
}

#[test]
fn reminder_readback_allows_exact_alert_moves_and_removals_only() {
    for clear in [false, true] {
        let mut old = reminder();
        old.reading.due = Some(due(1));
        old.alerts = vec![alarm_at(1.0), alarm_at(1.25)];
        let (change, expected) = reminder_change(
            "reminders.edit",
            &old,
            Some(json!({"due_ms": if clear { Value::Null } else { json!(5123) }})),
        );
        let before = NativeItem::Reminder(Box::new(old));
        for change_other_alert in [false, true] {
            let mut after = reminder();
            after.modified_unix_seconds = Some(99.0);
            after
                .alerts
                .push(alarm_at(if change_other_alert { 1.5 } else { 1.25 }));
            if !clear {
                after.reading.due = Some(due(5));
                after.alerts.push(alarm_at(5.0));
            }
            let reply = fake_read(
                &change,
                &expected,
                Some(&before),
                "r",
                Lookup::Found(NativeItem::Reminder(Box::new(after))),
            );
            assert_eq!(
                reply["status"],
                if change_other_alert {
                    "unknown"
                } else {
                    "done"
                }
            );
        }
    }
}

#[test]
fn create_reports_default_alert_but_not_unexpected_content_and_delete_requires_absence() {
    let change = request(
        "reminders",
        "reminders.create",
        json!({"list":"P", "fields":{"title":"Task"}}),
    );
    let proposed = expected_result(
        &change,
        &inspection(InspectedSubject::Create {
            destination: Destination::Reminders,
        }),
    )
    .unwrap();
    for (notes, status) in [(Some(""), "done"), (Some("not requested"), "unknown")] {
        let mut after = reminder();
        after.reading.notes = notes.map(str::to_owned);
        after.alerts.push(alarm_at(25.0));
        after.modified_unix_seconds = Some(12.0);
        let reply = fake_read(
            &change,
            &proposed,
            None,
            "r",
            Lookup::Found(NativeItem::Reminder(Box::new(after))),
        );
        assert_eq!(reply["status"], status);
        if status == "done" {
            assert_eq!(reply["added_alerts"], true);
        }
    }
    assert_eq!(
        fake_read(&change, &proposed, None, "r", Lookup::NotFound)["status"],
        "unknown"
    );
    let (delete, proposed) = reminder_change("reminders.delete", &reminder(), None);
    assert_eq!(
        fake_read(&delete, &proposed, None, "r", Lookup::NotFound),
        json!({"status":"done","id":"r"})
    );
    for miss in [
        Lookup::Unreadable,
        Lookup::Found(NativeItem::Reminder(Box::new(reminder()))),
    ] {
        assert_eq!(
            fake_read(&delete, &proposed, None, "r", miss)["status"],
            "unknown"
        );
    }
}

fn event() -> EventDetails {
    EventDetails {
        reading: EventReading {
            event_identifier: Some("series".into()),
            calendar_identifier: Some("P".into()),
            title: "Event".into(),
            start_unix_seconds: 10.0,
            end_unix_seconds: 20.0,
            occurrence_unix_seconds: Some(10.0),
            all_day: false,
            has_recurrence_rules: false,
            detached: false,
            location: Some("Room".into()),
            notes: None,
        },
        item_identifier: "native-before".into(),
        modified_unix_seconds: None,
        time_zone: Some("UTC".into()),
        organizer: None,
        invitees: vec![],
        alerts: vec![alarm_at(5.0)],
        structured_location: Some(StructuredLocationReading {
            title: Some("Room".into()),
            radius: 5.0,
            coordinates: Some((41.5, 29.25)),
        }),
    }
}

#[test]
fn event_time_and_location_edit_accepts_new_id_but_no_other_native_change() {
    let zone = SourceTimeZone::from_iana_name(Some("UTC")).unwrap();
    let old = event();
    let old_id = occurrence_id("series", 10_000).unwrap();
    let change = request(
        "calendar",
        "events.edit",
        json!({
            "calendar":"P", "id":old_id, "revision":revisions::event_digest(&old).unwrap(),
            "fields":{"start_ms":30050, "end_ms":40090, "location":"New place"}
        }),
    );
    let approved = inspection(
        event_kit::event_subject(&place(ResolvedPlaceKind::Calendar), &old_id, &old, zone).unwrap(),
    );
    let expected = expected_result(&change, &approved).unwrap();
    let before = NativeItem::Event {
        details: Box::new(old),
        zone,
    };
    for different in [
        "no",
        "picked place",
        "unshown alert property",
        "map retained",
        "time zone",
    ] {
        let mut after = event();
        after.reading.start_unix_seconds = 30.0;
        after.reading.end_unix_seconds = 40.0;
        after.reading.occurrence_unix_seconds = Some(30.0);
        after.reading.event_identifier = Some("new-series".into());
        after.reading.location = Some("New place".into());
        after.item_identifier = "native-after".into();
        after.modified_unix_seconds = Some(51.0);
        if different != "map retained" {
            after.structured_location = None;
        }
        match different {
            "picked place" => after.reading.calendar_identifier = Some("Other".into()),
            "unshown alert property" => after.alerts[0].sound_name = Some("different".into()),
            "time zone" => after.time_zone = Some("Europe/Paris".into()),
            _ => {}
        }
        let revision = revisions::event_digest(&after).unwrap();
        let reply = fake_read(
            &change,
            &expected,
            Some(&before),
            "native-after",
            Lookup::Found(NativeItem::Event {
                details: Box::new(after),
                zone,
            }),
        );
        assert_eq!(
            reply,
            if different == "no" {
                json!({"status":"done", "id":occurrence_id("new-series", 30_000).unwrap(), "revision":revision})
            } else {
                json!({"status":"unknown"})
            }
        );
    }
}

fn contact(street: &str, code: &str) -> ContactDetails {
    ContactDetails {
        reading: ContactReading {
            identifier: "c".into(),
            given_name: "Name".into(),
            family_name: String::new(),
            organization_name: String::new(),
            phones: vec![],
            emails: vec![],
        },
        names: ContactNameDetails::default(),
        addresses: vec![PostalAddressReading {
            label: None,
            street: street.into(),
            sub_locality: String::new(),
            city: String::new(),
            sub_administrative_area: String::new(),
            state: String::new(),
            postal_code: String::new(),
            country: "Canada".into(),
            iso_country_code: code.into(),
        }],
    }
}

fn contact_location() -> ContactLocation {
    ContactLocation {
        owning_account: "owner".into(),
        memberships: vec![ContactMembership {
            id: "P".into(),
            kind: ResolvedPlaceKind::ContactGroup,
        }],
    }
}

#[test]
fn contact_readback_verifies_country_codes_and_all_memberships() {
    use crate::inspect::{ContactFacts, FreshTarget, TargetDetails};

    let old = contact("Old", "CA");
    let location = contact_location();
    let revision = revisions::contact_digest(&old, &BTreeSet::from(["owner".into(), "P".into()]));
    let change = request(
        "contacts",
        "contacts.edit",
        json!({"group":"P", "id":"c", "revision":revision, "fields":{"addresses":[{
            "label":null, "street":"New", "city":"", "region":"", "postal_code":"", "country":"Canada"
        }]}}),
    );
    let values = contact_values(&old, &location);
    let approved = inspection(InspectedSubject::Existing {
        fresh: Box::new(FreshTarget {
            place: "P".into(),
            item: "c".into(),
            revision,
            complete: KnownBool::Yes,
            details: TargetDetails::Contacts(ContactFacts {
                location: Some(location.clone()),
                linked: LinkedContacts::AllInScope,
                names: None,
                postal: crate::inspect::PostalFacts {
                    revision_covers_addresses: KnownBool::Yes,
                    current_addresses_displayable: KnownBool::Yes,
                    replacement_preserves_other_content: KnownBool::Yes,
                },
            }),
        }),
        before: Box::new(ItemValues::Contact(Box::new(values))),
    });
    let expected = expected_result(&change, &approved).unwrap();
    let before = NativeItem::Contact {
        details: Box::new(old),
        location,
        linked: LinkedContacts::AllInScope,
    };
    for (code, extra_membership, status) in [
        ("CA", false, "done"),
        ("", false, "unknown"),
        ("CA", true, "unknown"),
    ] {
        let mut location = contact_location();
        if extra_membership {
            location.memberships.push(ContactMembership {
                id: "Other".into(),
                kind: ResolvedPlaceKind::ContactGroup,
            });
        }
        let reply = fake_read(
            &change,
            &expected,
            Some(&before),
            "c",
            Lookup::Found(NativeItem::Contact {
                details: Box::new(contact("New", code)),
                location,
                linked: LinkedContacts::AllInScope,
            }),
        );
        assert_eq!(reply["status"], status);
    }
}
