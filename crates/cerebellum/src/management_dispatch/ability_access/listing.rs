use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use super::{covering, mark_withdrawal, state};
use crate::{
    ability_catalog::{
        lookup::{builtins, builtins_with_guides},
        reconcile::Reconciler,
    },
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
    request_live: impl Fn() -> bool,
) -> Result<Vec<Value>, StoreError> {
    let (rows, changes_on): (Vec<_>, Vec<_>) = match view {
        ListView::Settings => store
            .rows_with_changes(agent, request_live)?
            .into_iter()
            .unzip(),
        ListView::Unknown => (store.rows_for_agent(agent)?, Vec::new()),
    };
    let changes_on: BTreeSet<_> = rows
        .iter()
        .zip(changes_on)
        .filter_map(|(row, on)| on.then_some(row.ability.as_str()))
        .collect();
    let rows: BTreeMap<_, _> = rows.iter().map(|row| (row.ability.as_str(), row)).collect();
    let mut entries = BTreeMap::new();
    for package in builtins(&planes.management.abilities.abilities) {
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
        let names: Vec<_> = manifest["operations"]
            .as_array()
            .expect("validated operations")
            .iter()
            .map(|operation| &operation["name"])
            .collect();
        // Both views list each operation by the exact action `ability_use` takes.
        entry["operations"] = json!(names);
        add_namespace(view, &mut entry, package.namespace());
        if matches!(view, ListView::Settings) {
            mark_withdrawal(planes, agent, &version.ability, row, &mut entry);
            // A client reads a missing member as "not supported here".
            if store.supports_changes(&version.ability) {
                let on = row.is_some() && changes_on.contains(version.ability.as_str());
                entry["changes"] = json!(on);
            }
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
            // Records written before operation names were kept list none.
            if let Some(operations) = &installed.operations {
                entry["operations"] = json!(operations);
            }
            add_namespace(view, &mut entry, installed.namespace.as_deref());
            entries.entry(name.clone()).or_insert(entry);
        }
    }
    Ok(entries.into_values().collect())
}

/// Settings rows carry the namespace codemode names the ability by. A package
/// published without one has no `namespace` member, and codemode leaves it out.
fn add_namespace(view: ListView, entry: &mut Value, namespace: Option<&str>) {
    if let (ListView::Settings, Some(namespace)) = (view, namespace) {
        entry["namespace"] = json!(namespace);
    }
}

/// One row per ability turned on for `agent`, with its guide. A built-in row
/// carries the guide as `guide: {text}`. An installed row carries
/// `guide: {path, sha256}`, naming the guide file in the package's catalog
/// archive, because the installed copy keeps no guide text. Installed
/// abilities that can't be used, or whose copy can't be read, are left out.
/// The caller holds `serving`, as for the list.
pub(crate) fn turned_on_guides(
    store: &AbilityGrants,
    planes: &Planes,
    catalog: Option<&Reconciler>,
    agent: &str,
) -> Result<Vec<Value>, StoreError> {
    let rows = store.rows_for_agent(agent)?;
    let rows: BTreeMap<_, _> = rows.iter().map(|row| (row.ability.as_str(), row)).collect();
    let mut guides = BTreeMap::new();
    for (package, guide) in builtins_with_guides(&planes.management.abilities.abilities) {
        let version = AbilityVersion::from_package(&package);
        if covering(rows.get(version.ability.as_str()).copied(), &version).is_none() {
            continue;
        }
        let manifest = package.manifest();
        let mut entry = json!({
            "ability": version.ability,
            "title": manifest["title"],
            "version": manifest["version"],
            "guide": {"text": guide},
        });
        add_namespace(ListView::Settings, &mut entry, package.namespace());
        guides.insert(version.ability, entry);
    }
    let copies = planes
        .catalog
        .as_ref()
        .and_then(|consumer| consumer.copies.as_ref());
    if let (Some(catalog), Some(copies)) = (catalog, copies) {
        for (name, installed) in &catalog.applied_snapshot().packages {
            let covered = rows.get(name.as_str()).is_some_and(|row| {
                row.reach_digest == installed.reach_digest && (row.acts_allowed || !installed.acts)
            });
            if !installed.is_root()
                || !covered
                || catalog.unavailable(installed).is_some()
                || guides.contains_key(name)
            {
                continue;
            }
            let Ok((path, digest)) = copies.guide_reference(&installed.copy) else {
                continue;
            };
            let mut entry = json!({
                "ability": name,
                "title": installed.title,
                "version": installed.copy.pin.version,
                "guide": {"path": path, "sha256": digest.sha256},
            });
            add_namespace(
                ListView::Settings,
                &mut entry,
                installed.namespace.as_deref(),
            );
            guides.insert(name.clone(), entry);
        }
    }
    Ok(guides.into_values().collect())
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
