use serde_json::json;

use super::{CALENDAR, CONTACTS, NOTES, REMINDERS};
use crate::changes::{decode, ChangeData, DecodeError, NullableField};
use DecodeError::{DuplicateMember, FieldInvalid, FieldTooLong, Malformed, Shape, TooLarge};

#[test]
fn malformed_json_and_closed_request_shapes() {
    let cases: &[(&str, &[u8], DecodeError)] = &[
        ("syntax", br#"{"list":"L""#, Malformed),
        ("utf8", b"{\"list\":\"\xff\"}", Malformed),
        (
            "trailing value",
            br#"{"list":"L","fields":{"title":"A"}} null"#,
            Malformed,
        ),
        ("array", br#"[{"list":"L","fields":{"title":"A"}}]"#, Shape),
        ("list type", br#"{"list":1,"fields":{"title":"A"}}"#, Shape),
        ("list missing", br#"{"fields":{"title":"A"}}"#, Shape),
        ("fields type", br#"{"list":"L","fields":[]}"#, Shape),
        (
            "title type",
            br#"{"list":"L","fields":{"title":true}}"#,
            Shape,
        ),
        (
            "title missing",
            br#"{"list":"L","fields":{"notes":"A"}}"#,
            Shape,
        ),
        (
            "create id",
            br#"{"list":"L","id":"I","fields":{"title":"A"}}"#,
            Shape,
        ),
        (
            "unknown field",
            br#"{"list":"L","fields":{"title":"A","other":0}}"#,
            Shape,
        ),
        (
            "top duplicate",
            br#"{"list":"L","list":"M","fields":{"title":"A"}}"#,
            DuplicateMember,
        ),
        (
            "escaped top duplicate",
            br#"{"list":"L","l\u0069st":"M","fields":{"title":"A"}}"#,
            DuplicateMember,
        ),
        (
            "nested duplicate",
            br#"{"list":"L","fields":{"title":"A","title":"B"}}"#,
            DuplicateMember,
        ),
        (
            "escaped nested duplicate",
            br#"{"list":"L","fields":{"title":"A","t\u0069tle":"B"}}"#,
            DuplicateMember,
        ),
    ];
    for (case, input, code) in cases {
        assert_eq!(
            decode(REMINDERS, "reminders.create", input),
            Err(*code),
            "{case}"
        );
    }
    for key in [
        "approval",
        "role",
        "source",
        "grant",
        "sharing",
        "attendees",
        "lock",
        "provenance",
    ] {
        let input = json!({"list":"L", "fields":{"title":"A"}, key: true});
        assert_eq!(
            decode(REMINDERS, "reminders.create", input.to_string().as_bytes()),
            Err(Shape),
            "{key}"
        );
    }

    for input in [
        r#"{"list":"L","id":"I"}"#,
        r#"{"list":"L","id":[],"revision":"R"}"#,
        r#"{"list":"L","id":"I","revision":false}"#,
        r#"{"list":"L","id":"I","revision":"R","fields":{"title":"A"}}"#,
        r#"{"list":"L","id":"I","revision":"R","text":"A"}"#,
    ] {
        assert_eq!(
            decode(REMINDERS, "reminders.complete", input.as_bytes()),
            Err(Shape)
        );
    }
    assert_eq!(
        decode(
            NOTES,
            "notes.append",
            br#"{"folder":"L","id":"I","revision":"R","text":"A","fields":{"body":"B"}}"#
        ),
        Err(Shape)
    );
    assert_eq!(
        decode(
            CONTACTS,
            "contacts.edit",
            br#"{"group":"L","id":"I","revision":"R","fields":{"group":"M"}}"#
        ),
        Err(Shape)
    );
}

#[test]
fn patches_distinguish_omission_clear_and_value() {
    let edit = |fields: &str| {
        decode(
            REMINDERS,
            "reminders.edit",
            format!(r#"{{"list":"L","id":"I","revision":"R","fields":{fields}}}"#).as_bytes(),
        )
    };
    assert_eq!(edit("{}"), Err(Shape));
    assert_eq!(edit(r#"{"title":null}"#), Err(Shape));
    assert_eq!(edit(r#"{"title":" \u2003\u00a0"}"#), Err(FieldInvalid));
    assert_eq!(edit(r#"{"notes":""}"#), Err(FieldInvalid));

    let preserve = edit(r#"{"title":"A"}"#).unwrap();
    let clear = edit(r#"{"title":"A","notes":null,"due_ms":null}"#).unwrap();
    let set = edit(r#"{"title":"A","notes":"B","due_ms":0}"#).unwrap();
    let (ChangeData::Reminders(preserve), ChangeData::Reminders(clear), ChangeData::Reminders(set)) =
        (preserve.data(), clear.data(), set.data())
    else {
        panic!("expected reminder fields")
    };
    assert!(matches!(preserve.notes, NullableField::Absent));
    assert!(matches!(preserve.due_ms, NullableField::Absent));
    assert!(matches!(clear.notes, NullableField::Clear));
    assert!(matches!(clear.due_ms, NullableField::Clear));
    assert!(matches!(&set.notes, NullableField::Set(text) if text == "B"));
    assert!(matches!(set.due_ms, NullableField::Set(0)));

    let note = decode(
        NOTES,
        "notes.edit",
        br#"{"folder":"L","id":"I","revision":"R","old_text":"A","new_text":""}"#,
    )
    .unwrap();
    assert!(
        matches!(note.data(), ChangeData::ReplaceText { old, new } if old == "A" && new.is_empty())
    );
    assert_eq!(
        decode(
            NOTES,
            "notes.edit",
            br#"{"folder":"L","id":"I","revision":"R","old_text":"A","new_text":null}"#
        ),
        Err(Shape)
    );
    assert_eq!(
        decode(
            NOTES,
            "notes.append",
            br#"{"folder":"L","id":"I","revision":"R","text":"\t\n\u2003"}"#
        ),
        Err(FieldInvalid)
    );
}

#[test]
fn spans_require_one_complete_strictly_increasing_kind() {
    for fields in [
        r#"{"title":"A"}"#,
        r#"{"title":"A","start_ms":0}"#,
        r#"{"title":"A","end_date":"2024-03-01"}"#,
        r#"{"title":"A","start_ms":0,"end_date":"2024-03-01"}"#,
        r#"{"title":"A","start_ms":0,"end_ms":1,"start_date":"2024-02-29","end_date":"2024-03-01"}"#,
    ] {
        let input = format!(r#"{{"calendar":"L","fields":{fields}}}"#);
        assert_eq!(
            decode(CALENDAR, "events.create", input.as_bytes()),
            Err(Shape),
            "{fields}"
        );
    }
    for (start, end) in [
        ("2024-02-29", "2024-03-01"),
        ("2023-02-29", "2023-03-01"),
        ("1900-02-29", "1900-03-01"),
        ("2024-2-29", "2024-03-01"),
        ("2024-04-31", "2024-05-01"),
        ("2024-02-29", "2024-02-29"),
        ("2024-03-02", "2024-03-01"),
    ] {
        let input =
            json!({"calendar":"L", "fields":{"title":"A", "start_date":start, "end_date":end}})
                .to_string();
        let result = decode(CALENDAR, "events.create", input.as_bytes());
        if (start, end) == ("2024-02-29", "2024-03-01") {
            assert!(result.is_ok(), "valid leap day: {result:?}");
        } else {
            assert_eq!(result, Err(FieldInvalid), "{start} to {end}");
        }
    }
    assert_eq!(
        decode(
            CALENDAR,
            "events.edit",
            br#"{"calendar":"L","id":"I","revision":"R","fields":{"start_ms":2,"end_ms":1}}"#
        ),
        Err(FieldInvalid)
    );
    assert_eq!(
        decode(
            CALENDAR,
            "events.edit",
            br#"{"calendar":"L","id":"I","revision":"R","fields":{"end_ms":1}}"#
        ),
        Err(Shape)
    );
}

#[test]
fn millisecond_fields_accept_only_interoperable_json_integers() {
    for (number, code) in [
        ("-9007199254740991", None),
        ("9007199254740991", None),
        ("-9007199254740992", Some(FieldInvalid)),
        ("9007199254740992", Some(FieldInvalid)),
        ("1.0", Some(FieldInvalid)),
        ("1e3", Some(FieldInvalid)),
        ("-0", Some(FieldInvalid)),
        (r#""1""#, Some(Shape)),
    ] {
        let input = format!(r#"{{"list":"L","fields":{{"title":"A","due_ms":{number}}}}}"#);
        let result = decode(REMINDERS, "reminders.create", input.as_bytes());
        assert_eq!(result.err(), code, "due_ms={number}");

        for (start, end) in [(number, "9007199254740991"), ("-9007199254740991", number)] {
            if start == end {
                continue;
            }
            let input = format!(
                r#"{{"calendar":"L","fields":{{"title":"A","start_ms":{start},"end_ms":{end}}}}}"#
            );
            let result = decode(CALENDAR, "events.create", input.as_bytes());
            assert_eq!(result.err(), code, "span {start}..{end}");
        }
    }
}

#[test]
fn raw_cap_counts_only_input_bytes_including_whitespace() {
    const LIMIT: usize = 128 * 1024;
    let mut input = br#"{"folder":"L","fields":{"title":"A"}}"#.to_vec();
    input.resize(LIMIT, b' ');
    assert!(decode(NOTES, "notes.create", &input).is_ok());
    input.push(b' ');
    assert_eq!(decode(NOTES, "notes.create", &input), Err(TooLarge));
}

#[test]
fn labeled_collections_are_bounded_replace_all_arrays() {
    for field in ["phones", "emails"] {
        for count in [0, 32, 33] {
            let input = json!({"group":"L", "id":"I", "revision":"R", "fields":{
                field: vec![json!({"label":null, "value":"A"}); count]
            }})
            .to_string();
            let result = decode(CONTACTS, "contacts.edit", input.as_bytes());
            if count == 33 {
                assert_eq!(result, Err(FieldTooLong), "{field}");
            } else {
                let change = result.unwrap();
                let ChangeData::Contacts(fields) = change.data() else {
                    panic!("expected contact fields")
                };
                let (submitted, omitted) = if field == "phones" {
                    (&fields.phones, &fields.emails)
                } else {
                    (&fields.emails, &fields.phones)
                };
                assert_eq!(submitted.as_ref().map(Vec::len), Some(count));
                assert!(omitted.is_none());
            }
        }
        for value in [
            json!(null),
            json!([{"value":"A"}]),
            json!([{"label":null,"value":"A","extra":0}]),
        ] {
            let input =
                json!({"group":"L", "id":"I", "revision":"R", "fields":{field:value}}).to_string();
            assert_eq!(
                decode(CONTACTS, "contacts.edit", input.as_bytes()),
                Err(Shape),
                "{field}"
            );
        }
    }
}
