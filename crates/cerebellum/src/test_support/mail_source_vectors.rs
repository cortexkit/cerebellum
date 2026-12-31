use std::{collections::HashMap, path::PathBuf};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde_json::{json, Value};

use super::{
    mail_vectors::check_sums,
    organizer_vectors::{compare_samples, read_samples, write_samples},
};

const SET: &str = "mail-source-v1";
const RECORD: &str = "CEREBELLUM_MAIL_SOURCE_RECORDING_OUTPUT";

#[derive(Default)]
pub(crate) struct Samples {
    rows: Vec<Value>,
    tokens: HashMap<String, String>,
}

impl Samples {
    pub(crate) fn push(&mut self, case: &str, caller: &str, request: Value, reply: Value) {
        let mut sample =
            json!({"case": case, "caller": caller, "request": request, "reply": reply});
        // Keep equality across replies and later requests, replacing only the
        // random bytes of the opaque tokens after the handler has used them.
        for (path, prefix, required) in [
            ("/request/params/accepted_position", "mp-", false),
            ("/request/params/discard_batch_ref", "mb-", false),
            ("/request/params/settle_previous/position", "mp-", false),
            ("/request/params/settle_previous/batch_ref", "mb-", false),
            ("/request/params/gap_id", "mg-", false),
            ("/reply/result/position", "mp-", true),
            ("/reply/result/batch_ref", "mb-", true),
            ("/reply/result/gap/gap_id", "mg-", true),
        ] {
            let Some(value) = sample.pointer_mut(path).filter(|value| !value.is_null()) else {
                continue;
            };
            let token = value.as_str().unwrap();
            let Some(bytes) = token.strip_prefix(prefix) else {
                assert!(!required, "{case}: unexpected {path}: {token}");
                continue;
            };
            assert_eq!(
                URL_SAFE_NO_PAD.decode(bytes).unwrap().len(),
                16,
                "{case}: {path}"
            );
            let next = (self.tokens.len() as u128 + 1).to_be_bytes();
            let token = self
                .tokens
                .entry(token.into())
                .or_insert_with(|| format!("{prefix}{}", URL_SAFE_NO_PAD.encode(next)));
            *value = json!(token);
        }
        self.rows.push(sample);
    }

    pub(crate) fn check(self, name: &str) {
        let samples = Value::Array(self.rows);
        if let Some(dir) = std::env::var_os(RECORD) {
            write_samples(PathBuf::from(dir), name, &samples);
        } else {
            compare_samples(name, &samples, &read_samples(SET, name));
        }
    }
}

#[test]
fn mail_source_vectors_checksums() {
    if std::env::var_os(RECORD).is_none() {
        check_sums(SET, None);
    }
}
