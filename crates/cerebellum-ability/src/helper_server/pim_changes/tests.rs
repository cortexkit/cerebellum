use super::*;
use serde_json::json;

#[test]
fn request_keeps_scope_separate_and_reuses_the_decoder() {
    let mut packet = json!({
        "method": "inspect", "token": Token::Reminders, "op": "reminders.complete",
        "args": {"list": "picked", "id": "reminder", "revision": "previous"},
        "scope": {"list": ["picked"]}
    });
    let bytes = serde_json::to_vec(&packet).unwrap();
    let (change, scope) = PimChangeRequest::from_frame(&bytes)
        .unwrap()
        .decode()
        .unwrap();
    assert_eq!(change.operation(), changes::Operation::RemindersComplete);
    assert_eq!(change.existing().unwrap().revision, "previous");
    assert!(scope.contains("picked"));
    packet["scope"]["list"] = json!(["another"]);
    let request = PimChangeRequest::from_frame(&serde_json::to_vec(&packet).unwrap()).unwrap();
    assert_eq!(
        request.decode().err(),
        Some(ChangeRefusal::PlaceUnavailable)
    );
    packet["args"].as_object_mut().unwrap().remove("revision");
    let request = PimChangeRequest::from_frame(&serde_json::to_vec(&packet).unwrap()).unwrap();
    assert_eq!(request.decode().err(), Some(ChangeRefusal::InvalidRequest));
    let duplicate = std::str::from_utf8(&bytes).unwrap().replacen(
        r#""id":"reminder""#,
        r#""id":"other","id":"reminder""#,
        1,
    );
    assert!(serde_json::from_slice::<PimChangeRequest>(duplicate.as_bytes()).is_ok());
    assert!(PimChangeRequest::from_frame(duplicate.as_bytes()).is_err());
}

#[test]
fn reader_and_fda_request_grammar_has_no_change_methods() {
    for method in ["inspect", "apply"] {
        let packet = json!({
            "method": method, "token": Token::Calendar, "op": "events.delete",
            "args": {"calendar": "a", "id": "e", "revision": "r"}, "scope": {"calendar": ["a"]}
        });
        assert!(serde_json::from_value::<super::super::Request>(packet).is_err());
    }
}

#[test]
fn apply_carries_approved_facts_and_expected_values() {
    let mut packet = json!({
        "method": "apply", "token": Token::Reminders, "op": "reminders.complete",
        "scope": {"list": ["picked"]},
        "args": {
            "input": {"list": "picked", "id": "reminder", "revision": "previous"},
            "approved": {
                "store": {"readable": [{"id": "picked", "resolution": {"unique": {
                    "source": "account-id", "kind": "list", "access": "write", "sharing": "unknown"
                }}}]},
                "place": {"name": "List", "account": "Account", "name_unique": "unknown"},
                "subject": {"kind": "existing", "fresh": {
                    "place": "picked", "item": "reminder", "revision": "previous", "complete": "yes",
                    "details": {"reminders": {"recurring": "no", "due": "none"}}
                }, "before": {"store": "reminder", "values": {
                    "title": "Task", "notes": "", "due": {"kind": "none"},
                    "alerts": [], "done": false, "completion": {"kind": "none"}
                }}}
            },
            "expected": {"kind": "present", "values": {"store": "reminder", "values": {
                "title": "Task", "notes": "", "due": {"kind": "none"},
                "alerts": [], "done": true, "completion": {"kind": "assigned_by_save"}
            }}}
        }
    });
    let request = PimChangeRequest::from_frame(&serde_json::to_vec(&packet).unwrap()).unwrap();
    assert_eq!(
        request.decode().unwrap().0.existing().unwrap().revision,
        "previous"
    );
    assert_eq!(serde_json::to_value(request).unwrap(), packet);

    packet["args"].as_object_mut().unwrap().remove("expected");
    assert!(PimChangeRequest::from_frame(&serde_json::to_vec(&packet).unwrap()).is_err());

    assert!(
        serde_json::from_value::<ApplyReply>(json!({"status": "done", "id": "deleted"})).is_ok()
    );
    assert!(serde_json::from_value::<ApplyReply>(
        json!({"status": "done", "id": "saved", "revision": "new"})
    )
    .is_ok());
    for bad in [Value::Null, json!("é".repeat(65))] {
        assert!(serde_json::from_value::<ApplyReply>(
            json!({"status": "done", "id": "saved", "revision": bad})
        )
        .is_err());
    }
}

