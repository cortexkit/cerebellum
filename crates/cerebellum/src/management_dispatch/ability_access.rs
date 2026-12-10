//! Settings operations for per-agent ability access.

use std::{collections::BTreeMap, convert::Infallible, sync::Arc};

use cerebellum_ability::{
    package::{builtin_manifest, parse_builtin, Package},
    Platform,
};
use serde_json::{json, Map, Value};
use subc_protocol::{call_mode::CallMode, Frame, Principal, RouteTarget};
use tokio::sync::mpsc;

use crate::ability_grants::{
    card_picks::{OfferedPicks, PickError, PickRequest, Target},
    turn_on::AbilityVersion,
    AccessState, GrantRow, NamedResolution, StoreError,
};
use crate::{AcceptedBindFacts, ModuleError, Planes, RouteSurface, TerminalArbiter};

pub(crate) const CHOICES: &str = "ability_access.choices";
pub(crate) const GRANT: &str = "ability_access.grant";
pub(crate) const REVOKE: &str = "ability_access.revoke";
pub(crate) const GET: &str = "ability_access.get";
pub(crate) const LIST: &str = "ability_access.list";

pub(crate) fn is_operation(method: &str) -> bool {
    matches!(method, CHOICES | GRANT | REVOKE | GET | LIST)
}

pub(crate) fn is_phone(principal: Option<&Principal>) -> bool {
    matches!(principal, Some(Principal::Reserved { module_id })
        if module_id.strip_prefix("fed-phone:").is_some_and(|id| !id.is_empty()))
}

pub(crate) fn bind_admitted(principal: &Option<Principal>, target: &RouteTarget) -> bool {
    RouteSurface::from_target(target) == RouteSurface::Management && is_phone(principal.as_ref())
}

/// Settings requests never settle conversation cards, so dispatch them before
/// resolving a session or draining its consent answers. Also send phone routes
/// to the management dispatcher before any other surface can handle them.
pub(crate) fn dispatch_before_session(frame: &Frame, facts: &AcceptedBindFacts) -> bool {
    facts.surface == RouteSurface::Management
        && (is_phone(facts.principal.as_ref())
            || serde_json::from_slice::<Value>(&frame.body)
                .ok()
                .is_some_and(|body| body["method"].as_str().is_some_and(is_operation)))
}

#[derive(Clone, Copy)]
enum Caller {
    Desktop,
    Phone,
    Prefrontal,
}

fn admit(facts: &AcceptedBindFacts, method: &str) -> Option<Caller> {
    if facts.flow_id.is_some()
        || facts
            .scope
            .as_ref()
            .is_some_and(|s| s.attributes.flow_id.is_some())
        || facts.acts_as_agent
        || facts.agent_project_id_attested
        || facts.call_mode != CallMode::Classic
        || facts.codemode_head.is_some()
    {
        return None;
    }
    let principal = facts.principal.as_ref();
    if principal == Some(&Principal::Direct)
        && facts
            .operator_app
            .as_ref()
            .is_some_and(|app| app.app == "alfonso-desktop")
    {
        Some(Caller::Desktop)
    } else if is_phone(principal) {
        let production = facts.peer_build.as_deref() == Some("production");
        (method == LIST || (production && matches!(method, CHOICES | GRANT | REVOKE)))
            .then_some(Caller::Phone)
    } else if principal.is_some_and(cerebellum_core::principal::is_prefrontal)
        && matches!(method, REVOKE | GET | LIST)
    {
        Some(Caller::Prefrontal)
    } else {
        None
    }
}

struct Params<'a> {
    agent_id: &'a str,
    ability: &'a str,
}

