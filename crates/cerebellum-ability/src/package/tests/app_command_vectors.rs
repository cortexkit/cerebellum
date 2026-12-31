use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{load_bytes, load_dir, parse_builtin, refused, TestDir};
use crate::{
    app_command::AppCommand,
    canonical::canonical_json_bytes,
    package::{
        builtin_names, review_manifest, valid_namespace, PackageReason, ReviewedManifest,
        MAIL_ADDRESS, PHOTOSHOP_EXPORT,
    },
};

const PRIVATE_MARKER: &str = "corpus-private-marker";

mod drafts;
mod inventory;
mod joins;
mod v2;

fn corpus() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/app-commands-v1")
}

fn read_json(path: &Path) -> Value {
    let bytes = fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_slice(&bytes).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn historical_reserved_names() -> Vec<&'static str> {
    // The pinned app-command vectors predate Mail to one address, Photoshop export and Notes.
    let mut reserved_names: Vec<_> = builtin_names()
        .filter(|name| ![MAIL_ADDRESS, PHOTOSHOP_EXPORT, crate::package::NOTES_NAME].contains(name))
        .collect();
    reserved_names.sort_unstable();
    reserved_names
}

#[test]
fn registry_vector_matches_canonical_production_metadata() {
    let spec = AppCommand::MailCreateDraft.spec();
    let registry = json!({
        "version": 1,
        "commands": [{
            "platform": spec.platform,
            "app": spec.app,
            "command": spec.command,
            "outside": spec.outside,
            "label": spec.label,
        }],
        "reserved_names": historical_reserved_names(),
    });
    assert_eq!(
        fs::read(corpus().join("registry.json")).unwrap(),
        canonical_json_bytes(&registry),
    );
}

fn identity_matches(manifest: &Value, catalog: &Value) -> bool {
    ["name", "version"].into_iter().all(|member| {
        manifest[member]
            .as_str()
            .is_some_and(|value| catalog[member].as_str() == Some(value))
    })
}

fn manifest_pin_matches(raw: &[u8], catalog: &Value) -> bool {
    let Some(files) = catalog["files"].as_array() else {
        return false;
    };
    let mut pins = files.iter().filter(|file| file["path"] == "ability.json");
    let pin = json!({
        "path": "ability.json",
        "sha256": format!("{:x}", Sha256::digest(raw)),
        "bytes": raw.len(),
    });
    pins.next() == Some(&pin) && pins.next().is_none()
}

fn check_manifest_pair(case: &str, raw: &[u8], catalog: &Value) {
    // Review consumes the raw bytes separately. This permissive decode reads
    // identity even for fixtures that review must reject for duplicate members.
    let manifest: Value = serde_json::from_slice(raw).unwrap();
    assert!(identity_matches(&manifest, catalog), "{case}: identity");
    assert!(
        manifest_pin_matches(raw, catalog),
        "{case}: ability.json pin"
    );
}

fn check_catalog_example(case: &str, catalog: &Value) {
    assert_eq!(catalog["schema"], "ck-package/v1", "{case}");
    assert_eq!(catalog["kind"], "ability", "{case}");
    let scope = catalog["name"]
        .as_str()
        .unwrap()
        .strip_prefix('@')
        .unwrap()
        .split_once('/')
        .unwrap()
        .0;
    let ability = &catalog["body"]["ability"];
    let namespace = ability["namespace"].as_str().unwrap();
    assert!(valid_namespace(namespace), "{case}: namespace");
    assert_eq!(ability["manifest"], "ability.json", "{case}");
    assert_eq!(
        catalog["body"]["capability"]["tag"],
        format!("ability:{scope}.{namespace}/v1"),
        "{case}",
    );
    assert!(
        catalog["source"]
            .as_str()
            .is_some_and(|url| url.starts_with("https://example.com/")),
        "{case}: source",
    );
}

