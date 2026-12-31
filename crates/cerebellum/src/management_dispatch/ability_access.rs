//! Settings operations for per-agent ability access.

mod automations;
mod chosen;
mod grant;
mod history;
mod listing;
mod mail_address;
mod why;

use std::{collections::BTreeMap, sync::Arc};

use cerebellum_ability::address::same_pick;
#[cfg(test)]
use cerebellum_ability::package::Package;
use cerebellum_core::identity::{PairedBind, PairedDevice};
use serde_json::{json, Map, Value};
use subc_protocol::{call_mode::CallMode, Frame, Principal, RouteTarget};
use tokio::sync::mpsc;

use crate::ability_catalog::{
    lookup::{ability_name_parts, ResolutionError, ResolvedPackage},
    reconcile,
    wording::refusal_text,
};
use crate::ability_grants::{
    card_picks::{OfferedPicks, PickError, PickRequest, Target},
    turn_on::AbilityVersion,
    AbilityGrants, AccessState, GrantRow, NamedResolution, Snapshot, StoreError,
};
use crate::mail_handoffs::Settlement;
use crate::{AcceptedBindFacts, ModuleError, Planes, RouteSurface, TerminalArbiter};

pub(crate) use listing::{listed_abilities, ListView};

pub(crate) const CHOICES: &str = "ability_access.choices";
pub(crate) const GRANT: &str = "ability_access.grant";
pub(crate) const REVOKE: &str = "ability_access.revoke";
pub(crate) const GET: &str = "ability_access.get";
pub(crate) const LIST: &str = "ability_access.list";
/// Guides for the abilities turned on for one agent, for prefrontal's knowhow.
pub(crate) const GUIDES: &str = "ability_access.guides";
/// The automations whose abilities are on, for every agent on this computer.
pub(crate) const AUTOMATIONS: &str = "ability_access.automations";

pub(crate) fn is_operation(method: &str) -> bool {
    matches!(
        method,
        CHOICES | GRANT | REVOKE | GET | LIST | GUIDES | AUTOMATIONS
    )
}

/// Whether Callosum opened this route for a paired phone or app. Such a route
/// reaches only the ability settings operations `admit` allows it.
pub(crate) fn is_paired_device(facts: &AcceptedBindFacts) -> bool {
    facts.surface == RouteSurface::Management
        && facts.paired_device.is_some()
        && matches!(&facts.principal, Some(Principal::Reserved { module_id })
            if module_id == cerebellum_core::identity::PAIRED_DEVICE_CARRIER)
}

/// A bind classified as a paired device is admitted to the management surface
/// alone; it does not make the device a first-party caller and opens no other
/// surface.
pub(crate) fn bind_admitted(paired: PairedBind, target: &RouteTarget) -> bool {
    RouteSurface::from_target(target) == RouteSurface::Management && paired.device().is_some()
}

/// Settings requests never settle conversation cards, so dispatch them before
/// resolving a session or draining its consent answers. Also send paired-device
/// routes to the management dispatcher before any other surface can handle them.
pub(crate) fn dispatch_before_session(frame: &Frame, facts: &AcceptedBindFacts) -> bool {
    facts.surface == RouteSurface::Management
        && (is_paired_device(facts)
            || serde_json::from_slice::<Value>(&frame.body)
                .ok()
                .is_some_and(|body| {
                    body["method"].as_str().is_some_and(|method| {
                        is_operation(method)
                            || method == crate::management::DETECT_BROWSER
                            || method == crate::management::RESTORE_HERE
                            || super::is_permission_checklist_operation(method)
                            || super::is_permission_windows(method)
                    })
                }))
}

#[derive(Clone, Copy)]
enum Caller {
    Desktop,
    /// A paired phone or app relayed by Callosum.
    Device,
    Prefrontal,
    /// A flow or codemode program run, which may list only its own agent's abilities.
    AgentRun,
}

pub(super) fn outside_agent_run(facts: &AcceptedBindFacts) -> bool {
    facts.flow_id.is_none()
        && facts.codemode_head.is_none()
        && !facts
            .scope
            .as_ref()
            .is_some_and(|s| s.attributes.flow_id.is_some())
        && !facts.acts_as_agent
        && !facts.agent_project_id_attested
        && facts.call_mode == CallMode::Classic
}

