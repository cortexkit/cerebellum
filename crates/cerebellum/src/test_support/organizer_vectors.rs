//! The recorded samples in `tests/vectors/ability-changes-v1`. Its README
//! describes the files and how to record them.

use std::{fs, path::PathBuf};

use serde_json::Value;

#[cfg(test)]
use super::mail_vectors::check_sums;
use super::mail_vectors::vectors;

const RECORD: &str = "CEREBELLUM_ORGANIZER_RECORDING_OUTPUT";
const SET: &str = "ability-changes-v1";

/// Record the samples or compare them with the recorded ones. Operation lists
/// can only be recorded and compared on macOS with
/// `CEREBELLUM_ORGANIZER_CHANGES_REVIEW_REVISION` and
/// `CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION` enabled: only that
/// build lists the change operations.
pub fn check(name: &str, mut samples: Value) {
    if let Some(output) = std::env::var_os(RECORD) {
        if !cfg!(organizer_changes_reviewed) && lists_operations(&samples) {
            panic!("this build doesn't list the change operations, so it can't record");
        }
        write_samples(PathBuf::from(output), name, &samples);
        return;
    }
    let mut expected = read_samples(SET, name);
    if !cfg!(organizer_changes_reviewed) {
        for samples in [&mut samples, &mut expected] {
            for sample in samples.as_array_mut().unwrap() {
                let rows = sample.pointer_mut("/reply/result/abilities");
                for row in rows.and_then(Value::as_array_mut).into_iter().flatten() {
                    row.as_object_mut().unwrap().remove("operations").unwrap();
                }
            }
        }
    }
    compare_samples(name, &samples, &expected);
}

fn json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap() + "\n"
}

pub(super) fn write_samples(dir: PathBuf, name: &str, samples: &Value) {
    fs::write(dir.join(name), json(samples)).unwrap();
}

pub(super) fn read_samples(set: &str, name: &str) -> Value {
    serde_json::from_slice(&fs::read(vectors(set).join(name)).unwrap()).unwrap()
}

pub(super) fn compare_samples(name: &str, actual: &Value, expected: &Value) {
    assert_eq!(json(actual), json(expected), "{name}");
}

fn lists_operations(sample: &Value) -> bool {
    match sample {
        Value::Array(values) => values.iter().any(lists_operations),
        Value::Object(members) => {
            members.get("operations").is_some_and(Value::is_array)
                || members.values().any(lists_operations)
        }
        _ => false,
    }
}

#[test]
fn the_sample_checksums_match() {
    check_sums(SET, None);
}
