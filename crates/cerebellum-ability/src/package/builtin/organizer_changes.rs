use std::sync::OnceLock;

use serde_json::{json, Value};

use crate::{
    caps::{ENTRY_BYTES, FREE_TEXT_BYTES},
    changes::{organizer_actions, Operation},
    ids::MAX_ID_BYTES,
    Token,
};

use super::builtin_manifest;

const ORGANIZERS: [Token; 3] = [Token::Calendar, Token::Reminders, Token::Contacts];

/// A compiled-in organizer manifest with the reviewed change operations.
/// The caller still selects the manifest for the active platform.
pub fn builtin_organizer_changes_manifest(token: Token) -> Option<&'static [u8]> {
    let index = ORGANIZERS
        .iter()
        .position(|&organizer| organizer == token)?;
    static MANIFESTS: OnceLock<[Vec<u8>; 3]> = OnceLock::new();
    Some(&MANIFESTS.get_or_init(|| ORGANIZERS.map(manifest))[index])
}

pub(in crate::package) fn is_organizer_changes_manifest(bytes: &[u8]) -> bool {
    ORGANIZERS
        .into_iter()
        .any(|token| builtin_organizer_changes_manifest(token) == Some(bytes))
}

fn manifest(token: Token) -> Vec<u8> {
    let mut manifest: Value =
        serde_json::from_slice(builtin_manifest(token)).expect("compiled-in reader manifest");
    let operations = manifest["operations"]
        .as_array_mut()
        .expect("compiled-in operations");
    for read in operations.iter_mut().filter(|op| {
        matches!(
            op["name"].as_str(),
            Some(
                "events.list"
                    | "events.get"
                    | "reminders.list"
                    | "reminders.get"
                    | "contacts.list"
                    | "contacts.get"
            )
        )
    }) {
        let output = &mut read["output"]["properties"];
        let item = if output.get("item").is_some() {
            &mut output["item"]
        } else {
            &mut output["items"]["items"]
        };
        item["properties"]["revision"] = revision();
    }
    operations.extend(organizer_actions(token).map(|(action, op)| operation(token, action, op)));
    serde_json::to_vec(&manifest).expect("compiled-in organizer manifest")
}

fn operation(token: Token, action: &str, op: Operation) -> Value {
    use Operation::*;

    let (title, summary) = match op {
        RemindersComplete => ("Complete reminder", "Marks a reminder done."),
        RemindersReopen => ("Reopen reminder", "Marks a completed reminder not done."),
        RemindersCreate => ("Create reminder", "Creates a reminder in the selected list."),
        RemindersEdit => ("Edit reminder", "Changes the supplied fields of a reminder."),
        RemindersDelete => ("Delete reminder", "Deletes a reminder from its list."),
        EventsCreate => ("Create event", "Creates an event in the selected calendar. Give either start_ms and end_ms or start_date and end_date. The end is exclusive for all-day events."),
        EventsEdit => ("Edit event", "Changes the supplied fields of an event. To change the time, give both ends in the event's existing time kind."),
        EventsDelete => ("Delete event", "Deletes an event from its calendar."),
        ContactsCreate => ("Create contact", "Creates a contact in the selected group or account. Give a given name, family name or organization."),
        ContactsEdit => ("Edit contact", "Changes the supplied fields of a contact. A supplied phone, email or address array replaces that whole field."),
        ContactsDelete => ("Delete contact", "Deletes a contact from its account and every group."),
        NotesCreate | NotesAppend | NotesEdit | NotesDelete => unreachable!("not an organizer operation"),
    };
    let place = token.info().scope_key;
    let mut properties = json!({place: id()});
    let mut required = vec![place];
    if !op.is_create() {
        properties["id"] = id();
        properties["revision"] = id();
        required.extend(["id", "revision"]);
    }
    if let Some(fields) = fields(op) {
        properties["fields"] = fields;
        required.push("fields");
    }
    let deletion = matches!(op, RemindersDelete | EventsDelete | ContactsDelete);
    json!({"name": action, "title": title, "summary": summary, "acts": false, "changes": true,
        "input": object(properties, &required), "output": output(deletion)})
}