pub(super) fn desktop_operator(facts: &AcceptedBindFacts) -> bool {
    outside_agent_run(facts)
        && facts.principal == Some(Principal::Direct)
        && facts
            .operator_app
            .as_ref()
            .is_some_and(|app| app.app == "alfonso-desktop")
}

/// Local management queries also accept scripts that the daemon names as
/// direct callers without an operator app stamp.
pub(crate) fn local_operator(facts: &AcceptedBindFacts) -> bool {
    facts.surface == RouteSurface::Management
        && facts.scope.is_none()
        && facts.paired_device.is_none()
        && (desktop_operator(facts)
            || (outside_agent_run(facts)
                && facts.principal == Some(Principal::Direct)
                && facts.operator_app.is_none()))
}

fn admit(facts: &AcceptedBindFacts, method: &str) -> Option<Caller> {
    // Use the same agent authority as `ability_use` without borrowing the
    // linked head's operator authority. `handle` checks the requested agent.
    if facts.flow_id.is_some() || facts.codemode_head.is_some() {
        return (method == LIST && crate::ability_use::agent(facts).is_some())
            .then_some(Caller::AgentRun);
    }
    if desktop_operator(facts) {
        // Agent Coordination alone reads which automations should run.
        return (method != AUTOMATIONS).then_some(Caller::Desktop);
    }
    if !outside_agent_run(facts) {
        return None;
    }
    let principal = facts.principal.as_ref();
    if let Some(device) = facts.paired_device.filter(|_| is_paired_device(facts)) {
        // A production phone and a paired app may change access; a phone
        // without the daemon's production stamp may only read it.
        let changes = matches!(device, PairedDevice::ProductionPhone | PairedDevice::App);
        (method == LIST || (changes && matches!(method, CHOICES | GRANT | REVOKE)))
            .then_some(Caller::Device)
    } else if principal.is_some_and(cerebellum_core::principal::is_prefrontal)
        && matches!(method, REVOKE | GET | LIST | GUIDES | AUTOMATIONS)
    {
        Some(Caller::Prefrontal)
    } else {
        None
    }
}

struct Params<'a> {
    agent_id: &'a str,
    /// Empty for the list operations and for a grant in the `items` form.
    ability: &'a str,
    grant: Option<GrantParams<'a>>,
    /// A grant of several abilities under one operator confirmation.
    items: Option<Vec<GrantItem<'a>>>,
}

struct GrantParams<'a> {
    reach_digest: &'a str,
    picks: RequestedPicks<'a>,
    changes: Option<bool>,
    changes_path: String,
}

enum RequestedPicks<'a> {
    Options(BTreeMap<String, Vec<String>>),
    MailAddress(Option<&'a Value>),
}

/// One ability of a grant in the `items` form, shaped like the single form.
struct GrantItem<'a> {
    ability: &'a str,
    grant: GrantParams<'a>,
}

/// Advertises that `ability_access.grant` accepts `params.items`.
pub(crate) const GRANT_ITEMS_CAPABILITY: &str = "ability-access-grant-items/v1";

/// The most abilities one `items` grant may turn on.
const MAX_GRANT_ITEMS: usize = 16;

