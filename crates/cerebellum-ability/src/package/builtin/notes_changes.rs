use std::sync::OnceLock;

use serde_json::{json, Value};

use crate::{
    changes::{
        reply::{id, object, output, revision},
        Operation,
    },
    Token,
};

use super::{builtin_guide, builtin_manifest};

pub(super) fn manifest() -> &'static [u8] {
    static MANIFEST: OnceLock<Vec<u8>> = OnceLock::new();
    MANIFEST.get_or_init(|| {
        let mut manifest: Value = serde_json::from_slice(builtin_manifest(Token::Notes))
            .expect("compiled-in Notes reader manifest");
        let operations = manifest["operations"]
            .as_array_mut()
            .expect("compiled-in operations");
        let get = operations
            .iter_mut()
            .find(|op| op["name"] == "notes.get")
            .expect("compiled-in Notes get operation");
        let item = &mut get["output"]["properties"]["item"];
        item["properties"]["revision"] = revision();
        item["required"]
            .as_array_mut()
            .expect("compiled-in Note item members")
            .push(json!("revision"));
        operations.extend([
            operation(
                "notes.create",
                Operation::NotesCreate,
                "Create note",
                "Creates a note in the selected folder.",
                &[(
                    "fields",
                    object(
                        json!({"title": text(1, 1024, true), "body": text(0, 32768, true)}),
                        &["title"],
                    ),
                )],
            ),
            operation(
                "notes.append",
                Operation::NotesAppend,
                "Add to note",
                "Adds text on a new line at the end of the note.",
                &[("text", text(1, 32768, true))],
            ),
            operation(
                "notes.edit",
                Operation::NotesEdit,
                "Replace text in note",
                "Replaces exactly one occurrence of the supplied text.",
                &[
                    ("old_text", text(1, 16384, false)),
                    ("new_text", text(0, 32768, false)),
                ],
            ),
            operation(
                "notes.delete",
                Operation::NotesDelete,
                "Delete note",
                "Deletes the note from its folder after approval.",
                &[],
            ),
        ]);
        serde_json::to_vec(&manifest).expect("compiled-in Notes changes manifest")
    })
}

pub(super) fn guide() -> &'static str {
    static GUIDE: OnceLock<String> = OnceLock::new();
    GUIDE.get_or_init(|| {
        let reading = builtin_guide(Token::Notes).replace(
            "It can't change anything.",
            "It can also make changes if the person allows them (see Changes).",
        );
        format!(
            "{reading}\n{}{}",
            include_str!("notes_changes.md"),
            include_str!("organizer_changes/every_change.md")
        )
    })
}

fn operation(
    action: &str,
    operation: Operation,
    title: &str,
    summary: &str,
    members: &[(&str, Value)],
) -> Value {
    let mut properties = json!({"folder": id()});
    let mut required = vec!["folder"];
    if !operation.is_create() {
        properties["id"] = id();
        properties["revision"] = revision();
        required.extend(["id", "revision"]);
    }
    for (name, schema) in members {
        properties[*name] = schema.clone();
        required.push(name);
    }
    json!({"name": action, "title": title, "summary": summary, "acts": false, "changes": true,
        "input": object(properties, &required), "output": output(operation)})
}

fn text(min: usize, max: usize, serialized: bool) -> Value {
    let cap = if serialized {
        "x-maxSerializedBytes"
    } else {
        "x-maxUtf8Bytes"
    };
    json!({"type":"string", "minLength":min, "maxLength":max, cap:max})
}