impl<'a> Params<'a> {
    fn parse(method: &str, request: &'a Map<String, Value>) -> Result<Self, Value> {
        let params = member(request, "params", "/params", Value::as_object)?;
        let allowed: &[_] = match method {
            LIST => &["agent_id"],
            GRANT => &["agent_id", "ability", "reach_digest", "picks"],
            _ => &["agent_id", "ability"],
        };
        if let Some(key) = params
            .keys()
            .filter(|key| !allowed.contains(&key.as_str()))
            .min()
        {
            return Err(invalid(pointer("", key), "unknown_field"));
        }
        let agent_id = member(params, "agent_id", "/agent_id", Value::as_str)?;
        if !(1..=128).contains(&agent_id.len()) || !agent_id.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(invalid("/agent_id", "invalid_value"));
        }
        let ability = if method == LIST {
            ""
        } else {
            let ability = member(params, "ability", "/ability", Value::as_str)?;
            if !valid_ability(ability) {
                return Err(invalid("/ability", "invalid_value"));
            }
            ability
        };
        if method == GRANT {
            member(params, "reach_digest", "/reach_digest", Value::as_str)?;
            let picks = member(params, "picks", "/picks", Value::as_object)?;
            for (section, ids) in picks {
                let path = pointer("/picks", section);
                let ids = ids.as_array().ok_or_else(|| invalid(&path, "wrong_type"))?;
                if let Some(index) = ids.iter().position(|id| !id.is_string()) {
                    return Err(invalid(format!("{path}/{index}"), "wrong_type"));
                }
            }
        }
        Ok(Self { agent_id, ability })
    }
}

fn member<'a, T>(
    object: &'a Map<String, Value>,
    key: &str,
    path: &str,
    convert: impl FnOnce(&'a Value) -> Option<T>,
) -> Result<T, Value> {
    let value = object
        .get(key)
        .ok_or_else(|| invalid(path, "missing_field"))?;
    convert(value).ok_or_else(|| invalid(path, "wrong_type"))
}

fn pointer(parent: &str, member: &str) -> String {
    format!("{parent}/{}", member.replace('~', "~0").replace('/', "~1"))
}

fn invalid(field: impl AsRef<str>, reason: &str) -> Value {
    json!({"outcome": "invalid_request", "detail": {"field": field.as_ref(), "reason": reason}})
}

fn valid_ability(ability: &str) -> bool {
    // Same grammar and bounds as the ck-ability/1 package manifest name.
    fn part(s: &str, max: usize) -> bool {
        fn alnum(b: u8) -> bool {
            b.is_ascii_lowercase() || b.is_ascii_digit()
        }
        s.len() <= max
            && s.bytes().next().is_some_and(alnum)
            && s.bytes().all(|b| alnum(b) || b == b'-')
    }
    ability
        .strip_prefix('@')
        .and_then(|s| s.split_once("/ability-"))
        .is_some_and(|(scope, name)| part(scope, 64) && part(name, 56))
}

fn builtins(platform: Platform) -> impl Iterator<Item = Package> {
    platform.tokens().iter().map(|&token| {
        parse_builtin(builtin_manifest(token)).expect("the compiled-in ability manifest is valid")
    })
}

fn state(row: Option<&GrantRow>) -> AccessState {
    if row.is_some() {
        AccessState::Granted
    } else {
        AccessState::None
    }
}

fn covering<'a>(row: Option<&'a GrantRow>, version: &AbilityVersion) -> Option<&'a GrantRow> {
    row.filter(|row| row.covers(&version.reach, version.acts))
}

fn surviving_ids(offer: &OfferedPicks, row: &GrantRow, version: &AbilityVersion) -> Value {
    let picks = row.preselected_picks(&version.reach, |_, _| true);
    let sections = offer.card_picks.sections.iter().filter_map(|section| {
        let ids: Vec<_> = section
            .options
            .iter()
            .filter(|option| match offer.target(section.key, &option.id) {
                Some(Target::App(app)) => picks.apps.contains(app),
                Some(Target::Site(site)) => picks.sites.contains(site),
                Some(Target::Store { token, id }) => picks
                    .stores
                    .get(token.as_str())
                    .is_some_and(|listed| listed.contains(id)),
                None => false,
            })
            .map(|option| &option.id)
            .collect();
        (!ids.is_empty()).then(|| (section.key.to_string(), json!(ids)))
    });
    Value::Object(sections.collect())
}

fn refusal(outcome: &str) -> Value {
    json!({"outcome": outcome})
}

fn pick_refusal(error: PickError) -> Option<Value> {
    let mut reply = refusal(error.code()?);
    if let Some(remedy) = error.remedy() {
        reply["remedy"] = json!(remedy);
    }
    if let PickError::StoreUnavailable { token, reason } = error {
        reply["detail"] = json!({"token": token, "reason": reason});
    }
    Some(reply)
}

