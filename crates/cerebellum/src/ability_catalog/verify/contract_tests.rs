//! Run the catalog contract's ability-package cases through the staging checks
//! that apply to them: the `ck.json` inventory and the guide rules.
//!
//! Staging answers `package_invalid` with a JSON pointer where the contract's
//! registry answers `manifest_invalid` with a dotted field; the test maps one
//! to the other. The other differences are deliberate, because staging
//! doesn't repeat the registry's publish checks:
//!
//! | Case | Contract | Staging | Why |
//! | --- | --- | --- | --- |
//! | `ability_namespace_missing` | refused, `body.ability.namespace` | accepted | §28.1: readers accept versions published without a namespace. |
//! | `ability_missing_ability` | refused, `body.ability` | refused, `/body/ability/platforms` | Platforms is the first `body.ability` member staging reads. |
//! | `ability_missing_capability` | refused, `body.capability` | refused, `/body/capability/guide` | The guide is the only `body.capability` member staging reads. |
//! | `ability_wrong_prefix` | `name_kind_mismatch`, `name` | accepted here | A publish check; staging matches the name against the pin and `ability.json`. |
//! | `ability_capability_wrong_name`, `ability_capability_version_lowered` | refused, `body.capability.tag` | accepted | Staging never reads the capability tag. |
//! | `ability_platforms_empty`, `_duplicate`, `_unknown` | refused, `body.ability.platforms` | accepted here | Refused later, at `/platforms`, when they differ from `ability.json`'s checked platforms. |
//! | `ability_actions_negative_reads`, `_fractional_reads`, `_negative_acts`, `_fractional_acts` | refused, `body.ability.actions.*` | accepted here | Refused later, at `/body/ability/actions/{reads,acts}`, when the counts are compared with `ability.json`. |
//!
//! "Accepted here" means the `ck.json` stage passes them. These vectors carry
//! placeholder `ability.json` and module bytes, so they can't reach the later
//! steps.

use std::collections::BTreeMap;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{check_guide, parse_inventory, Pin, VerifyError, GUIDE_FIELD, MAX_GUIDE_BYTES};

// Verbatim test-vectors/ck-catalog-v1/ability-package.json from the catalog
// contract, as tagged when the ability namespace (section 28) was added.
fn cases() -> Vec<Value> {
    let vectors: Value =
        serde_json::from_str(include_str!("ck-catalog-v1-ability-package.json")).unwrap();
    assert_eq!(vectors["schema"], "ck-catalog-v1/ability-package");
    vectors["cases"].as_array().unwrap().clone()
}

/// What staging answers for one case: `Ok` or the refusal code and field.
fn staged(case: &Value) -> Result<(), (String, String)> {
    let manifest = case["manifest_text"].as_str().unwrap().as_bytes();
    let ck: Value = serde_json::from_slice(manifest).unwrap();
    // Cerebellum stages a pin the catalog already accepted, so the pin
    // matches the manifest it names.
    let pin: Pin = serde_json::from_value(json!({
        "name": ck["name"], "version": ck["version"], "kind": "ability", "root": true,
        "manifest_sha256": format!("{:x}", Sha256::digest(manifest)),
        "archive_sha256": "0".repeat(64),
    }))
    .unwrap();
    let refusal = |error: VerifyError| {
        let (code, field) = error.refusal().unwrap();
        (code.to_owned(), field)
    };
    let inventory = parse_inventory(manifest, &pin).map_err(refusal)?;
    let guide = STANDARD
        .decode(case["guide_file"]["bytes_base64"].as_str().unwrap())
        .unwrap();
    let (_, listed) = inventory.guide();
    assert!(listed.bytes <= MAX_GUIDE_BYTES, "{}", case["name"]);
    // The vectors' ability.json and module are placeholders, so the operation
    // rule, which needs a real ability manifest, is covered by the check tests.
    check_guide(&guide, inventory.namespace.as_deref(), std::iter::empty())
        .map_err(|_| ("package_invalid".to_owned(), GUIDE_FIELD.to_owned()))
}

/// The contract's dotted field as a JSON pointer, as Cerebellum reports it.
fn pointer(field: &str) -> String {
    format!("/{}", field.replace('.', "/"))
}

#[test]
fn contract_ability_package_cases_match_staging() {
    let mut answers = BTreeMap::new();
    for case in cases() {
        let name = case["name"].as_str().unwrap().to_owned();
        answers.insert(name, (case["expect"].clone(), staged(&case)));
    }
    for (name, (expect, ours)) in &answers {
        let contract_field = expect["field"].as_str().map(pointer);
        let deliberate = match name.as_str() {
            "ability_missing_ability" => Some(Err((
                "package_invalid".to_owned(),
                "/body/ability/platforms".to_owned(),
            ))),
            "ability_missing_capability" => {
                Some(Err(("package_invalid".to_owned(), GUIDE_FIELD.to_owned())))
            }
            "ability_namespace_missing"
            | "ability_wrong_prefix"
            | "ability_capability_wrong_name"
            | "ability_capability_version_lowered"
            | "ability_platforms_empty"
            | "ability_platforms_duplicate"
            | "ability_platforms_unknown"
            | "ability_actions_negative_reads"
            | "ability_actions_fractional_reads"
            | "ability_actions_negative_acts"
            | "ability_actions_fractional_acts" => Some(Ok(())),
            _ => None,
        };
        let expected = match deliberate {
            Some(answer) => answer,
            None if expect["ok"] == true => Ok(()),
            None => Err((
                "package_invalid".to_owned(),
                contract_field.unwrap_or_else(|| panic!("{name}: a refusal names a field")),
            )),
        };
        assert_eq!(ours, &expected, "{name}: contract {expect}");
    }
    assert_eq!(
        answers.len(),
        31,
        "a new contract case needs a staging answer"
    );
}
