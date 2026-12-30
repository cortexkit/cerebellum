//! The recorded samples in `tests/vectors/ability-changes-v1`. Its README
//! describes the files and how to record them.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::Value;

use super::mail_vectors::check_sums;

const RECORD: &str = "CEREBELLUM_ORGANIZER_RECORDING_OUTPUT";
const SET: &str = "ability-changes-v1";

/// Record the samples or compare them with the recorded ones. Operation lists
/// can only be recorded and compared on macOS with
/// `CEREBELLUM_ORGANIZER_CHANGES_REVIEW_REVISION` and
/// `CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION` enabled: only that
/// build lists the change operations.
pub(crate) fn check(name: &str, mut samples: Value) {
    let json = |value: &Value| serde_json::to_string_pretty(value).unwrap() + "\n";
    if let Some(output) = std::env::var_os(RECORD) {
        if !cfg!(organizer_changes_reviewed) && lists_operations(&samples) {
            panic!("this build doesn't list the change operations, so it can't record");
        }
        fs::write(PathBuf::from(output).join(name), json(&samples)).unwrap();
        return;
    }
    let vectors = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors");
    let mut expected: Value =
        serde_json::from_slice(&fs::read(vectors.join(SET).join(name)).unwrap()).unwrap();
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
    assert_eq!(json(&samples), json(&expected), "{name}");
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
