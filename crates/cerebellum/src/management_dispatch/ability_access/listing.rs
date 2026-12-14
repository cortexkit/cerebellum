use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::{builtins, covering, state};
use crate::{
    ability_catalog::reconcile::Reconciler,
    ability_grants::{turn_on::AbilityVersion, AbilityGrants, GrantRow, StoreError},
    Planes,
};

#[derive(Clone, Copy)]
pub(crate) enum ListView {
    Settings,
    Unknown,
}

/// Both replies use the same published roots. The caller holds `serving` so the
/// snapshot and grant rows describe the same installation transaction.
pub(crate) fn listed_abilities(
    store: &AbilityGrants,
    planes: &Planes,
    catalog: Option<&Reconciler>,
    agent: &str,
    view: ListView,
) -> Result<Vec<Value>, StoreError> {
    let rows = store.rows_for_agent(agent)?;
    let rows: BTreeMap<_, _> = rows.iter().map(|row| (row.ability.as_str(), row)).collect();
    let mut entries = BTreeMap::new();
    for package in builtins(planes.management.abilities.platform) {
        let version = AbilityVersion::from_package(&package);
        let row = covering(rows.get(version.ability.as_str()).copied(), &version);
        let manifest = package.manifest();
        let mut entry = entry(
            view,
            &version.ability,
            &manifest["title"],
            &manifest["version"],
            version.acts,
            row,
        );
        if matches!(view, ListView::Unknown) {
            let names: Vec<_> = manifest["operations"]
                .as_array()
                .expect("validated operations")
                .iter()
                .map(|operation| &operation["name"])
                .collect();
            entry["operations"] = json!(names);
        }
        entries.insert(version.ability, entry);
    }
    if let Some(catalog) = catalog {
        for (name, installed) in &catalog.applied_snapshot().packages {
            if !installed.is_root() {
                continue;
            }
            // Catalog commits narrow or remove old rows before publishing the new reach.
            let row = rows.get(name.as_str()).copied().filter(|row| {
                row.reach_digest == installed.reach_digest && (row.acts_allowed || !installed.acts)
            });
            let mut entry = entry(
                view,
                name,
                &installed.title,
                &installed.copy.pin.version,
                installed.acts,
                row,
            );
            if let Some(code) = catalog.unavailable(installed) {
                entry["unavailable"] = json!(code);
            }
            if let (ListView::Unknown, Some(operations)) = (view, &installed.operations) {
                entry["operations"] = json!(operations);
            }
            entries.entry(name.clone()).or_insert(entry);
        }
    }
    Ok(entries.into_values().collect())
}

fn entry(
    view: ListView,
    ability: &str,
    title: impl serde::Serialize,
    version: impl serde::Serialize,
    acts: bool,
    row: Option<&GrantRow>,
) -> Value {
    match view {
        ListView::Settings => json!({
            "ability": ability,
            "acts": acts,
            "durable": row.is_some_and(GrantRow::durable),
            "state": state(row).as_str(),
            "title": title,
            "version": version,
        }),
        ListView::Unknown => {
            json!({"ability": ability, "title": title, "turned_on": row.is_some()})
        }
    }
}
