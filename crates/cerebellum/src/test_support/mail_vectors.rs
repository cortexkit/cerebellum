//! What the tests of Mail commands share. The Photoshop tests need only [`excludes`],
//! also in a build without the Mail commands.

#[cfg(any(test, app_commands_test_support))]
use std::fs;
#[cfg(any(test, module_fixtures, app_commands_test_support))]
use std::path::PathBuf;

#[cfg(any(test, app_commands_test_support))]
use serde_json::Value;
#[cfg(test)]
use sha2::{Digest, Sha256};

#[cfg(any(test, app_commands_test_support))]
pub const SCOPE: &str = "reviewed-only-scope@example.test";
#[cfg(any(test, app_commands_test_support))]
pub const MESSAGE: &[&str] = &[
    "test@example.com",
    "other@example.com",
    "private-message-marker",
    "private-body-marker",
];
#[cfg(any(test, app_commands_test_support))]
pub const ACCOUNT: &[&str] = &[
    "private-account-id",
    "second-account-id",
    "private-mail-alias@example.net",
    "ineligible@example.net",
];

#[cfg(any(test, app_commands_test_support))]
const RECORDINGS: &str = "apple-mail-v1";
#[cfg(test)]
const EMAIL_SCOPE: &str = "permissions-email-scope-v1";

#[cfg(any(test, module_fixtures, app_commands_test_support))]
pub(super) fn vectors(set: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/vectors")
        .join(set)
}

#[cfg(any(test, app_commands_test_support))]
pub fn recording(name: &str, value: &Value) {
    let bytes = serde_json::to_string_pretty(value).unwrap() + "\n";
    if let Some(output) = std::env::var_os("CEREBELLUM_MAIL_RECORDING_OUTPUT") {
        fs::write(PathBuf::from(output).join(name), bytes).unwrap();
    } else {
        let expected = fs::read_to_string(vectors(RECORDINGS).join(name)).unwrap();
        assert_eq!(expected, bytes, "recording {name}");
    }
}

pub fn excludes(surface: &str, bytes: &[u8], markers: &[&str]) {
    assert!(!bytes.is_empty(), "nothing captured on {surface}");
    for marker in markers {
        assert!(
            !bytes
                .windows(marker.len())
                .any(|part| part == marker.as_bytes()),
            "{surface} leaked {marker}"
        );
    }
}

#[cfg(test)]
pub(super) fn check_sums(set: &str, pin: Option<&str>) {
    let dir = vectors(set);
    let manifest = fs::read_to_string(dir.join("SHA256SUMS")).unwrap();
    if let Some(expected) = pin {
        assert_eq!(format!("{:x}", Sha256::digest(&manifest)), expected);
    }
    let mut files = vec!["SHA256SUMS".to_owned()];
    for line in manifest.lines() {
        let (digest, file) = line.split_once("  ").unwrap();
        assert_eq!(
            format!("{:x}", Sha256::digest(fs::read(dir.join(file)).unwrap())),
            digest,
            "{set}/{file}"
        );
        files.push(file.into());
    }
    files.sort();
    let mut present: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    present.sort();
    assert_eq!(files, present);
}

#[test]
fn apple_mail_vector_checksums() {
    check_sums(
        EMAIL_SCOPE,
        Some("ba6c2584d062f8f29bdf9515033e96ad52162aff336c90014333d26413cdd3af"),
    );
    check_sums(RECORDINGS, None);
}

#[cfg(test)]
pub(crate) fn assert_email_scope_matches_provider_shape(scope: &Value) {
    let published: Value = serde_json::from_slice(
        &fs::read(vectors(EMAIL_SCOPE).join("served-list-new-reader.json")).unwrap(),
    )
    .unwrap();
    let sample = &published["provider_replies"]["cerebellum"]["grants"][0]["email_scope"];
    for (actual, expected) in [(scope, sample), (&scope["account"], &sample["account"])] {
        assert!(actual
            .as_object()
            .unwrap()
            .keys()
            .eq(expected.as_object().unwrap().keys()));
    }
    assert_eq!(scope["method"], sample["method"]);
}
