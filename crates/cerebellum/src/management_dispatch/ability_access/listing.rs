use std::collections::{BTreeMap, BTreeSet};

use cerebellum_ability::Token;
use serde_json::{json, Value};

use super::{covering, mark_withdrawal, state, MAX_GRANT_ITEMS};
use crate::{
    ability_catalog::{
        lookup::{builtins, builtins_with_guides},
        reconcile::{self, Reconciler},
    },
    ability_grants::{turn_on::AbilityVersion, AbilityGrants, GrantRow, Reach, StoreError},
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
    list(store, planes, catalog, agent, view, false, request_live).map(|(abilities, _)| abilities)
}

pub(super) fn settings_reply(
    store: &AbilityGrants,
    planes: &Planes,
    catalog: Option<&Reconciler>,
    agent: &str,
    local_desktop: bool,
    request_live: impl Fn() -> bool,
) -> Result<Value, StoreError> {
    let (abilities, apple_mail_access) = list(
        store,
        planes,
        catalog,
        agent,
        ListView::Settings,
        local_desktop,
        request_live,
    )?;
    let mut result = json!({"abilities": abilities, "grant_items": {"max": MAX_GRANT_ITEMS}});
    if let Some(access) = apple_mail_access {
        result["apple_mail_access"] = json!(access.as_str());
    }
    Ok(json!({"result": result}))
}

fn list(
    store: &AbilityGrants,
    planes: &Planes,
    catalog: Option<&Reconciler>,
    agent: &str,
    view: ListView,
    summarize_mail: bool,
    request_live: impl Fn() -> bool,
) -> Result<(Vec<Value>, Option<AppleMailAccess>), StoreError> {
    let builtins: Vec<_> = builtins(&planes.management.abilities.abilities)
        .map(|package| {
            let version = AbilityVersion::from_package(&package);
            (package, version)
        })
        .collect();
    let applied = catalog.map(Reconciler::applied_snapshot);
    let checking_empty = summarize_mail && catalog.is_some_and(Reconciler::checking_empty);
    let mail_access = |row: &GrantRow| {
        if let Some((_, version)) = builtins.iter().find(|(_, v)| v.ability == row.ability) {
            return AppleMailAccess::from_grant(allows_apple_mail(
                row,
                &version.reach,
                version.acts,
            ));
        }
        // A catalog entry can never serve a name reserved for a built-in,
        // even on builds that don't offer that built-in.
        if reconcile::builtin(&row.ability) {
            return AppleMailAccess::None;
        }
        let Some((catalog, applied)) = catalog.zip(applied.as_deref()) else {
            return AppleMailAccess::None;
        };
        let Some(installed) = applied.packages.get(&row.ability) else {
            // A restore can bring back grants without bringing back the catalog.
            // Until the first refresh, the saved reach can only signal uncertainty.
            return if applied.never_refreshed() && allows_apple_mail(row, &row.reach, false) {
                AppleMailAccess::Unknown
            } else {
                AppleMailAccess::None
            };
        };
        if !installed.is_root()
            || installed.revoked
            || installed.unsupported.is_some()
            || !catalog_covers(row, &installed.reach_digest, installed.acts)
            || !allows_apple_mail(row, &row.reach, installed.acts)
        {
            return AppleMailAccess::None;
        }
        if checking_empty || catalog.unavailable(installed).is_some() {
            AppleMailAccess::Unknown
        } else {
            AppleMailAccess::Granted
        }
    };
    let relevant = |row: &GrantRow| mail_access(row) != AppleMailAccess::None;
    let ((rows, changes_on), may_miss_row): ((Vec<_>, Vec<_>), bool) = match view {
        ListView::Settings => {
            let (rows, may_miss_row) = store.rows_with_changes(
                agent,
                request_live,
                summarize_mail.then_some(&relevant as &dyn Fn(&GrantRow) -> bool),
            )?;
            (rows.into_iter().unzip(), may_miss_row)
        }
        ListView::Unknown => ((store.rows_for_agent(agent)?, Vec::new()), false),
    };
    let changes_on: BTreeSet<_> = rows
        .iter()
        .zip(changes_on)
        .filter_map(|(row, on)| on.then_some(row.ability.as_str()))
        .collect();
    let apple_mail_access = summarize_mail.then(|| {
        let initial = if may_miss_row {
            AppleMailAccess::Unknown
        } else {
            AppleMailAccess::None
        };
        rows.iter()
            .map(mail_access)
            .chain([initial])
            .max()
            .unwrap_or(initial)
    });
    let rows: BTreeMap<_, _> = rows.iter().map(|row| (row.ability.as_str(), row)).collect();
    let mut entries = BTreeMap::new();
    for (package, version) in builtins {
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
    if let Some((catalog, applied)) = catalog.zip(applied) {
        for (name, installed) in &applied.packages {
            if !installed.is_root() {
                continue;
            }
            // Catalog commits narrow or remove old rows before publishing the new reach.
            let row = rows
                .get(name.as_str())
                .copied()
                .filter(|row| catalog_covers(row, &installed.reach_digest, installed.acts));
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
    Ok((entries.into_values().collect(), apple_mail_access))
}

fn catalog_covers(row: &GrantRow, digest: &str, acts: bool) -> bool {
    row.reach_digest == digest && (row.acts_allowed || !acts)
}

// Ordered so an applicable grant wins even when other rows are uncertain.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum AppleMailAccess {
    None,
    Unknown,
    Granted,
}

impl AppleMailAccess {
    fn from_grant(granted: bool) -> Self {
        if granted {
            Self::Granted
        } else {
            Self::None
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Unknown => "unknown",
            Self::Granted => "granted",
        }
    }
}

fn allows_apple_mail(row: &GrantRow, current: &Reach, acts: bool) -> bool {
    const APPLE_MAIL: &str = "com.apple.mail";
    row.allowed_reach(current, acts).is_some_and(|allowed| {
        allowed.store_ids(Token::Mail.as_str()).is_ok()
            || allowed.mail_address().is_ok()
            || allowed
                .app_commands()
                .is_ok_and(|commands| commands.iter().any(|command| command.app == APPLE_MAIL))
            || allowed.apps().is_ok_and(|apps| {
                apps.iter().any(|app| {
                    app.macos
                        .as_ref()
                        .is_some_and(|mac| mac.bundle_id.eq_ignore_ascii_case(APPLE_MAIL))
                })
            })
    })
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