impl<'a> Params<'a> {
    fn parse(method: &str, request: &'a Map<String, Value>) -> Result<Self, Value> {
        let params = member(request, "params", "/params", Value::as_object)?;
        // A grant names its abilities either in `items` or as one top-level
        // ability, never both: the other form's members are unknown fields.
        let batch = method == GRANT && params.contains_key("items");
        let allowed: &[_] = match method {
            LIST | GUIDES => &["agent_id"],
            GRANT if batch => &["agent_id", "items"],
            GRANT => &["agent_id", "ability", "reach_digest", "picks"],
            _ => &["agent_id", "ability"],
        };
        if let Some(key) = params
            .keys()
            .filter(|key| {
                !allowed.contains(&key.as_str())
                    && !(method == GRANT && !batch && organizer_grant_field(key))
            })
            .min()
        {
            return Err(invalid(pointer("", key), "unknown_field"));
        }
        let agent_id = member(params, "agent_id", "/agent_id", Value::as_str)?;
        if !(1..=128).contains(&agent_id.len()) || !agent_id.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(invalid("/agent_id", "invalid_value"));
        }
        if batch {
            return Ok(Self {
                agent_id,
                ability: "",
                grant: None,
                items: Some(GrantItem::parse_all(params)?),
            });
        }
        let ability = if matches!(method, LIST | GUIDES) {
            ""
        } else {
            let ability = member(params, "ability", "/ability", Value::as_str)?;
            if !valid_ability(ability) {
                return Err(invalid("/ability", "invalid_value"));
            }
            ability
        };
        let grant = (method == GRANT)
            .then(|| GrantParams::parse(params, "", ability))
            .transpose()?;
        Ok(Self {
            agent_id,
            ability,
            grant,
            items: None,
        })
    }
}

impl<'a> GrantItem<'a> {
    /// Parse `params.items`: 1 to [`MAX_GRANT_ITEMS`] objects naming distinct
    /// abilities. Each member path is reported under its item, as `/items/0/picks`.
    fn parse_all(params: &'a Map<String, Value>) -> Result<Vec<Self>, Value> {
        let items = member(params, "items", "/items", Value::as_array)?;
        if !(1..=MAX_GRANT_ITEMS).contains(&items.len()) {
            return Err(invalid("/items", "invalid_value"));
        }
        let mut parsed: Vec<Self> = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let prefix = format!("/items/{index}");
            let item = item
                .as_object()
                .ok_or_else(|| invalid(&prefix, "wrong_type"))?;
            if let Some(key) = item
                .keys()
                .filter(|key| {
                    !["ability", "reach_digest", "picks"].contains(&key.as_str())
                        && !organizer_grant_field(key)
                })
                .min()
            {
                return Err(invalid(pointer(&prefix, key), "unknown_field"));
            }
            let path = format!("{prefix}/ability");
            let ability = member(item, "ability", &path, Value::as_str)?;
            if !valid_ability(ability) || parsed.iter().any(|seen| seen.ability == ability) {
                return Err(invalid(path, "invalid_value"));
            }
            let grant = GrantParams::parse(item, &prefix, ability)?;
            parsed.push(Self { ability, grant });
        }
        Ok(parsed)
    }
}

impl<'a> GrantParams<'a> {
    /// `prefix` is the JSON pointer of the object holding the members: empty
    /// for the single form, `/items/N` for an item.
    fn parse(params: &'a Map<String, Value>, prefix: &str, ability: &str) -> Result<Self, Value> {
        let reach_digest = member(
            params,
            "reach_digest",
            &format!("{prefix}/reach_digest"),
            Value::as_str,
        )?;
        if ability == cerebellum_ability::package::MAIL_ADDRESS {
            // Resolve the ability first, so an unknown ability is refused
            // before its typed address is validated.
            return Ok(Self {
                reach_digest,
                picks: RequestedPicks::MailAddress(params.get("picks")),
                changes: None,
                changes_path: format!("{prefix}/changes"),
            });
        }
        let picks_path = format!("{prefix}/picks");
        let picks = member(params, "picks", &picks_path, Value::as_object)?;
        let picks = picks
            .iter()
            .map(|(section, ids)| {
                let path = pointer(&picks_path, section);
                let ids = ids.as_array().ok_or_else(|| invalid(&path, "wrong_type"))?;
                let ids = ids
                    .iter()
                    .enumerate()
                    .map(|(index, id)| {
                        id.as_str()
                            .map(str::to_owned)
                            .ok_or_else(|| invalid(format!("{path}/{index}"), "wrong_type"))
                    })
                    .collect::<Result<_, _>>()?;
                Ok((section.clone(), ids))
            })
            .collect::<Result<_, Value>>()?;
        let changes_path = format!("{prefix}/changes");
        let changes = params
            .get("changes")
            .map(|changes| {
                changes
                    .as_bool()
                    .ok_or_else(|| invalid(&changes_path, "wrong_type"))
            })
            .transpose()?;
        Ok(Self {
            reach_digest,
            picks: RequestedPicks::Options(picks),
            changes,
            changes_path,
        })
    }
}

