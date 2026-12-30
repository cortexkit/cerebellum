use super::*;
use serde_json::json;

fn request(store: &str, action: &str, args: Value) -> Change {
    changes::decode(
        &format!("@cortexkit/ability-{store}"),
        action,
        &serde_json::to_vec(&args).unwrap(),
    )
    .unwrap()
}

fn inspection(subject: Value) -> Inspection {
    serde_json::from_value(json!({
        "store": {"readable": []}, "subject": subject,
        "place": {"name": "Picked", "account": "", "name_unique": "unknown"}
    }))
    .unwrap()
}

fn reminder_inspection(due: Value, count: usize) -> Inspection {
    inspection(json!({
        "kind": "existing",
        "fresh": { "place": "picked", "item": "r", "revision": "rev", "complete": "yes",
            "details": {"reminders": {"recurring": "no", "due": "instant"}} },
        "before": {"store": "reminder", "values": {
            "title": "Task", "notes": "a\r\nb\rc", "due": due, "alerts_at_due": count,
            "alerts": [{"kind": "absolute", "at_ms": 1000}, {"kind": "absolute", "at_ms": 1000},
                       {"kind": "relative", "offset_ms": -1000}],
            "done": false, "completion": {"kind": "none"}
        }}
    }))
}

#[test]
fn reminder_due_edit_moves_only_the_exact_alert_and_clear_leaves_the_rest() {
    let before = reminder_inspection(json!({"kind": "instant", "due_ms": 1000}), 1);
    for (due, expected_due, expected_alerts) in [
        (
            json!(5821),
            json!({"kind": "instant", "due_ms": 5000}),
            json!([
                {"kind": "absolute", "at_ms": 1000}, {"kind": "absolute", "at_ms": 5000}, {"kind": "relative", "offset_ms": -1000}
            ]),
        ),
        (
            Value::Null,
            json!({"kind": "none"}),
            json!([
                {"kind": "absolute", "at_ms": 1000}, {"kind": "relative", "offset_ms": -1000}
            ]),
        ),
    ] {
        let change = request(
            "reminders",
            "reminders.edit",
            json!({
                "list": "picked", "id": "r", "revision": "rev", "fields": {"due_ms": due}
            }),
        );
        let expected = serde_json::to_value(expected_result(&change, &before).unwrap()).unwrap();
        let result = &expected["values"]["values"];
        assert_eq!(result["due"], expected_due);
        assert_eq!(result["alerts"], expected_alerts);
        assert_eq!(result["notes"], "a\nb\nc");
    }
    let change = request(
        "reminders",
        "reminders.edit",
        json!({"list": "picked", "id": "r", "revision": "rev", "fields": {"due_ms": null}}),
    );
    for due in [
        json!({"kind": "date", "date": "2027-01-01"}),
        json!({"kind": "floating", "date": "2027-01-01", "hour": 12, "minute": 0, "second": 0}),
    ] {
        assert_eq!(
            expected_result(&change, &reminder_inspection(due, 0)).err(),
            Some(Refuse::DueKind)
        );
    }
}

#[test]
fn event_result_retains_exclusive_dates_and_requires_map_place_removal() {
    let change = request(
        "calendar",
        "events.edit",
        json!({
            "calendar": "picked", "id": "e", "revision": "rev", "fields": {"location": null,
            "start_date": "2027-03-14", "end_date": "2027-03-15"}
        }),
    );
    let before = inspection(json!({"kind": "existing",
        "fresh": { "place": "picked", "item": "e", "revision": "rev", "complete": "yes", "details": {"events": {
            "role": "organizer", "recurring": "no", "invitees": "no", "span_kind": "date"
        }} },
        "before": {"store": "event", "values": {
            "title": "Event", "notes": "", "location": "Place", "map_place": true,
            "span": {"kind": "all_day", "start_date": "2027-03-13", "end_date": "2027-03-14"},
            "original_start_ms": 1000, "invitees": [], "alerts": []
        }}
    }));
    let ExpectedResult::Present { values } = expected_result(&change, &before).unwrap() else {
        panic!()
    };
    let ItemValues::Event(expected) = *values.clone() else {
        panic!()
    };
    let span = serde_json::to_value(&expected.span).unwrap();
    assert_eq!(
        span,
        json!({"kind": "all_day", "start_date": "2027-03-14", "end_date": "2027-03-15"})
    );
    assert!(!expected.map_place);
    assert!(expected.location.as_str().is_empty());
    let mut actual = expected;
    actual.original_start_ms = WholeSecondMs::new(2000);
    assert_eq!(
        matching_values(&change, &values, ItemValues::Event(actual.clone())),
        Some(false)
    );
    actual.map_place = true;
    assert_eq!(
        matching_values(&change, &values, ItemValues::Event(actual)),
        None
    );
}

#[test]
fn timed_create_projects_whole_seconds_without_a_card() {
    let before = inspection(json!({"kind": "create", "destination": {"events": {
        "recurring": "no", "role": "organizer", "invitees": "no"
    }}}));
    let args =
        json!({"calendar": "picked", "fields": {"title": "Event", "start_ms": -1, "end_ms": 1234}});
    let change = request("calendar", "events.create", args.clone());
    let expected = serde_json::to_value(expected_result(&change, &before).unwrap()).unwrap();
    assert_eq!(
        expected["values"]["values"]["span"],
        json!({"kind": "timed", "start_ms": -1000, "end_ms": 1000})
    );
    let mut args = args;
    args["fields"]["start_ms"] = json!(1001);
    assert_eq!(
        expected_result(&request("calendar", "events.create", args), &before).err(),
        Some(Refuse::SpanKind)
    );
}

#[test]
fn replacement_reuses_codes_only_for_equal_country_names() {
    let change = request(
        "contacts",
        "contacts.edit",
        json!({
            "group": "picked", "id": "c", "revision": "rev", "fields": {"addresses": [
                {"label": null, "street": "new", "city": "", "region": "", "postal_code": "", "country": "Canada"},
                {"label": null, "street": "new", "city": "", "region": "", "postal_code": "", "country": "Mexico"}
            ]}
        }),
    );
    let before = new_contact(&request("contacts", "contacts.create", json!({"group": "picked", "fields": {"given_name": "Name"}})),
        &inspection(json!({"kind": "create", "destination": {"contacts": {
            "owning_account": "owner", "projected": {"owning_account": "owner", "memberships": [{"id": "picked", "kind": "contact_group"}]}
        }}}))).unwrap();
    let mut before = before;
    before.addresses.push(serde_json::from_value(json!({
        "label": "", "street": "old", "city": "", "sub_locality": "", "region": "", "sub_administrative_area": "", "postal_code": "",
        "country": "Canada", "country_code": "CA"
    })).unwrap());
    let ChangeData::Contacts(fields) = change.data() else {
        panic!()
    };
    let result = contact(before, fields).unwrap();
    assert_eq!(result.addresses[0].country_code.as_str(), "CA");
    assert_eq!(result.addresses[1].country_code.as_str(), "");
}