pub(super) async fn handle(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    planes: &Planes,
    method: &str,
    request: &Map<String, Value>,
) -> Result<(), ModuleError> {
    let gate =
        TerminalArbiter::current().unwrap_or_else(|| Arc::new(TerminalArbiter::new(frame.clone())));
    let reply = match admit(facts, method) {
        None => Some(refusal("operator_authority_required")),
        Some(caller) => match Params::parse(method, request) {
            Err(error) => Some(error),
            Ok(params) => dispatch(planes, facts, gate.clone(), method, caller, params)
                .await
                .unwrap_or_else(|error| Some(refusal(error.code()))),
        },
    };
    if let Some(reply) = reply.filter(|_| !gate.gate.stopped()) {
        let header = &frame.header;
        crate::send_tool_response(
            writer,
            header.ver,
            header.channel,
            header.epoch,
            header.corr,
            reply,
        )
        .await?;
    }
    Ok(())
}

async fn dispatch(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    gate: Arc<TerminalArbiter>,
    method: &str,
    caller: Caller,
    params: Params<'_>,
) -> Result<Option<Value>, StoreError> {
    let store = planes
        .management
        .ability_grants
        .as_ref()
        .ok_or(StoreError::DataHomeUnavailable)?;
    let platform = planes.management.abilities.platform;
    if method == LIST {
        let rows: BTreeMap<_, _> = store
            .rows_for_agent(params.agent_id)?
            .into_iter()
            .map(|row| (row.ability.clone(), row))
            .collect();
        let abilities: BTreeMap<_, _> = builtins(platform)
            .map(|package| {
                let version = AbilityVersion::from_package(&package);
                let row = covering(rows.get(&version.ability), &version);
                let entry = json!({"ability": version.ability, "state": state(row).as_str(),
                "durable": row.is_some_and(GrantRow::durable)});
                (version.ability, entry)
            })
            .collect();
        return Ok(Some(
            json!({"result": {"abilities": abilities.into_values().collect::<Vec<_>>()}}),
        ));
    }

    let resolve =
        || Ok::<_, Infallible>(builtins(platform).find(|p| p.manifest()["name"] == params.ability));
    if method == GRANT {
        // Check the store and name without creating a row or triggering Removal.
        // Until confirmation is wired, this path must not mutate the store.
        store.snapshot(params.agent_id, params.ability)?;
        let outcome = match resolve() {
            Ok(Some(_)) => {
                json!({"outcome": "operator_confirmation_unavailable", "detail": {"reason": "unsupported"}})
            }
            Ok(None) => refusal("ability_unknown"),
            Err(error) => match error {},
        };
        return Ok(Some(outcome));
    }
    let publish = |change| planes.calls.events.ability_access_changed(change);
    // The store owns and invalidates its pending turn-on offers under the lock.
    let invalidate_external = |_: &str| Default::default();
    if method == REVOKE {
        let state = store.revoke_named(
            params.agent_id,
            params.ability,
            resolve,
            invalidate_external,
            publish,
        )?;
        return Ok(Some(json!({"result": {"state": state.as_str()}})));
    }

    let (package, grant) = match store.resolve_named(
        params.agent_id,
        params.ability,
        resolve,
        invalidate_external,
        publish,
    )? {
        NamedResolution::Resolved { ability, grant } => (ability, grant),
        NamedResolution::Missing(missing) => return Ok(Some(refusal(missing.code()))),
        NamedResolution::Invalid(error) => match error {},
    };
    let version = AbilityVersion::from_package(&package);
    let row = covering(grant.row.as_ref(), &version);
    if method == GET {
        return Ok(Some(json!({"result": {"state": state(row).as_str()}})));
    }
    let request = match caller {
        Caller::Desktop => PickRequest::DesktopChoices,
        Caller::Phone => PickRequest::PhoneChoices,
        Caller::Prefrontal => unreachable!("prefrontal is not admitted to choices"),
    };
    let offer =
        match OfferedPicks::read(planes, facts, gate, &version.reach, request, |_| None).await {
            Ok(offer) => offer,
            Err(error) => return Ok(pick_refusal(error)),
        };
    let mut result = json!({"ability": version.ability, "version": package.manifest()["version"],
        "reach_digest": version.reach_digest, "acts": version.acts, "sections": offer.card_picks.sections});
    if let Some(row) = row {
        result["picks"] = surviving_ids(&offer, row, &version);
    }
    Ok(Some(json!({"result": result})))
}

#[cfg(test)]
mod tests;