fn organizer_grant_field(key: &str) -> bool {
    cfg!(any(test, organizer_changes_reviewed)) && key == "changes"
}

pub(super) fn member<'a, T>(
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

pub(super) fn pointer(parent: &str, member: &str) -> String {
    format!("{parent}/{}", member.replace('~', "~0").replace('/', "~1"))
}

pub(super) fn invalid(field: impl AsRef<str>, reason: &str) -> Value {
    json!({"outcome": "invalid_request", "detail": {"field": field.as_ref(), "reason": reason}})
}

fn valid_ability(ability: &str) -> bool {
    ability_name_parts(ability).is_some()
}

pub(crate) fn resolution_reply(error: ResolutionError) -> Value {
    match error {
        ResolutionError::Applied(crate::ability_catalog::reconcile::SelectionError::Checking) => {
            json!({
                "outcome": "unavailable",
                "remedy": "The list of installed abilities is being checked. Try again in a minute.",
            })
        }
        ResolutionError::Applied(error) => catalog_refusal(error.code()),
        #[cfg(feature = "test-support")]
        ResolutionError::Local(error) => json!({"outcome": error.code(), "detail": {
            "field": error.field, "reason": error.reason.as_str(),
        }}),
    }
}

fn state(row: Option<&GrantRow>) -> AccessState {
    if row.is_some() {
        AccessState::Granted
    } else {
        AccessState::None
    }
}

/// Whether an agent's call under this ability can leave an email or a draft with
/// Apple Mail. A withdrawal waits for those.
fn hands_over_to_mail(ability: &str) -> bool {
    [crate::ability::MAIL_DRAFTS, crate::ability::MAIL_ADDRESS].contains(&ability)
}

/// Mark a Mail row that reads "none" while Apple Mail may still finish a draft
/// or email handed to it before the withdrawal. A call needs a grant to start,
/// so an outstanding one means that access was withdrawn. The caller has
/// already read `row`: a call that is outstanding when a withdrawal lands is
/// then still found here, unless it has ended.
fn mark_withdrawal(
    planes: &Planes,
    agent_id: &str,
    ability: &str,
    row: Option<&GrantRow>,
    reply: &mut Value,
) {
    if row.is_none()
        && hands_over_to_mail(ability)
        && planes
            .management
            .abilities
            .email_rules
            .handoffs
            .outstanding_for(agent_id, ability)
    {
        reply["withdrawal"] = json!("unconfirmed");
        reply["message"] = json!(crate::mail_handoffs::ACCESS_IS_OFF);
        *reply = why::unconfirmed(reply.take());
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
                Some(Target::AppCommand(command)) => row.reach.app_commands.contains(command),
                Some(Target::Store { token, id }) => {
                    picks.stores.get(token.as_str()).is_some_and(|listed| {
                        // An address is offered in its canonical spelling, but
                        // an older pick can hold another spelling of it. That
                        // pick still grants the address, so it is shown.
                        listed.contains(id)
                            || token.info().scope_check.covering_id().is_some()
                                && listed.iter().any(|saved| same_pick(saved, id))
                    })
                }
                None => false,
            })
            .map(|option| &option.id)
            .collect();
        (!ids.is_empty()).then(|| (section.key.to_string(), json!(ids)))
    });
    Value::Object(sections.collect())
}

pub(super) fn refusal(outcome: &str) -> Value {
    json!({"outcome": outcome})
}

