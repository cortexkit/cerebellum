use cerebellum_ability::{canonical::canonical_json_bytes, package::Package};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::ability_grants::turn_on::AbilityVersion;

use super::wording::card_block;

pub(crate) enum CheckedPackage<'a> {
    Ability {
        package: &'a Package,
        root: bool,
        dependency_of: &'a [String],
    },
    Other,
}

/// Build a successful check reply from verified packages in request order.
/// A request without an ability cannot supply an install review section.
pub(crate) fn accepted_reply(packages: &[CheckedPackage<'_>]) -> Option<Value> {
    let mut facts = Vec::new();
    let mut roots = Vec::new();
    let mut dependencies = Vec::new();
    for entry in packages {
        let CheckedPackage::Ability {
            package,
            root,
            dependency_of,
        } = entry
        else {
            continue;
        };
        let ability = AbilityVersion::from_package(package);
        let manifest = package.manifest();
        let version = manifest["version"].as_str().expect("validated version");
        facts.push(json!({
            "name": ability.ability,
            "version": version,
            "reach_digest": ability.reach_digest,
            "acts": ability.acts,
        }));

        let block = card_block(
            &ability.ability,
            version,
            manifest["title"].as_str(),
            ability.acts,
            &ability.reach,
            (!*root).then_some(*dependency_of),
        );
        if *root {
            roots.push(block);
        } else {
            dependencies.push(block);
        }
    }
    if facts.is_empty() {
        return None;
    }

    // Keep the digest in request order even though the displayed blocks group roots first.
    let abilities = facts.len();
    let digest = format!(
        "{:x}",
        Sha256::digest(canonical_json_bytes(&Value::Array(facts)))
    );
    roots.extend(dependencies);
    Some(json!({
        "ok": true,
        "card_section": roots.join("\n\n"),
        "card_facts": {"abilities": abilities, "digest": digest},
    }))
}