fn fields(op: Operation) -> Option<Value> {
    use Operation::*;

    let title = text(1024, true);
    let notes = nullable(text(FREE_TEXT_BYTES, true));
    let required = if matches!(op, RemindersCreate | EventsCreate) {
        &["title"][..]
    } else {
        &[]
    };
    let properties = match op {
        RemindersCreate | RemindersEdit => {
            json!({"title": title, "notes": notes, "due_ms": nullable(ms())})
        }
        EventsCreate | EventsEdit => json!({
            "title": title, "notes": notes, "location": nullable(text(1024, true)),
            "start_ms": ms(), "end_ms": ms(), "start_date": day(), "end_date": day()
        }),
        ContactsCreate | ContactsEdit => contact_fields(),
        _ => return None,
    };
    // The change decoder also enforces conditions across fields (such as the
    // two exclusive event span shapes), text content, and nonempty edits.
    Some(object(properties, required))
}

fn contact_fields() -> Value {
    const ADDRESS_FIELDS: &[&str] = &[
        "label",
        "street",
        "city",
        "region",
        "postal_code",
        "country",
    ];
    let label = nullable(text(ENTRY_BYTES, true));
    let labeled = object(
        json!({"label": label, "value": text(ENTRY_BYTES, true)}),
        &["label", "value"],
    );
    let address = object(
        json!({"label": label, "street": text(1024, false), "city": text(1024, false),
        "region": text(1024, false), "postal_code": text(1024, false), "country": text(1024, false)}),
        ADDRESS_FIELDS,
    );
    let name = nullable(text(1024, true));
    json!({"given_name": name, "family_name": name, "organization": name,
        "phones": entries(&labeled), "emails": entries(&labeled), "addresses": entries(&address)})
}

fn output(deletion: bool) -> Value {
    let mut done = json!({"status": literal("done"), "id": id()});
    let mut done_required = vec!["status", "id"];
    if !deletion {
        done["revision"] = revision();
        done_required.push("revision");
    }
    let result = |properties, required| {
        object(
            json!({"result": object(properties, required), "message": {"type": "string"}}),
            &["result"],
        )
    };
    let refusal = object(
        json!({"outcome": {"type": "string", "enum": [
        "writes_not_allowed", "changes_unavailable", "call_key_required", "read_required", "read_incomplete",
        "item_changed", "item_not_found", "item_unverifiable", "place_unavailable", "item_recurring",
        "not_organizer", "kind_mismatch", "contact_out_of_scope", "content_would_be_lost", "preview_too_large",
        "approval_changed", "declined", "expired", "withdrawn", "cancelled", "consent_unavailable",
        "helper_unavailable", "not_saved"
    ]}, "message": {"type": "string"}}),
        &["outcome"],
    );
    json!({"anyOf": [
        result(done, &done_required),
        object(json!({
            "result": object(json!({"status": literal("uncertain")}), &["status"]),
            "effect_status": literal("effect_indeterminate"), "message": {"type": "string"}
        }), &["result", "effect_status"]),
        refusal
    ]})
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
}

fn id() -> Value {
    json!({"type": "string", "minLength": 1, "maxLength": MAX_ID_BYTES, "x-maxUtf8Bytes": MAX_ID_BYTES})
}

fn revision() -> Value {
    json!({"type": "string", "minLength": 1, "maxLength": 128, "x-maxUtf8Bytes": 128})
}

fn text(max: usize, nonempty: bool) -> Value {
    json!({"type": "string", "minLength": usize::from(nonempty), "maxLength": max, "x-maxSerializedBytes": max})
}

fn literal(word: &str) -> Value {
    json!({"type": "string", "enum": [word]})
}

fn nullable(schema: Value) -> Value {
    json!({"anyOf": [schema, {"type": "null"}]})
}

fn entries(items: &Value) -> Value {
    json!({"type": "array", "maxItems": 32, "items": items})
}

fn ms() -> Value {
    json!({"type": "integer", "minimum": -9007199254740991i64, "maximum": 9007199254740991i64})
}

fn day() -> Value {
    json!({"type": "string", "format": "date", "minLength": 10, "maxLength": 10})
}

#[cfg(test)]
#[path = "organizer_changes/tests.rs"]
mod tests;
