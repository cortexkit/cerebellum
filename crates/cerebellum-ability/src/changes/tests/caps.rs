use serde_json::{json, Value};

use super::{CALENDAR, CONTACTS, NOTES, REMINDERS};
use crate::{
    caps::serialized_string_bytes,
    changes::{decode, Change, DecodeError},
};

const SLOT: &str = "REPLACE_FIELD_VALUE";

struct Field {
    ability: &'static str,
    action: &'static str,
    name: &'static str,
    limit: usize,
    multiline: bool,
    template: String,
}

impl Field {
    fn decode(&self, raw_string_contents: &str) -> Result<Change, DecodeError> {
        let input = self.template.replace(SLOT, raw_string_contents);
        assert!(input.len() < 128 * 1024, "{} hit the raw cap", self.name);
        decode(self.ability, self.action, input.as_bytes())
    }
}

fn fields() -> Vec<Field> {
    let mut fields = Vec::new();
    let mut add = |ability, action, name, limit, multiline, request: Value| {
        fields.push(Field {
            ability,
            action,
            name,
            limit,
            multiline,
            template: request.to_string(),
        });
    };
    for (name, limit, multiline) in [("title", 1024, false), ("notes", 16384, true)] {
        add(
            REMINDERS,
            "reminders.edit",
            name,
            limit,
            multiline,
            json!({
                "list":"L", "id":"I", "revision":"R", "fields":{name:SLOT}
            }),
        );
    }
    for (name, limit, multiline) in [
        ("title", 1024, false),
        ("location", 1024, false),
        ("notes", 16384, true),
    ] {
        add(
            CALENDAR,
            "events.edit",
            name,
            limit,
            multiline,
            json!({
                "calendar":"L", "id":"I", "revision":"R", "fields":{name:SLOT}
            }),
        );
    }
    for name in ["given_name", "family_name", "organization"] {
        add(
            CONTACTS,
            "contacts.edit",
            name,
            1024,
            false,
            json!({
                "group":"L", "id":"I", "revision":"R", "fields":{name:SLOT}
            }),
        );
    }
    for collection in ["phones", "emails"] {
        for name in ["label", "value"] {
            let mut entry = json!({"label":"Home", "value":"A"});
            entry[name] = json!(SLOT);
            add(
                CONTACTS,
                "contacts.edit",
                name,
                256,
                false,
                json!({
                    "group":"L", "id":"I", "revision":"R", "fields":{collection:[entry]}
                }),
            );
        }
    }
    for name in [
        "label",
        "street",
        "city",
        "region",
        "postal_code",
        "country",
    ] {
        let mut entry = json!({"label":null, "street":"A", "city":"", "region":"", "postal_code":"", "country":""});
        entry[name] = json!(SLOT);
        add(
            CONTACTS,
            "contacts.edit",
            name,
            if name == "label" { 256 } else { 1024 },
            name == "street",
            json!({
                "group":"L", "id":"I", "revision":"R", "fields":{"addresses":[entry]}
            }),
        );
    }
    for (name, limit, multiline) in [("title", 1024, false), ("body", 32768, true)] {
        let mut fields = json!({"title":"A"});
        fields[name] = json!(SLOT);
        add(
            NOTES,
            "notes.create",
            name,
            limit,
            multiline,
            json!({
                "folder":"L", "fields":fields
            }),
        );
    }
    add(
        NOTES,
        "notes.append",
        "text",
        32768,
        true,
        json!({
            "folder":"L", "id":"I", "revision":"R", "text":SLOT
        }),
    );
    fields
}

#[test]
fn every_field_cap_counts_decoded_bytes_not_input_spelling() {
    for field in fields() {
        let width_one = "a".repeat(field.limit);
        assert!(
            field.decode(&width_one).is_ok(),
            "{} {}",
            field.action,
            field.name
        );
        assert_eq!(
            field.decode(&(width_one + "a")),
            Err(DecodeError::FieldTooLong),
            "{} {}",
            field.action,
            field.name
        );

        for (escaped, unicode, multiline) in [
            (r#"\""#, r"\u0022", false),
            (r"\\", r"\u005c", false),
            (r"\t", r"\u0009", true),
            (r"\n", r"\u000a", true),
        ] {
            if multiline && !field.multiline {
                continue;
            }
            // Both spellings represent a character with a two-byte serialized cost.
            let at_limit = |spelling: &str| format!("a{}a", spelling.repeat((field.limit - 2) / 2));
            let checked = |spelling| {
                field.decode(&at_limit(spelling)).unwrap_or_else(|code| {
                    panic!("{} {} {spelling}: {code:?}", field.action, field.name)
                })
            };
            let short = checked(escaped);
            let long = checked(unicode);
            assert_eq!(short, long, "{} {}", field.action, field.name);
            for spelling in [escaped, unicode] {
                assert_eq!(
                    field.decode(&(at_limit(spelling) + "a")),
                    Err(DecodeError::FieldTooLong),
                    "{} {} {spelling}",
                    field.action,
                    field.name
                );
            }
        }
        let prefix = "a".repeat(field.limit - 3);
        let unicode = field.decode(&format!(r"{prefix}\u754c")).unwrap();
        assert_eq!(field.decode(&format!("{prefix}界")).unwrap(), unicode);
        assert_eq!(
            field.decode(&format!(r"{prefix}\u754ca")),
            Err(DecodeError::FieldTooLong)
        );
    }
}

#[test]
fn text_controls_do_not_depend_on_json_spelling_or_field_length() {
    for field in fields() {
        for escape in [
            r"\u0000", r"\r", r"\u007f", r"\u0085", r"\u009f", r"\u202a", r"\u202b", r"\u202c",
            r"\u202d", r"\u202e", r"\u2066", r"\u2067", r"\u2068", r"\u2069",
        ] {
            assert_eq!(
                field.decode(&format!("A{escape}B")),
                Err(DecodeError::FieldInvalid),
                "{} {} {escape}",
                field.action,
                field.name
            );
        }
        for escape in [r"\t", r"\n", r"\u2028", r"\u2029"] {
            let result = field.decode(&format!("A{escape}B"));
            assert_eq!(
                result.err(),
                (!field.multiline).then_some(DecodeError::FieldInvalid),
                "{} {} {escape}",
                field.action,
                field.name
            );
        }
        assert!(
            field.decode(r"A\u200dB").is_ok(),
            "{} {}",
            field.action,
            field.name
        );
    }
    for key in ["list", "id", "revision"] {
        for escape in [
            r"\t", r"\n", r"\r", r"\u007f", r"\u0085", r"\u2028", r"\u2029", r"\u202e", r"\u2069",
        ] {
            let mut request = json!({"list":"L", "id":"I", "revision":"R"});
            request[key] = json!(SLOT);
            let input = request.to_string().replace(SLOT, &format!("A{escape}B"));
            assert_eq!(
                decode(REMINDERS, "reminders.complete", input.as_bytes()),
                Err(DecodeError::FieldInvalid),
                "{key} {escape}"
            );
        }
    }
}

#[test]
fn serialized_tab_and_lf_count_two_bytes_even_at_the_single_line_cap() {
    for c in ['\t', '\n'] {
        assert_eq!(
            serialized_string_bytes(&format!("{}{c}", "a".repeat(254))),
            256
        );
        assert_eq!(
            serialized_string_bytes(&format!("{}{c}", "a".repeat(255))),
            257
        );
    }
}
