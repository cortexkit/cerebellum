use cerebellum_ability::{canonical::canonical_json_bytes, package::Package};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::ability_grants::turn_on::AbilityVersion;

use super::wording::card_block;

#[derive(Default)]
pub(super) struct Review {
    facts: Vec<Value>,
    package_asks: Vec<Value>,
    roots: Vec<String>,
    dependencies: Vec<String>,
}

impl Review {
    /// Keep only review metadata so each package's module can be dropped before the next read.
    pub(super) fn add(
        &mut self,
        package: &Package,
        root: bool,
        dependency_of: &[String],
        asks_false: bool,
    ) {
        let ability = AbilityVersion::from_package(package);
        let manifest = package.manifest();
        let version = manifest["version"].as_str().expect("validated version");
        // Keep one automatic-update decision per package identity. For repeated
        // entries, `asks` can change from false to true, never true to false.
        if let Some(existing) = self.package_asks.iter_mut().find(|entry| {
            entry["package"].as_str() == Some(ability.ability.as_str())
                && entry["version"].as_str() == Some(version)
        }) {
            if !asks_false {
                existing["asks"] = json!(true);
            }
        } else {
            self.package_asks.push(json!({
                "package": ability.ability,
                "version": version,
                "asks": !asks_false,
            }));
        }
        self.facts.push(json!({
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
            (!root && !dependency_of.is_empty()).then_some(dependency_of),
        );
        if root {
            self.roots.push(block);
        } else {
            self.dependencies.push(block);
        }
    }

    pub(super) fn finish(mut self) -> Option<Value> {
        if self.facts.is_empty() {
            return None;
        }

        // Keep the digest in request order even though the displayed blocks group roots first.
        let abilities = self.facts.len();
        let digest = format!(
            "{:x}",
            Sha256::digest(canonical_json_bytes(&Value::Array(self.facts)))
        );
        self.roots.extend(self.dependencies);
        Some(json!({
            "ok": true,
            "card_section": self.roots.join("\n\n"),
            "card_facts": {"abilities": abilities, "digest": digest},
            "package_asks": self.package_asks,
        }))
    }
}