pub(crate) fn pick_refusal(error: PickError) -> Option<Value> {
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
        // The one operation here that names no agent: it answers for all of them.
        Some(_) if method == AUTOMATIONS => Some(automations::reply(planes, request)),
        Some(caller) => match Params::parse(method, request) {
            Err(error) => Some(error),
            Ok(params)
                if matches!(caller, Caller::AgentRun)
                    && crate::ability_use::agent(facts) != Some(params.agent_id) =>
            {
                // Another agent's abilities are as closed to a run as to any
                // caller without operator authority.
                Some(refusal("operator_authority_required"))
            }
            Ok(params) => match dispatch(
                planes,
                facts,
                gate.clone(),
                method,
                caller,
                params,
                (frame, writer),
            )
            .await
            {
                // A grant is refused only before its row is saved.
                Ok(reply) if method == GRANT => {
                    reply.map(crate::causes::answered_before_any_change)
                }
                Ok(reply) => reply,
                Err(StoreError::CatalogCommitting) if !gate.gate.stopped() => {
                    let h = &frame.header;
                    let cause = why::store_cause(&StoreError::CatalogCommitting, method == GRANT);
                    return crate::tool_provider::send_error(
                        crate::causes::in_detail(reconcile::retryable_error(), cause),
                        (h.ver, h.channel, h.epoch, h.corr),
                        writer,
                    )
                    .await;
                }
                Err(error) => Some(why::unusable_store(&error, method == GRANT)),
            },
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
    (frame, writer): (&Frame, &mpsc::Sender<Frame>),
) -> Result<Option<Value>, StoreError> {
    let started = tokio::time::Instant::now();
    let pressed_at = crate::wall_clock_ms();
    crate::ability_catalog::reconcile_in_call(planes.catalog.as_deref()).await;
    let store = planes
        .management
        .abilities
        .ability_grants
        .as_ref()
        .ok_or(StoreError::DataHomeUnavailable)?;
    if method == LIST {
        let catalog = crate::ability_catalog::installations(planes.catalog.as_deref())?;
        let _commit = catalog.map(reconcile::Reconciler::serving).transpose()?;
        let local_desktop = matches!(caller, Caller::Desktop)
            && facts.scope.is_none()
            && facts.paired_device.is_none();
        return listing::settings_reply(
            store,
            planes,
            catalog,
            params.agent_id,
            local_desktop,
            || !gate.gate.stopped(),
        )
        .map(Some);
    }
    if method == GUIDES {
        let catalog = crate::ability_catalog::installations(planes.catalog.as_deref())?;
        let _commit = catalog.map(reconcile::Reconciler::serving).transpose()?;
        let guides = listing::turned_on_guides(store, planes, catalog, params.agent_id)?;
        return Ok(Some(json!({"result": {"guides": guides}})));
    }

    let call = grant::Call {
        frame,
        writer,
        facts,
        planes,
        gate: gate.clone(),
        pressed_at,
        started,
    };
    if let Some(items) = params.items {
        return call.run_items(store, params.agent_id, items).await;
    }

    let catalog = crate::ability_catalog::catalog(planes.catalog.as_deref(), params.ability)?;
    let publish = |change| planes.calls.events.ability_access_changed(change);
    if method == REVOKE {
        let capture_mail = |removed| {
            (
                removed,
                hands_over_to_mail(params.ability).then(|| {
                    planes
                        .management
                        .abilities
                        .email_rules
                        .handoffs
                        .for_ability(params.agent_id, params.ability)
                }),
            )
        };
        let report = |title: Option<&str>| {
            history::report_off(
                planes,
                facts,
                (params.agent_id, params.ability),
                title,
                pressed_at,
            );
        };
        #[cfg(any(test, organizer_changes_reviewed))]
        let mut started_changes = None;
        let (owed, drain) = {
            let commit = catalog.map(reconcile::Reconciler::serving).transpose()?;
            if let Some(catalog) = catalog.filter(|catalog| catalog.installed(params.ability)) {
                let (change, (removed, drain)) =
                    store.revoke_then(params.agent_id, params.ability, capture_mail)?;
                if removed {
                    let applied = catalog.applied_snapshot();
                    report(
                        applied
                            .packages
                            .get(params.ability)
                            .map(|p| p.title.as_str()),
                    );
                }
                if let Some(change) = change {
                    if change.row_removed {
                        publish(change);
                        catalog.revoked(params.agent_id, params.ability)?;
                    }
                }
                (None, drain)
            } else {
                #[cfg(any(test, organizer_changes_reviewed))]
                let (owed, (removed, drain), package) = {
                    let (owed, captured, package, changes) = store.revoke_named_read_with_changes(
                        (params.agent_id, params.ability),
                        commit.as_ref(),
                        planes.management.abilities.read_offers(),
                        || call.live(),
                        publish,
                        capture_mail,
                    )?;
                    started_changes = Some(changes);
                    (owed, captured, package)
                };
                #[cfg(not(any(test, organizer_changes_reviewed)))]
                let (owed, (removed, drain), package) = store.revoke_named_read(
                    params.agent_id,
                    params.ability,
                    commit.as_ref(),
                    planes.management.abilities.read_offers(),
                    publish,
                    capture_mail,
                )?;
                if removed {
                    report(
                        package
                            .as_ref()
                            .map(|resolved| grant::title(resolved.package())),
                    );
                }
                (owed, drain)
            }
        };
        if hands_over_to_mail(params.ability) {
            // The text of an email must not stay in Mail's list of signatures
            // when no later call would remove it. The reply doesn't wait.
            planes.management.abilities.email_rules.leftovers.try_now();
        }
        if let Some(drain) = drain {
            // A repeat withdrawal may never come, and this request may end
            // during its wait, so the notice also has its own unbounded wait.
            // It only queues the notice, a hint that can get lost; it confirms
            // nothing.
            if let (Some(owed), Some(returned)) = (&owed, drain.returned()) {
                let (store, owed) = (Arc::clone(store), owed.clone());
                let calls = Arc::clone(&planes.calls);
                tokio::spawn(async move {
                    returned.await;
                    let _ = store.publish_notice(owed, |change| {
                        calls.events.ability_access_changed(change);
                    });
                });
            }
            if drain.wait().await == Settlement::Unsettled {
                let reply = crate::mail_handoffs::unconfirmed_withdrawal();
                return Ok(Some(why::unconfirmed(reply)));
            }
        }
        if let Some(owed) = owed {
            store.publish_notice(owed, publish)?;
        }
        #[cfg(any(test, organizer_changes_reviewed))]
        if let Some(started_changes) = started_changes {
            use crate::ability_grants::organizer::WithdrawalSettlement;
            if started_changes.wait().await == WithdrawalSettlement::Unsettled {
                return Ok(Some(crate::organizer_wording::unconfirmed_withdrawal()));
            }
        }
        return Ok(Some(
            json!({"result": {"state": AccessState::None.as_str()}}),
        ));
    }

    let (resolved, grant) =
        match resolve_named(planes, store, catalog, params.agent_id, params.ability)? {
            Ok(found) => found,
            Err(reply) => return Ok(Some(reply)),
        };
    let package = resolved.package();
    if let Some(request) = params.grant {
        return call
            .run(
                store,
                params.agent_id,
                package,
                grant,
                request,
                resolved.selected().map(|copy| &copy.identity),
            )
            .await;
    }
    let version = AbilityVersion::from_package(package);
    let row = covering(grant.row.as_ref(), &version);
    if method == GET {
        let mut result = json!({"state": state(row).as_str()});
        mark_withdrawal(planes, params.agent_id, params.ability, row, &mut result);
        return Ok(Some(json!({"result": result})));
    }
    if version.reach.mail_address {
        return Ok(Some(
            mail_address::choices(package, &version, grant.row.as_ref(), row, planes).await,
        ));
    }
    let request = match caller {
        Caller::Desktop => PickRequest::DesktopChoices,
        Caller::Device => PickRequest::ChoicesWithoutSetup,
        Caller::Prefrontal | Caller::AgentRun => {
            unreachable!("prefrontal and agent runs are not admitted to choices")
        }
    };
    let saved = grant.row.as_ref();
    let mut offer = match OfferedPicks::read(
        planes.ability_pick_source().for_call(facts, gate),
        &version.reach,
        request,
        saved,
        |_| None,
    )
    .await
    {
        Ok(offer) => offer,
        Err(error) => return Ok(why::unoffered(error)),
    };
    // A saved grant, whether it still covers or not, comes back with explicit
    // picks for the scopes it already named that would otherwise start from a
    // default such as "All chats", and for any scope it picked with an earlier
    // meaning (which grants nothing). These sections list exactly the saved
    // picks still offered, or nothing, and preselect no default: a default is
    // only for a scope this agent was never granted.
    let explicit: Vec<_> = saved
        .map(|saved| {
            let mut tokens = saved.scopes_to_pick_again(&version.reach);
            for token in saved.scopes_granted_before(&version.reach) {
                let key = token.info().scope_key;
                let defaulted = offer
                    .card_picks
                    .sections
                    .iter()
                    .any(|section| section.key == key && !section.default.is_empty());
                if defaulted && !tokens.contains(&token) {
                    tokens.push(token);
                }
            }
            tokens
        })
        .unwrap_or_default();
    offer.without_defaults(&explicit);
    let manifest = package.manifest();
    let mut result = json!({
        "ability": version.ability,
        "title": manifest["title"],
        "version": manifest["version"],
        "reach_digest": version.reach_digest,
        "acts": version.acts,
        "sections": offer.settings_sections(),
    });
    if let Some(row) = row.or(saved.filter(|_| !explicit.is_empty())) {
        let mut picks = surviving_ids(&offer, row, &version);
        for token in &explicit {
            let key = token.info().scope_key;
            if picks.get(key).is_none() && offer.card_picks.sections.iter().any(|s| s.key == key) {
                picks[key] = json!([]);
            }
        }
        result["picks"] = picks;
    }
    Ok(Some(json!({"result": result})))
}

/// Resolve one named ability and read its grant, holding the catalog's serving
/// guard so the package and the grant row are read as a pair. A missing or
/// invalid package is the refusal to reply with.
fn resolve_named(
    planes: &Planes,
    store: &AbilityGrants,
    catalog: Option<&reconcile::Reconciler>,
    agent_id: &str,
    ability: &str,
) -> Result<Result<(ResolvedPackage, Snapshot), Value>, StoreError> {
    let commit = catalog.map(reconcile::Reconciler::serving).transpose()?;
    Ok(
        match store.resolve_named_read(
            agent_id,
            ability,
            commit.as_ref(),
            planes.management.abilities.read_offers(),
            |change| planes.calls.events.ability_access_changed(change),
        )? {
            NamedResolution::Resolved { ability, grant } => Ok((ability, *grant)),
            NamedResolution::Missing(missing) => Err(why::missing(missing)),
            NamedResolution::Invalid(error) => Err(why::unresolved(error)),
        },
    )
}

fn catalog_refusal(code: &str) -> Value {
    refusal_text(code).map_or_else(
        || refusal(code),
        |text| json!({"outcome": code, "message": text.message, "remedy": text.remedy}),
    )
}

#[cfg(test)]
type TestResolver = Box<dyn Fn(&str) -> Option<Package> + Send + Sync>;

#[cfg(any(test, app_commands_test_support))]
#[derive(Default)]
pub(crate) struct Fixtures {
    #[cfg(test)]
    pub(crate) resolve: Option<TestResolver>,
    #[cfg(test)]
    before_grant_commit: Option<crate::RouteTestHandler>,
    pub(crate) invoke_app_command: Option<crate::ability_use::host_command::TestAdapter>,
    #[cfg(mail_address_reviewed)]
    pub(crate) reply_to_mail: Option<crate::ability_use::host_command::TestReplyAdapter>,
    #[cfg(test)]
    pub(crate) fail_app_command_spawn: bool,
    #[cfg(test)]
    pub(crate) serve_changes: bool,
    #[cfg(all(test, notes_reviewed, organizer_changes_reviewed))]
    pub(crate) notes_turns: Option<std::sync::Arc<crate::notes_port::turns::NotesTurns>>,
    #[cfg(test)]
    pub(crate) finish_change: Option<crate::ability_use::organizer::TestFinish>,
    #[cfg(test)]
    pub(crate) before_change_commit: Option<crate::RouteTestHandler>,
    #[cfg(test)]
    pub(crate) after_change_commit: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    #[cfg(test)]
    pub(crate) computer: Option<(&'static str, &'static str)>,
    /// Runs once an `ability_use` call's journal entry is written, before the
    /// call goes on to its reply.
    #[cfg(test)]
    pub(crate) audit_written: Option<Box<dyn Fn() + Send + Sync>>,
    #[cfg(test)]
    pub(crate) mail_notice_clock_ms: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
}

#[cfg(test)]
mod tests;
