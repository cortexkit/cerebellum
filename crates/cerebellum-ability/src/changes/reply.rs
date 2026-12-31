//! The shape of the replies to a change. The built-in manifests declare it and
//! the host's replies are tested against it.

use serde_json::{json, Value};

use super::Operation;
use crate::{ids::MAX_ID_BYTES, CheckedSchema};

/// Every code a change can be refused with. Each means that nothing was
/// changed. Refusals that any ability call can get, such as an invalid input,
/// are not listed.
pub const REFUSALS: [&str; 35] = [
    "writes_not_allowed",
    "changes_unavailable",
    "call_key_required",
    "read_required",
    "read_incomplete",
    "item_changed",
    "item_not_found",
    "item_unverifiable",
    "place_unavailable",
    "item_recurring",
    "not_organizer",
    "kind_mismatch",
    "contact_out_of_scope",
    "content_would_be_lost",
    "preview_too_large",
    "approval_changed",
    "declined",
    "expired",
    "withdrawn",
    "cancelled",
    "consent_unavailable",
    "helper_unavailable",
    "not_saved",
    "text_not_found",
    "text_not_unique",
    "text_has_marks",
    "mixed_formatting",
    "over_attachment",
    "note_not_shown",
    "notes_in_use",
    "notes_unresponsive",
    "ticks_not_read",
    "screen_locked",
    "accessibility_permission_unavailable",
    "permission_missing",
];
pub(crate) const ORGANIZER_REFUSAL_COUNT: usize = 23;

/// Checks a reply to `operation`, without the names of the ability, its version
/// and the action that the host adds to a finished call.
pub fn reply_schema(operation: Operation) -> CheckedSchema {
    CheckedSchema::from_checked(output(operation), "output")
}

pub(crate) fn output(operation: Operation) -> Value {
    use Operation::*;

    let refusals = if operation.ability() == super::Ability::Notes {
        &REFUSALS[..]
    } else {
        &REFUSALS[..ORGANIZER_REFUSAL_COUNT]
    };

    let deletion = matches!(
        operation,
        RemindersDelete | EventsDelete | ContactsDelete | NotesDelete
    );
    let mut done = json!({"status": literal("done"), "id": id()});
    let mut done_required = vec!["status", "id"];
    if !deletion {
        done["revision"] = revision();
        done_required.push("revision");
    }
    if operation == NotesAppend {
        done["added_as"] = json!({"type":"string", "enum":["list_item", "unticked_item"]});
    }
    let (message, flag) = (json!({"type": "string"}), json!({"type": "boolean"}));
    json!({"anyOf": [
        object(json!({
            "result": object(done, &done_required), "message": message
        }), &["result"]),
        object(json!({
            "result": object(json!({"status": literal("uncertain")}), &["status"]),
            "effect_status": literal("effect_indeterminate"), "message": message
        }), &["result", "effect_status"]),
        object(json!({
            "outcome": {"type": "string", "enum": refusals},
            "message": message, "retryable": flag
        }), &["outcome"])
    ]})
}

pub(crate) fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
}

pub(crate) fn id() -> Value {
    json!({"type": "string", "minLength": 1, "maxLength": MAX_ID_BYTES, "x-maxUtf8Bytes": MAX_ID_BYTES})
}

pub(crate) fn revision() -> Value {
    json!({"type": "string", "minLength": 1, "maxLength": 128, "x-maxUtf8Bytes": 128})
}

fn literal(word: &str) -> Value {
    json!({"type": "string", "enum": [word]})
}
