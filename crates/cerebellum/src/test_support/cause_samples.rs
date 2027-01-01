//! The replies that say what went wrong as facts: each one as recorded in
//! `tests/vectors/causes-v1/`, and what it was before it had any `causes`. The README
//! there says how to record them.

#[cfg(any(test, module_fixtures))]
use std::{collections::BTreeMap, fs, path::PathBuf};

#[cfg(any(test, module_fixtures))]
use cortexkit_causes::Cause;
use serde_json::Value;
#[cfg(any(test, module_fixtures))]
use subc_protocol::{ErrorBody, FrameType};

#[cfg(test)]
use super::mail_vectors::check_sums;
#[cfg(any(test, module_fixtures))]
use super::mail_vectors::vectors;

#[cfg(any(test, module_fixtures))]
const SET: &str = "causes-v1";
#[cfg(any(test, module_fixtures))]
const RECORD: &str = "CEREBELLUM_RECORD_CAUSES";

/// Bodies from before the replies had `causes`. Never record these again.
#[cfg(any(test, module_fixtures))]
const BEFORE: &str = include_str!("../../tests/fixtures/replies-before-causes.json");
#[cfg(any(test, module_fixtures))]
pub(crate) const CATCHING_UP_MESSAGE: &str = "This permission is on hold while this computer checks for changes. Revocation isn’t confirmed yet. Try again in a minute.";

/// Keep comparing the whole historical reply except for the revised revocation wording.
#[cfg(any(test, module_fixtures))]
fn with_current_message(name: &str, before: &str) -> String {
    if name != "permissions.revoke.catching_up" {
        return before.to_owned();
    }
    let mut error: ErrorBody = serde_json::from_str(before).unwrap();
    // A changed decoder must not silently drop fields from the comparison.
    assert_eq!(serde_json::to_string(&error).unwrap(), before, "{name}");
    error.message = CATCHING_UP_MESSAGE.to_owned();
    serde_json::to_string(&error).unwrap()
}

/// The body as it is sent. The members of an error stand in the order of its type.
#[cfg(any(test, module_fixtures))]
fn body(ty: FrameType, reply: Value) -> String {
    if ty == FrameType::Error {
        let error: ErrorBody = serde_json::from_value(reply).unwrap();
        serde_json::to_string(&error).unwrap()
    } else {
        reply.to_string()
    }
}

/// The reply without any `causes`, wherever they stand in it.
pub fn without_causes(mut reply: Value) -> Value {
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

/// Checks that the reply is the recorded one, that it says only what the published list has,
/// and that without its causes it matches the historical reply except for revised wording.
/// Or writes it down while recording.
#[cfg(any(test, module_fixtures))]
pub fn sample(name: &str, ty: FrameType, reply: &Value) {
    let sent = body(ty, reply.clone());
    let mut count = 0;
    each_cause(reply, &mut |cause| {
        count += 1;
        let cause: Cause = serde_json::from_value(cause.clone()).unwrap();
        crate::causes::check(&cause).unwrap_or_else(|error| panic!("{name}: {error}"));
    });
    assert_ne!(count, 0, "{name} doesn't say what went wrong: {sent}");
    let before: BTreeMap<String, String> = serde_json::from_str(BEFORE).unwrap();
    let without = body(ty, without_causes(reply.clone()));
    let expected = before
        .get(name)
        .map(|before| with_current_message(name, before));
    assert_eq!(Some(without), expected, "{name}");

    let (sent, file) = (sent + "\n", format!("{name}.json"));
    if let Some(folder) = std::env::var_os(RECORD) {
        let folder = PathBuf::from(folder);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(file), sent).unwrap();
        return;
    }
    let recorded = fs::read_to_string(vectors(SET).join(file));
    let recorded = recorded.unwrap_or_else(|error| panic!("{name}: {error}"));
    assert_eq!(recorded, sent, "{name}");
}

#[cfg(any(test, module_fixtures))]
fn each_cause(value: &Value, found: &mut impl FnMut(&Value)) {
    match value {
        Value::Object(members) => {
            for (name, member) in members {
                match member.as_array().filter(|_| name == "causes") {
                    Some(causes) => causes.iter().for_each(&mut *found),
                    None => each_cause(member, found),
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| each_cause(item, found)),
        _ => {}
    }
}

/// Some replies need a release key to be compiled in. This runs in every build: the files
/// are what the apps' owners got, and each has a reply from before the causes.
#[test]
fn the_recorded_files_match_their_checksums_and_the_replies_from_before() {
    check_sums(SET, None);
    let before: BTreeMap<String, String> = serde_json::from_str(BEFORE).unwrap();
    for (name, before) in before {
        let text = fs::read_to_string(vectors(SET).join(format!("{name}.json"))).unwrap();
        let reply: Value = serde_json::from_str(&text).unwrap();
        let before: Value = serde_json::from_str(&with_current_message(&name, &before)).unwrap();
        assert_eq!(without_causes(reply), before, "{name}");
    }
}
