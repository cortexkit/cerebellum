//! `ability_access.automations`: which automations Agent Coordination should
//! keep running on this computer, and for which Fonso.
//!
//! Agent Coordination removes a copy that a complete answer doesn't list, and
//! the copy's memory of what it already reported goes with it. So an answer that
//! may be missing a permission says `complete: false`, and nothing changes then.

use cerebellum_ability::package::{HostBuiltin, HOST_BUILTINS};
use serde_json::{json, Map, Value};

use super::{covering, invalid, member, pointer, resolve_local};
use crate::{
    ability::hidden_builtin,
    ability_grants::{turn_on::AbilityVersion, RowsForAbilities, StoreError},
    Planes,
};

/// Built-ins that have an automation, with its package.
fn with_automation() -> impl Iterator<Item = (&'static HostBuiltin, &'static str)> {
    HOST_BUILTINS
        .iter()
        .filter_map(|builtin| Some((builtin, builtin.automation?)))
}

pub(super) fn reply(planes: &Planes, request: &Map<String, Value>) -> Value {
    let params = match member(request, "params", "/params", Value::as_object) {
        Ok(params) => params,
        Err(refused) => return refused,
    };
    if let Some(key) = params.keys().min() {
        return invalid(pointer("", key), "unknown_field");
    }
    let (complete, items) = read(planes).unwrap_or_default();
    json!({"result": {"complete": complete, "items": items}})
}

/// Whether every live permission is known, and the rows to list. The defaults
/// of the two stand for a grant store that can't be read: unknown, no rows.
fn read(planes: &Planes) -> Result<(bool, Vec<Value>), StoreError> {
    let store = planes
        .management
        .ability_grants
        .as_ref()
        .ok_or(StoreError::DataHomeUnavailable)?;
    let RowsForAbilities {
        rows,
        may_miss_rows,
    } = store
        .rows_for_abilities(|name| with_automation().any(|(builtin, _)| builtin.name == name))?;
    let mut complete = !may_miss_rows;
    let mut items = Vec::new();
    for (builtin, automation) in with_automation() {
        let mut rows = rows
            .iter()
            .filter(|row| row.ability == builtin.name)
            .peekable();
        if hidden_builtin(planes.management.abilities.platform, builtin.name) {
            // The permission stays saved for a build that offers the ability.
            complete &= rows.peek().is_none();
            continue;
        }
        let package = resolve_local(planes, builtin.name)
            .ok()
            .flatten()
            .expect("an offered built-in ability resolves");
        let version = AbilityVersion::from_package(&package);
        items.extend(
            rows.filter(|row| covering(Some(row), &version).is_some())
                .map(|row| {
                    json!({
                        "agent_id": row.agent_id,
                        "ability": row.ability,
                        "package": automation,
                    })
                }),
        );
    }
    Ok((complete, items))
}
