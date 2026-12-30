use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::ability_catalog::test_packages::append_ustar;

use super::{path_split, read};

// Verbatim test-vectors/ck-catalog-v1/archive.json from the catalog contract.
fn vectors() -> Value {
    serde_json::from_str(include_str!("ck-catalog-v1-archive.json")).unwrap()
}

fn fixture_bytes(case: &Value, base: &[u8]) -> Vec<u8> {
    if let Some(encoded) = case["archive_base64"].as_str() {
        return STANDARD.decode(encoded).unwrap();
    }
    let build = &case["build"];
    assert_eq!(build["base"], "valid");
    let range = &build["append_empty_members"];
    let (prefix, first) = range["first"].as_str().unwrap().rsplit_once('/').unwrap();
    let (last_prefix, last) = range["last"].as_str().unwrap().rsplit_once('/').unwrap();
    assert_eq!(prefix, last_prefix);
    let mut bytes = base[..base.len() - 1024].to_vec();
    for index in first.parse::<usize>().unwrap()..=last.parse().unwrap() {
        append_ustar(&mut bytes, &format!("{prefix}/{index:04}"), b"");
    }
    bytes.extend_from_slice(&[0; 1024]);
    bytes
}

fn assert_identity(case: &Value, bytes: &[u8]) {
    assert_eq!(bytes.len() as u64, case["archive_bytes"]);
    assert_eq!(
        format!("{:x}", Sha256::digest(bytes)),
        case["archive_sha256"]
    );
}

#[test]
fn contract_archive_vectors_check_every_rule_and_offset() {
    let vectors = vectors();
    let valid = &vectors["valid"];
    let base = fixture_bytes(valid, &[]);
    assert_identity(valid, &base);
    let members = read(&base).unwrap();
    let expected = valid["members"].as_array().unwrap();
    assert_eq!(members.len(), expected.len());
    for member in expected {
        let bytes = members[member["path"].as_str().unwrap()].bytes;
        assert_eq!(bytes.len() as u64, member["bytes"]);
        assert_eq!(format!("{:x}", Sha256::digest(bytes)), member["sha256"]);
    }

    for case in vectors["cases"].as_array().unwrap() {
        let name = &case["name"];
        let bytes = fixture_bytes(case, &base);
        assert_identity(case, &bytes);
        let expect = &case["expect"];
        let result = read(&bytes);
        if expect["ok"] == true {
            let members = result.unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(members.len() as u64, expect["member_count"], "{name}");
        } else {
            let error = result.expect_err(name.as_str().unwrap());
            assert_eq!(error.rule, expect["rule"], "{name}");
            assert_eq!(
                error.offset.map(|offset| offset as u64),
                expect["offset"].as_u64(),
                "{name}"
            );
            assert_eq!(
                error.typeflag.map(|flag| flag.to_string()).as_deref(),
                expect["typeflag"].as_str(),
                "{name}"
            );
        }
    }
}

#[test]
fn contract_path_vectors_check_rules_and_split_boundaries() {
    for case in vectors()["path_cases"].as_array().unwrap() {
        let path = case["path"].as_str().unwrap();
        let result = path_split(path);
        if case["expect"]["ok"] == true {
            let (prefix, name) = result.unwrap_or_else(|rule| panic!("{path:?}: {rule}"));
            assert_eq!(prefix, case["ustar_split"]["prefix"], "{path:?}");
            assert_eq!(name, case["ustar_split"]["name"], "{path:?}");
        } else {
            assert_eq!(result.unwrap_err(), case["expect"]["rule"], "{path:?}");
        }
    }
}
