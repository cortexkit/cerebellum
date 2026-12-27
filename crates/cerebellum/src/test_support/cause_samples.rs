//! The replies that say what went wrong as facts: each one as recorded in
//! `tests/vectors/causes-v1/`, and what it was before it had any `causes`. The README
//! there says how to record them.

use std::{collections::BTreeMap, fs, path::PathBuf};

use serde_json::Value;
use subc_protocol::{ErrorBody, FrameType};

const RECORD: &str = "CEREBELLUM_RECORD_CAUSES";

/// Bodies from before the replies had `causes`. Never record these again: readers from
/// before that must find exactly the same reply around the new member.
const BEFORE: &str = include_str!("../../tests/fixtures/replies-before-causes.json");

/// The body as it is sent. The members of an error stand in the order of its type.
fn body(ty: FrameType, reply: Value) -> String {
    if ty == FrameType::Error {
        let error: ErrorBody = serde_json::from_value(reply).unwrap();
        serde_json::to_string(&error).unwrap()
    } else {
        reply.to_string()
    }
}

/// The reply without any `causes`, wherever they stand in it.
pub(crate) fn without_causes(mut reply: Value) -> Value {
    fn take(value: &mut Value) {
        match value {
            Value::Object(members) => {
                members.remove("causes");
                members.values_mut().for_each(take);
            }
            Value::Array(items) => items.iter_mut().for_each(take),
            _ => {}
        }
    }
    let only_causes = |detail: &Value| {
        let detail = detail.as_object();
        detail.is_some_and(|detail| detail.len() == 1 && detail.contains_key("causes"))
    };
    if reply.get("detail").is_some_and(only_causes) {
        reply.as_object_mut().unwrap().remove("detail");
    }
    take(&mut reply);
    reply
}

/// Checks a reply against what it was before it had `causes`, or writes it down while
/// recording.
pub(crate) fn sample(name: &str, ty: FrameType, reply: &Value) {
    if let Some(folder) = std::env::var_os(RECORD) {
        let folder = PathBuf::from(folder);
        fs::create_dir_all(&folder).unwrap();
        let body = body(ty, reply.clone()) + "\n";
        fs::write(folder.join(format!("{name}.json")), body).unwrap();
        return;
    }
    let before: BTreeMap<String, String> = serde_json::from_str(BEFORE).unwrap();
    let now = body(ty, without_causes(reply.clone()));
    assert_eq!(before.get(name), Some(&now), "{name}");
}