#[test]
fn manifest_pair_identity_and_file_pin_are_independent() {
    let path = corpus().join("valid-manifest-create");
    let raw = fs::read(path.join("input.json")).unwrap();
    let manifest: Value = serde_json::from_slice(&raw).unwrap();
    let catalog: Value = serde_json::from_slice(&fs::read(path.join("ck.json")).unwrap()).unwrap();
    check_manifest_pair("valid-manifest-create", &raw, &catalog);

    for (field, wrong_value) in [
        ("name", "@acme/ability-wrong-identity"),
        ("version", "1.0.1"),
    ] {
        let mut wrong_identity = catalog.clone();
        wrong_identity[field] = json!(wrong_value);
        assert!(!identity_matches(&manifest, &wrong_identity), "{field}");
        assert!(manifest_pin_matches(&raw, &wrong_identity), "{field}");
    }

    let mut changed_bytes = raw.clone();
    changed_bytes.push(b' ');
    let same_manifest: Value = serde_json::from_slice(&changed_bytes).unwrap();
    assert!(identity_matches(&same_manifest, &catalog));
    assert!(!manifest_pin_matches(&changed_bytes, &catalog));
}

fn manifest_acceptance(reviewed: &ReviewedManifest) -> Value {
    let commands: Vec<_> = reviewed
        .commands()
        .iter()
        .map(|checked| {
            json!({
                "command": checked.command().spec().command,
                "operation": checked.operation(),
            })
        })
        .collect();
    json!({
        "kind": "manifest",
        "reach_digest": reviewed.reach_digest(),
        "commands": commands,
    })
}

#[test]
fn manifest_vectors_match_review_and_keep_loaders_closed() {
    let cases = inventory::cases("manifest");
    let mut accepted = Vec::new();
    let mut review_only_reasons = Vec::new();
    for case in cases.keys().map(String::as_str) {
        let path = corpus().join(case);
        let raw = fs::read(path.join("input.json")).unwrap();
        let catalog = read_json(&path.join("ck.json"));
        let mut expected = read_json(&path.join("expected.json"));
        // V2 permits two entries, so the duplicate now reaches the binding check.
        if case == "invalid-manifest-duplicate-list" {
            assert_eq!(
                expected,
                json!({
                    "kind": "manifest", "field": "/reach/app_commands", "reason": "count_out_of_range"
                })
            );
            expected = json!({
                "kind": "manifest", "field": "/reach/app_commands/1/command", "reason": "binding_duplicate"
            });
        }
        check_manifest_pair(case, &raw, &catalog);
        check_catalog_example(case, &catalog);
        match review_manifest(&raw) {
            Ok(reviewed) => {
                assert!(case.starts_with("valid-"), "{case}");
                assert_eq!(manifest_acceptance(&reviewed), expected, "{case}");
                accepted.push(case);
                if reviewed.commands().is_empty() {
                    let loaded = load_bytes(&raw, Vec::new()).unwrap();
                    assert_eq!(reviewed.reach_digest(), loaded.reach_digest(), "{case}");
                } else {
                    check_loader_refusals(&raw, catalog["name"].as_str().unwrap());
                }
            }
            Err(error) => {
                assert!(case.starts_with("invalid-"), "{case}");
                for diagnostic in [&error.field, &error.to_string(), &format!("{error:?}")] {
                    assert!(!diagnostic.contains(PRIVATE_MARKER), "{case}: echoed a key");
                    assert!(!diagnostic.contains('\u{1}'), "{case}: echoed a control");
                }
                assert_eq!(
                    json!({"kind": "manifest", "field": error.field, "reason": error.reason.as_str()}),
                    expected,
                    "{case}",
                );
                if matches!(
                    error.reason,
                    PackageReason::ReachMixed | PackageReason::CommandNotActing
                ) {
                    review_only_reasons.push(error.reason);
                }
            }
        }
    }
    inventory::check_controls(&cases, &accepted);
    assert_eq!(
        accepted,
        [
            "valid-manifest-compose",
            "valid-manifest-create",
            "valid-manifest-ordinary",
        ],
    );
    assert!(review_only_reasons.contains(&PackageReason::ReachMixed));
    assert!(review_only_reasons.contains(&PackageReason::CommandNotActing));
}

fn check_loader_refusals(raw: &[u8], name: &str) {
    let temp = TestDir::new();
    let dir = temp.package(name, raw, &[]);
    for package in [
        load_bytes(raw, Vec::new()),
        load_dir(&dir),
        parse_builtin(raw),
    ] {
        refused(package, "/reach/app_commands", PackageReason::MemberUnknown);
    }
}
