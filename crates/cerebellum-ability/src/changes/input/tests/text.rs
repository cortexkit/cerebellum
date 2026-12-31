use super::{decode, Change, DecodeError, CALENDAR, CONTACTS, NOTES, REMINDERS};

struct Field {
    ability: &'static str,
    action: &'static str,
    input: String,
    cap: usize,
    multiline: bool,
    may_be_blank: bool,
}

impl Field {
    fn decode_json_string(&self, string_contents: &str) -> Result<Change, DecodeError> {
        let input = self.input.replace('%', string_contents);
        assert!(input.len() < 128 * 1024);
        decode(self.ability, self.action, input.as_bytes())
    }
}

fn fields() -> Vec<Field> {
    let mut fields = Vec::new();
    for (ability, action, place, key, cap, multiline, may_be_blank) in [
        (
            REMINDERS,
            "reminders.edit",
            "list",
            "title",
            1024,
            false,
            false,
        ),
        (
            REMINDERS,
            "reminders.edit",
            "list",
            "notes",
            16384,
            true,
            false,
        ),
        (
            CALENDAR,
            "events.edit",
            "calendar",
            "title",
            1024,
            false,
            false,
        ),
        (
            CALENDAR,
            "events.edit",
            "calendar",
            "location",
            1024,
            false,
            false,
        ),
        (
            CALENDAR,
            "events.edit",
            "calendar",
            "notes",
            16384,
            true,
            false,
        ),
        (
            CONTACTS,
            "contacts.edit",
            "group",
            "given_name",
            1024,
            false,
            false,
        ),
        (
            CONTACTS,
            "contacts.edit",
            "group",
            "family_name",
            1024,
            false,
            false,
        ),
        (
            CONTACTS,
            "contacts.edit",
            "group",
            "organization",
            1024,
            false,
            false,
        ),
    ] {
        let input =
            format!(r#"{{"{place}":"P","id":"I","revision":"R","fields":{{"{key}":"%"}}}}"#);
        fields.push(Field {
            ability,
            action,
            input,
            cap,
            multiline,
            may_be_blank,
        });
    }
    for (input, cap, multiline, may_be_blank) in [
        (
            r#"{"folder":"P","fields":{"title":"%"}}"#,
            1024,
            false,
            false,
        ),
        (
            r#"{"folder":"P","fields":{"title":"A","body":"%"}}"#,
            32768,
            true,
            true,
        ),
    ] {
        fields.push(Field {
            ability: NOTES,
            action: "notes.create",
            input: input.into(),
            cap,
            multiline,
            may_be_blank,
        });
    }
    fields.push(Field {
        ability: NOTES,
        action: "notes.append",
        input: r#"{"folder":"P","id":"I","revision":"R","text":"%"}"#.into(),
        cap: 32768,
        multiline: true,
        may_be_blank: false,
    });
    for list in ["phones", "emails"] {
        for (label, value) in [("%", "A"), ("work", "%")] {
            let input = format!(
                r#"{{"group":"P","id":"I","revision":"R","fields":{{"{list}":[{{"label":"{label}","value":"{value}"}}]}}}}"#
            );
            fields.push(Field {
                ability: CONTACTS,
                action: "contacts.edit",
                input,
                cap: 256,
                multiline: false,
                may_be_blank: false,
            });
        }
    }
    for (index, key) in [
        "label",
        "street",
        "city",
        "region",
        "postal_code",
        "country",
    ]
    .into_iter()
    .enumerate()
    {
        let mut entry = ["home", "Street", "City", "Region", "ZIP", "Country"];
        entry[index] = "%";
        let [label, street, city, region, postal_code, country] = entry;
        let input = format!(
            r#"{{"group":"P","id":"I","revision":"R","fields":{{"addresses":[{{"label":"{label}","street":"{street}","city":"{city}","region":"{region}","postal_code":"{postal_code}","country":"{country}"}}]}}}}"#
        );
        fields.push(Field {
            ability: CONTACTS,
            action: "contacts.edit",
            input,
            cap: if key == "label" { 256 } else { 1024 },
            multiline: key == "street",
            may_be_blank: key != "label",
        });
    }
    fields
}

#[test]
fn decoded_serialized_caps_include_quote_backslash_tab_and_lf_escapes() {
    for f in fields() {
        for (escaped, cost) in [
            ("a", 1),
            ("é", 2),
            (r#"\""#, 2),
            (r"\\", 2),
            (r"\u0022", 2),
            (r"\u005c", 2),
        ] {
            assert_boundary(&f, escaped, cost);
        }
        if f.multiline {
            for escaped in [r"\t", r"\n", r"\u0009", r"\u000a"] {
                assert_boundary(&f, escaped, 2);
            }
        }
    }
    assert_eq!(crate::caps::serialized_string_bytes("\t\n"), 4);
}

fn assert_boundary(f: &Field, escaped: &str, cost: usize) {
    let mut string = "x".repeat(f.cap - cost);
    string.push_str(escaped);
    assert!(
        f.decode_json_string(&string).is_ok(),
        "{}: {escaped}",
        f.input
    );
    string.push('x');
    assert_eq!(
        f.decode_json_string(&string),
        Err(DecodeError::FieldTooLong),
        "{}: {escaped}",
        f.input
    );
}

#[test]
fn text_rules_distinguish_multiline_and_blank_fields() {
    for f in fields() {
        assert!(f.decode_json_string(r"A\u200dB").is_ok());
        for blank in ["", r" \u00a0\u1680\u2003\u202f\u3000"] {
            if f.may_be_blank {
                assert!(f.decode_json_string(blank).is_ok(), "{}", f.input);
            } else {
                assert_eq!(
                    f.decode_json_string(blank),
                    Err(DecodeError::FieldInvalid),
                    "{}",
                    f.input
                );
            }
        }
        for allowed_in_lines in [r"A\tB", r"A\nB", r"A\u2028B", r"A\u2029B"] {
            if f.multiline {
                assert!(
                    f.decode_json_string(allowed_in_lines).is_ok(),
                    "{}",
                    f.input
                );
            } else {
                assert_eq!(
                    f.decode_json_string(allowed_in_lines),
                    Err(DecodeError::FieldInvalid),
                    "{}",
                    f.input
                );
            }
        }
        for code in [0x00, 0x08, 0x0d, 0x1f, 0x7f, 0x80, 0x85, 0x9f]
            .into_iter()
            .chain(0x202a..=0x202e)
            .chain(0x2066..=0x2069)
        {
            let string = format!(r"A\u{code:04x}B");
            assert_eq!(
                f.decode_json_string(&string),
                Err(DecodeError::FieldInvalid),
                "{}: {string}",
                f.input
            );
        }
    }
}