#[test]
fn inspection_requires_explicit_facts_and_typed_values() {
    let resolved =
        json!({"source": "account", "kind": "list", "access": "write", "sharing": "unknown"});
    assert!(serde_json::from_value::<target::ResolvedPlace>(resolved.clone()).is_ok());
    for field in ["sharing", "access"] {
        let mut incomplete = resolved.clone();
        incomplete.as_object_mut().unwrap().remove(field);
        assert!(serde_json::from_value::<target::ResolvedPlace>(incomplete).is_err());
    }
    let mut values = json!({"store": "reminder", "values": {
        "title": "sample", "notes": "a\r\nb\rc", "due": {"kind": "none"},
        "alerts": [], "done": false, "completion": {"kind": "none"}
    }});
    let ItemValues::Reminder(reminder) = serde_json::from_value(values.clone()).unwrap() else {
        panic!("reminder expected")
    };
    assert_eq!(reminder.notes.as_str(), "a\nb\nc");
    assert_eq!(Text::new(None).as_str(), Text::new(Some("")).as_str());
    values["values"]["alert"] = json!([]);
    assert!(serde_json::from_value::<ItemValues>(values).is_err());
    assert!(serde_json::from_value::<WholeSecondMs>(json!(1001)).is_err());
}

#[test]
fn fresh_facts_that_forbid_the_change_are_refused_without_the_host() {
    let (change, scope) = PimChangeRequest::from_frame(
        &serde_json::to_vec(&json!({
            "method": "inspect", "token": Token::Calendar, "op": "events.delete",
            "args": {"calendar": "picked", "id": "event", "revision": "seen"},
            "scope": {"calendar": ["picked"]}
        }))
        .unwrap(),
    )
    .unwrap()
    .decode()
    .unwrap();
    let good = json!({
        "store": {"readable": [{"id": "picked", "resolution": {"unique": {
            "source": "account", "kind": "calendar", "access": "write", "sharing": "unknown"
        }}}]},
        "place": {"name": "Calendar", "account": "", "name_unique": "yes"},
        "subject": {"kind": "existing",
            "fresh": {"place": "picked", "item": "event", "revision": "seen", "complete": "yes",
                "details": {"events": {
                    "recurring": "no", "role": "organizer", "invitees": "no", "span_kind": "timed"
                }}},
            "before": {"store": "event", "values": {
                "title": "Event", "notes": "", "location": "", "map_place": false,
                "span": {"kind": "timed", "start_ms": 1000, "end_ms": 2000},
                "original_start_ms": 1000, "invitees": [], "alerts": []
            }}
        }
    });
    let check = |facts: &Value| {
        check_inspection(
            &change,
            &scope,
            &serde_json::from_value(facts.clone()).unwrap(),
        )
        .err()
    };
    assert_eq!(check(&good), None);

    let event = "/subject/fresh/details/events";
    for (pointer, value, code) in [
        (
            "/store/readable/0/resolution/unique/access",
            "read_only",
            ChangeRefusal::PlaceUnavailable,
        ),
        (
            &format!("{event}/recurring"),
            "yes",
            ChangeRefusal::ItemRecurring,
        ),
        (
            &format!("{event}/role"),
            "invitee",
            ChangeRefusal::NotOrganizer,
        ),
        (
            &format!("{event}/invitees"),
            "unknown",
            ChangeRefusal::ItemUnverifiable,
        ),
        (
            "/subject/fresh/revision",
            "newer",
            ChangeRefusal::ItemChanged,
        ),
    ] {
        let mut facts = good.clone();
        *facts.pointer_mut(pointer).unwrap() = json!(value);
        assert_eq!(check(&facts), Some(code), "{pointer}");
    }
}
