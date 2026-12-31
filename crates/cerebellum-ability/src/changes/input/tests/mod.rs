mod contacts;
mod text;

use serde_json::{json, Value};

use crate::changes::{decode, Ability, Change, ChangeData, DecodeError, EventSpan, NullableField};

const REMINDERS: &str = "@cortexkit/ability-reminders";
const CALENDAR: &str = "@cortexkit/ability-calendar";
const CONTACTS: &str = "@cortexkit/ability-contacts";
const NOTES: &str = "@cortexkit/ability-notes";

fn decode_value(ability: &str, action: &str, input: &Value) -> Result<Change, DecodeError> {
    decode(ability, action, &serde_json::to_vec(input).unwrap())
}

#[test]
fn exact_pairs_cover_all_four_abilities() {
    use crate::changes::{Operation::*, PlaceKind};

    let pairs = [
        (0, "reminders.complete", RemindersComplete, ""),
        (0, "reminders.reopen", RemindersReopen, ""),
        (
            0,
            "reminders.create",
            RemindersCreate,
            r#", "fields":{"title":"A"}"#,
        ),
        (
            0,
            "reminders.edit",
            RemindersEdit,
            r#", "fields":{"notes":null}"#,
        ),
        (0, "reminders.delete", RemindersDelete, ""),
        (
            1,
            "events.create",
            EventsCreate,
            r#", "fields":{"title":"A","start_ms":0,"end_ms":1}"#,
        ),
        (
            1,
            "events.edit",
            EventsEdit,
            r#", "fields":{"location":null}"#,
        ),
        (1, "events.delete", EventsDelete, ""),
        (
            2,
            "contacts.create",
            ContactsCreate,
            r#", "fields":{"given_name":"A"}"#,
        ),
        (
            2,
            "contacts.edit",
            ContactsEdit,
            r#", "fields":{"phones":[]}"#,
        ),
        (2, "contacts.delete", ContactsDelete, ""),
        (
            3,
            "notes.create",
            NotesCreate,
            r#", "fields":{"title":"A"}"#,
        ),
        (3, "notes.append", NotesAppend, r#", "text":"A""#),
        (
            3,
            "notes.edit",
            NotesEdit,
            r#", "old_text":"A", "new_text":"""#,
        ),
        (3, "notes.delete", NotesDelete, ""),
    ];
    let abilities = [
        (REMINDERS, Ability::Reminders, "list", PlaceKind::List),
        (CALENDAR, Ability::Calendar, "calendar", PlaceKind::Calendar),
        (CONTACTS, Ability::Contacts, "group", PlaceKind::Group),
        (NOTES, Ability::Notes, "folder", PlaceKind::Folder),
    ];
    for (index, action, operation, data) in pairs {
        let (name, ability, key, kind) = abilities[index];
        let create = matches!(
            action,
            "reminders.create" | "events.create" | "contacts.create" | "notes.create"
        );
        let identifiers = if create {
            ""
        } else {
            r#", "id":"I", "revision":"R""#
        };
        let input = format!(r#"{{"{key}":"P"{identifiers}{data}}}"#);

        let change = decode(name, action, input.as_bytes()).unwrap();
        assert_eq!(change.operation(), operation);
        assert_eq!(change.ability(), ability);
        assert_eq!(operation.place_kind(), kind);
        assert_eq!(change.place(), "P");
        assert_eq!(
            change
                .existing()
                .map(|item| (item.id.as_str(), item.revision.as_str())),
            (!create).then_some(("I", "R"))
        );

        for (other, _, _, _) in abilities {
            if other != name {
                assert_eq!(
                    decode(other, action, input.as_bytes()),
                    Err(DecodeError::UnknownPair)
                );
            }
        }
    }
}

#[test]
fn pair_names_are_not_json_or_normalized() {
    for (ability, action) in [
        ("@cortexkit/ability-mail", "mail.delete"),
        ("@cortexkit/ability-messages", "messages.delete"),
        ("@example/ability-reminders", "reminders.complete"),
        (REMINDERS, "reminders.get"),
        (CALENDAR, "events.list"),
        (CONTACTS, "contacts.get"),
        (NOTES, "notes.get"),
        (r#""@cortexkit/ability-reminders""#, "reminders.complete"),
        (r"@cortexkit/ability-remind\u0065rs", "reminders.complete"),
        (REMINDERS, r"reminders.complet\u0065"),
        (REMINDERS, r#""reminders.complete""#),
        (REMINDERS, "Reminders.complete"),
        (REMINDERS, "reminders.complete "),
    ] {
        assert_eq!(
            decode(ability, action, b"not JSON"),
            Err(DecodeError::UnknownPair)
        );
    }
}

#[test]
fn raw_size_limit_applies_to_input_alone() {
    let mut input = br#"{"list":"L","id":"I","revision":"R"}"#.to_vec();
    input.resize(128 * 1024, b' ');
    assert!(decode(REMINDERS, "reminders.complete", &input).is_ok());
    input.push(b' ');
    assert_eq!(
        decode(REMINDERS, "reminders.complete", &input),
        Err(DecodeError::TooLarge)
    );
}

#[test]
fn syntax_duplicates_and_shape_errors_do_not_echo_keys() {
    for (input, expected) in [
        (
            r#"{"group":"G","id":"I","revision":"R","fields":{"phones":[]}} false"#,
            DecodeError::Malformed,
        ),
        (
            r#"{"group":"G","id":"I","revision":"R","fields":{"phones":[],}}"#,
            DecodeError::Malformed,
        ),
        (
            r#"{"group":"G","id":"I","revision":"R","fields":{"phones":[{"label":null,"secretKey":"A","secretKey":"B"}]}}"#,
            DecodeError::DuplicateMember,
        ),
        (
            r#"{"group":"G","id":"I","revision":"R","fields":{"addresses":[{"secretKey":null,"secret\u004bey":"B"}]}}"#,
            DecodeError::DuplicateMember,
        ),
        (
            r#"{"group":"G","id":"I","revision":"R","fields":{"phones":[]},"secretKey":null,"secret\u004bey":null}"#,
            DecodeError::DuplicateMember,
        ),
        (
            r#"{"group":"G","id":"I","revision":"R","fields":{"phones":[]},"secretKey":null}"#,
            DecodeError::Shape,
        ),
        (
            r#"{"group":"G","id":"I","revision":"R","fields":{"phones":[],"secretKey":null}}"#,
            DecodeError::Shape,
        ),
        (
            r#"{"group":"G","id":"I","revision":"R","fields":{"phones":[{"label":null,"value":"A","secretKey":"B"}]}}"#,
            DecodeError::Shape,
        ),
        ("[]", DecodeError::Shape),
        ("null", DecodeError::Shape),
    ] {
        let error = decode(CONTACTS, "contacts.edit", input.as_bytes()).unwrap_err();
        assert_eq!(error, expected);
        assert!(!format!("{error:?}").contains("secretKey"));
    }
    assert_eq!(
        decode(CONTACTS, "contacts.edit", b"\xff"),
        Err(DecodeError::Malformed)
    );
}

#[test]
fn operation_shapes_refuse_missing_wrong_and_untrusted_members() {
    for (ability, action, input) in [
        (
            REMINDERS,
            "reminders.complete",
            json!({"list":"L","id":"I"}),
        ),
        (
            REMINDERS,
            "reminders.complete",
            json!({"list":"L","revision":"R"}),
        ),
        (
            REMINDERS,
            "reminders.complete",
            json!({"id":"I","revision":"R"}),
        ),
        (
            REMINDERS,
            "reminders.complete",
            json!({"list":"L","id":"I","revision":"R","fields":{}}),
        ),
        (
            REMINDERS,
            "reminders.reopen",
            json!({"list":"L","id":"I","revision":"R","text":"A"}),
        ),
        (
            REMINDERS,
            "reminders.create",
            json!({"list":"L","id":"I","fields":{"title":"A"}}),
        ),
        (
            REMINDERS,
            "reminders.create",
            json!({"list":"L","fields":null}),
        ),
        (
            REMINDERS,
            "reminders.create",
            json!({"list":"L","fields":{}}),
        ),
        (
            REMINDERS,
            "reminders.edit",
            json!({"list":"L","id":"I","revision":"R","fields":{}}),
        ),
        (
            CALENDAR,
            "events.edit",
            json!({"calendar":"C","id":"I","revision":"R"}),
        ),
        (
            CONTACTS,
            "contacts.edit",
            json!({"group":"G","id":"I","revision":"R","fields":[]}),
        ),
        (
            CONTACTS,
            "contacts.edit",
            json!({"group":"G","id":"I","revision":"R","fields":{"group":"other"}}),
        ),
        (
            NOTES,
            "notes.append",
            json!({"folder":"F","id":"I","revision":"R"}),
        ),
        (
            NOTES,
            "notes.append",
            json!({"folder":"F","id":"I","revision":"R","text":null}),
        ),
        (
            NOTES,
            "notes.append",
            json!({"folder":"F","id":"I","revision":"R","text":"A","fields":{"body":"A"}}),
        ),
        (
            NOTES,
            "notes.delete",
            json!({"folder":"F","id":"I","revision":"R","fields":{"title":"A"}}),
        ),
    ] {
        assert_eq!(
            decode_value(ability, action, &input),
            Err(DecodeError::Shape),
            "{action}: {input}"
        );
    }
    for member in [
        "approval",
        "role",
        "source",
        "grant",
        "sharing",
        "attendees",
        "lock",
        "provenance",
    ] {
        let mut input = json!({"calendar":"C","id":"I","revision":"R","fields":{"title":"A"}});
        input[member] = json!(true);
        assert_eq!(
            decode_value(CALENDAR, "events.edit", &input),
            Err(DecodeError::Shape)
        );
        input.as_object_mut().unwrap().remove(member);
        input["fields"][member] = json!(true);
        assert_eq!(
            decode_value(CALENDAR, "events.edit", &input),
            Err(DecodeError::Shape)
        );
    }
}

#[test]
fn identifiers_require_strings_within_the_id_cap_and_without_controls() {
    for member in ["list", "id", "revision"] {
        let mut input = json!({"list":"L","id":"I","revision":"R"});
        input[member] = json!("é".repeat(1024));
        assert!(decode_value(REMINDERS, "reminders.complete", &input).is_ok());
        for invalid in [
            "".to_owned(),
            "é".repeat(1025),
            "x\0".into(),
            "x\t".into(),
            "x\n".into(),
            "x\u{7f}".into(),
            "x\u{85}".into(),
            "x\u{202e}".into(),
        ] {
            input[member] = json!(invalid);
            assert_eq!(
                decode_value(REMINDERS, "reminders.complete", &input),
                Err(DecodeError::FieldInvalid)
            );
        }
        input[member] = json!(1);
        assert_eq!(
            decode_value(REMINDERS, "reminders.complete", &input),
            Err(DecodeError::Shape)
        );
    }
}

fn reminder_edit(fields: Value) -> Result<Change, DecodeError> {
    decode_value(
        REMINDERS,
        "reminders.edit",
        &json!({"list":"L","id":"I","revision":"R","fields":fields}),
    )
}

#[test]
fn nullable_reminder_fields_distinguish_omission_clear_and_set() {
    let kept = reminder_edit(json!({"title":"A"})).unwrap();
    let cleared = reminder_edit(json!({"title":"A","notes":null,"due_ms":null})).unwrap();
    let changed = reminder_edit(json!({"title":"A","notes":"note","due_ms":0})).unwrap();
    assert_ne!(kept, cleared);
    assert_ne!(cleared, changed);
    assert!(matches!(kept.data(), ChangeData::Reminders(f)
        if matches!(f.notes, NullableField::Absent) && matches!(f.due_ms, NullableField::Absent)));
    assert!(matches!(cleared.data(), ChangeData::Reminders(f)
        if matches!(f.notes, NullableField::Clear) && matches!(f.due_ms, NullableField::Clear)));
    assert!(matches!(changed.data(), ChangeData::Reminders(f)
        if matches!(&f.notes, NullableField::Set(s) if s == "note") && matches!(f.due_ms, NullableField::Set(0))));
    assert_eq!(
        reminder_edit(json!({"title":null})),
        Err(DecodeError::Shape)
    );
    assert_eq!(
        reminder_edit(json!({"notes":""})),
        Err(DecodeError::FieldInvalid)
    );
    assert_eq!(
        reminder_edit(json!({"due_ms":"0"})),
        Err(DecodeError::Shape)
    );
}

#[test]
fn milliseconds_require_integer_kind_within_the_interoperable_range() {
    for (number, expected) in [
        ("-9007199254740991", Ok(-9_007_199_254_740_991)),
        ("9007199254740991", Ok(9_007_199_254_740_991)),
        ("-9007199254740992", Err(DecodeError::FieldInvalid)),
        ("9007199254740992", Err(DecodeError::FieldInvalid)),
        ("1.0", Err(DecodeError::FieldInvalid)),
        ("1e3", Err(DecodeError::FieldInvalid)),
        ("-0", Err(DecodeError::FieldInvalid)),
    ] {
        let input = format!(r#"{{"list":"L","fields":{{"title":"A","due_ms":{number}}}}}"#);
        let parsed = decode(REMINDERS, "reminders.create", input.as_bytes());
        match expected {
            Ok(ms) => assert!(matches!(parsed.unwrap().data(), ChangeData::Reminders(f)
                if f.due_ms == NullableField::Set(ms))),
            Err(error) => assert_eq!(parsed, Err(error)),
        }
    }
    for (start, end) in [("-0", "1"), ("0", "1e3"), ("0", "9007199254740992")] {
        let input = format!(
            r#"{{"calendar":"C","fields":{{"title":"A","start_ms":{start},"end_ms":{end}}}}}"#
        );
        assert_eq!(
            decode(CALENDAR, "events.create", input.as_bytes()),
            Err(DecodeError::FieldInvalid)
        );
    }
}

#[test]
fn event_spans_are_complete_ordered_and_never_mixed() {
    let create = |fields: Value| {
        decode_value(
            CALENDAR,
            "events.create",
            &json!({"calendar":"C","fields":fields}),
        )
    };
    let edit = |fields: Value| {
        decode_value(
            CALENDAR,
            "events.edit",
            &json!({"calendar":"C","id":"I","revision":"R","fields":fields}),
        )
    };

    let timed =
        create(json!({"title":"A","start_ms":-9007199254740991_i64,"end_ms":9007199254740991_i64}))
            .unwrap();
    assert!(matches!(timed.data(), ChangeData::Events(f)
        if matches!(f.span, Some(EventSpan::Timed { start_ms: -9_007_199_254_740_991, end_ms: 9_007_199_254_740_991 }))));
    let all_day =
        create(json!({"title":"A","start_date":"2000-02-29","end_date":"2000-03-01"})).unwrap();
    assert!(matches!(all_day.data(), ChangeData::Events(f)
        if matches!(&f.span, Some(EventSpan::Date { start_date, end_date }) if start_date == "2000-02-29" && end_date == "2000-03-01")));
    let untouched = edit(json!({"location":null,"notes":null})).unwrap();
    assert!(
        matches!(untouched.data(), ChangeData::Events(f) if f.span.is_none()
        && matches!(f.location, NullableField::Clear) && matches!(f.notes, NullableField::Clear))
    );
    assert!(edit(json!({"start_ms":1,"end_ms":2})).is_ok());
    assert!(edit(json!({"start_date":"2024-02-29","end_date":"2024-03-01"})).is_ok());

    assert_eq!(create(json!({"title":"A"})), Err(DecodeError::Shape));
    for fields in [
        json!({"start_ms":1}),
        json!({"end_date":"2024-03-01"}),
        json!({"start_ms":1,"end_date":"2024-03-01"}),
        json!({"start_ms":1,"end_ms":2,"start_date":"2024-02-29","end_date":"2024-03-01"}),
        json!({"start_ms":null,"end_ms":2}),
    ] {
        assert_eq!(edit(fields), Err(DecodeError::Shape));
    }
    for fields in [
        json!({"start_ms":1,"end_ms":1}),
        json!({"start_ms":2,"end_ms":1}),
        json!({"start_date":"2024-02-29","end_date":"2024-02-29"}),
        json!({"start_date":"2024-03-01","end_date":"2024-02-29"}),
        json!({"start_date":"1900-02-29","end_date":"1900-03-01"}),
        json!({"start_date":"2024-04-31","end_date":"2024-05-01"}),
        json!({"start_date":"0000-01-01","end_date":"0001-01-01"}),
        json!({"start_date":"2024-2-29","end_date":"2024-03-01"}),
    ] {
        assert_eq!(edit(fields), Err(DecodeError::FieldInvalid));
    }
    assert_eq!(edit(json!({"title":null})), Err(DecodeError::Shape));
    assert_eq!(edit(json!({"location":""})), Err(DecodeError::FieldInvalid));
    assert_eq!(edit(json!({"notes":""})), Err(DecodeError::FieldInvalid));
}

#[test]
fn note_body_can_be_empty_but_not_null_and_append_is_plain_nonempty_text() {
    let create = |fields: Value| {
        decode_value(
            NOTES,
            "notes.create",
            &json!({"folder":"F","fields":fields}),
        )
    };
    let without_body = create(json!({"title":"A"})).unwrap();
    let empty_body = create(json!({"title":"A","body":""})).unwrap();
    assert_ne!(without_body, empty_body);
    assert!(matches!(empty_body.data(), ChangeData::Notes(f) if f.body.as_deref() == Some("")));
    assert_eq!(
        create(json!({"title":"A","body":null})),
        Err(DecodeError::Shape)
    );
    assert_eq!(create(json!({"title":null})), Err(DecodeError::Shape));

    let append = |text: &str| {
        decode_value(
            NOTES,
            "notes.append",
            &json!({"folder":"F","id":"I","revision":"R","text":text}),
        )
    };
    let plain = " \t<tag>\n&\n";
    assert!(matches!(append(plain).unwrap().data(), ChangeData::AppendText(text) if text == plain));
    assert_eq!(append(" \t\n\u{3000}"), Err(DecodeError::FieldInvalid));
}

#[test]
fn note_edit_requires_two_bounded_passages_and_accepts_literal_whitespace() {
    let edit = |old: &str, new: &str| {
        decode_value(
            NOTES,
            "notes.edit",
            &json!({"folder":"F","id":"I","revision":"R","old_text":old,"new_text":new}),
        )
    };
    let replacement = edit("\n ", "[ ] \t\"literal\"").unwrap();
    assert!(
        matches!(replacement.data(), ChangeData::ReplaceText { old, new }
        if old == "\n " && new == "[ ] \t\"literal\"")
    );
    assert_eq!(edit("", "A"), Err(DecodeError::FieldInvalid));
    assert!(edit(&"é".repeat(8192), &"\"".repeat(32768)).is_ok());
    assert_eq!(edit(&"é".repeat(8193), ""), Err(DecodeError::FieldTooLong));
    assert_eq!(
        edit("A", &"é".repeat(16385)),
        Err(DecodeError::FieldTooLong)
    );
    for fields in [
        r#""fields":{"title":"A"}"#,
        r#""old_text":"A""#,
        r#""new_text":"B""#,
    ] {
        let input = format!(r#"{{"folder":"F","id":"I","revision":"R",{fields}}}"#);
        assert_eq!(
            decode(NOTES, "notes.edit", input.as_bytes()),
            Err(DecodeError::Shape)
        );
    }
}

#[test]
fn decoded_equality_ignores_input_spelling_but_not_decoded_bytes() {
    let decode_note = |input: &[u8]| decode(NOTES, "notes.create", input).unwrap();
    let plain = decode_note(br#"{"folder":"F","fields":{"title":"A","body":"body"}}"#);
    let escaped = decode_note(br#"{ "fields":{"body":"body","title":"\u0041"}, "folder":"F" }"#);
    let changed = decode_note(br#"{"folder":"F","fields":{"title":"a","body":"body"}}"#);
    assert_eq!(plain, escaped);
    assert_ne!(plain, changed);
}
