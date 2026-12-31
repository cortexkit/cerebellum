//! Revisions bind a Notes read to its content, with or without the text field.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::changes::Operation;

use super::{Field, ListKind};

/// Hash the original text and structure, before rendering or truncating either.
pub fn for_note(
    id: &str,
    folder: &str,
    changed_ms: Option<i64>,
    plaintext: &str,
    field: Option<&Field>,
) -> String {
    let plain = digest(&json!([
        "notes-plaintext/v1",
        id,
        folder,
        changed_ms,
        plaintext
    ]));
    let look = field.map_or_else(
        || "-".to_owned(),
        |field| {
            let runs: Vec<_> = field
                .runs
                .iter()
                .map(|run| {
                    let list = run.format.list.as_ref().map(|item| {
                        let kind = match item.kind {
                            ListKind::Bulleted => "bulleted",
                            ListKind::Numbered => "numbered",
                            ListKind::Checklist => "checklist",
                            ListKind::Unknown => "unknown",
                        };
                        (kind, item.level, item.checked)
                    });
                    let attachment = run.format.attachment.as_ref().map(|item| &item.kind);
                    json!([run.range.len, list, attachment])
                })
                .collect();
            digest(&json!(["notes-field-structure/v1", runs]))
        },
    );
    format!("n1.{plain}.{look}")
}

fn digest(value: &Value) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(value.to_string().as_bytes()))
}

fn valid_digest(input: &str) -> bool {
    input.len() == 43
        && URL_SAFE_NO_PAD
            .decode(input)
            .is_ok_and(|bytes| bytes.len() == 32)
}

fn parts(value: &str) -> Option<(&str, &str)> {
    let (plain, look) = value.strip_prefix("n1.")?.split_once('.')?;
    (valid_digest(plain) && (look == "-" || valid_digest(look))).then_some((plain, look))
}

#[cfg(all(notes_reviewed, organizer_changes_reviewed))]
pub(crate) fn matches_ticks(value: &str, ticks: &Value) -> bool {
    parts(value).is_some_and(|(_, look)| {
        ticks.as_str() == Some(if look == "-" { "not_read" } else { "read" })
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Comparison {
    Same,
    Stale,
    TicksNotRead,
}

/// Delete needs only the plaintext revision. Field changes require the structure
/// that was actually shown to the caller, even if the plaintext is still equal.
pub fn compare(operation: Operation, requested: &str, fresh: &str) -> Comparison {
    let (Some((wanted_plain, wanted_look)), Some((plain, look))) = (parts(requested), parts(fresh))
    else {
        return Comparison::Stale;
    };
    match operation {
        Operation::NotesAppend | Operation::NotesEdit if wanted_look == "-" => {
            Comparison::TicksNotRead
        }
        Operation::NotesAppend | Operation::NotesEdit
            if wanted_plain == plain && wanted_look == look =>
        {
            Comparison::Same
        }
        // Notes reports whole seconds by Apple Event. Checking a list item in
        // the same second as the read can leave this comparison unchanged.
        Operation::NotesDelete if wanted_plain == plain => Comparison::Same,
        _ => Comparison::Stale,
    }
}

#[cfg(test)]
mod tests;
