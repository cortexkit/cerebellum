//! Settings operations for per-agent ability access.

mod grant;
mod listing;
#[cfg(feature = "test-support")]
mod packaged;

use std::{collections::BTreeMap, sync::Arc};

use cerebellum_ability::{
    address::same_pick,
    package::{
        builtin_guide, builtin_mail_drafts_manifest, builtin_manifest, parse_builtin, Package,
        PackageError,
    },
    Platform,
};
use cerebellum_core::identity::{PairedBind, PairedDevice};
use serde_json::{json, Map, Value};
use subc_protocol::{call_mode::CallMode, Frame, Principal, RouteTarget};
use tokio::sync::mpsc;

use crate::ability_catalog::{reconcile, wording::refusal_text};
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

pub(crate) fn is_operation(method: &str) -> bool {
    matches!(method, CHOICES | GRANT | REVOKE | GET | LIST | GUIDES)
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
                            || super::email::is_operation(method)
                            || method == crate::management::DETECT_BROWSER
                            || method == super::permission_status::METHOD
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

fn admit(facts: &AcceptedBindFacts, method: &str) -> Option<Caller> {
    // Use the same agent authority as `ability_use` without borrowing the
    // linked head's operator authority. `handle` checks the requested agent.
    if facts.flow_id.is_some() || facts.codemode_head.is_some() {
        return (method == LIST && crate::ability_use::agent(facts).is_some())
            .then_some(Caller::AgentRun);
    }
    if desktop_operator(facts) {
        return Some(Caller::Desktop);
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
        && matches!(method, REVOKE | GET | LIST | GUIDES)
    {
        Some(Caller::Prefrontal)
    } else {
        None
    }
}

pub(super) fn admits_settings_write(facts: &AcceptedBindFacts) -> bool {
    admit(facts, GRANT).is_some()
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
    picks: BTreeMap<String, Vec<String>>,
    /// Whether the Fonso may also change items. `None` when the member is
    /// absent, as from a client that doesn't know it.
    changes: Option<bool>,
    /// The JSON pointer of the `changes` member.
    changes_path: String,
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
            GRANT => &["agent_id", "ability", "reach_digest", "picks", "changes"],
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
            .then(|| GrantParams::parse(params, ""))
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
                    !["ability", "reach_digest", "picks", "changes"].contains(&key.as_str())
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
            let grant = GrantParams::parse(item, &prefix)?;
            parsed.push(Self { ability, grant });
        }
        Ok(parsed)
    }
}

impl<'a> GrantParams<'a> {
    /// `prefix` is the JSON pointer of the object holding the members: empty
    /// for the single form, `/items/N` for an item.
    fn parse(params: &'a Map<String, Value>, prefix: &str) -> Result<Self, Value> {
        let reach_digest = member(
            params,
            "reach_digest",
            &format!("{prefix}/reach_digest"),
            Value::as_str,
        )?;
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
            picks,
            changes,
            changes_path,
        })
    }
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

fn ability_name_parts(ability: &str) -> Option<(&str, &str)> {
    // Same grammar and bounds as the ck-ability/1 package manifest name.
    fn part(s: &str, max: usize) -> bool {
        fn alnum(b: u8) -> bool {
            b.is_ascii_lowercase() || b.is_ascii_digit()
        }
        s.len() <= max
            && s.bytes().next().is_some_and(alnum)
            && s.bytes().all(|b| alnum(b) || b == b'-')
    }
    let (scope, package) = ability.split_once('/')?;
    (part(scope.strip_prefix('@')?, 64) && part(package.strip_prefix("ability-")?, 56))
        .then_some((scope, package))
}

pub(crate) fn builtins(platform: Platform) -> impl Iterator<Item = Package> {
    builtins_with_guides(platform).map(|(package, _)| package)
}

fn builtins_with_guides(platform: Platform) -> impl Iterator<Item = (Package, &'static str)> {
    platform
        .tokens()
        .iter()
        .map(move |&token| {
            (
                reader_manifest(platform, token),
                reader_guide(platform, token),
            )
        })
        .chain(crate::ability::app_commands_reviewed(platform).then(|| {
            (
                builtin_mail_drafts_manifest(),
                include_str!("ability_access/mail_drafts.md"),
            )
        }))
        .map(|(manifest, guide)| {
            (
                parse_builtin(manifest).expect("the compiled-in ability manifest is valid"),
                guide,
            )
        })
}

fn reader_manifest(_platform: Platform, token: cerebellum_ability::Token) -> &'static [u8] {
    #[cfg(organizer_changes_reviewed)]
    if _platform == Platform::MacOs {
        return cerebellum_ability::package::builtin_organizer_changes_manifest(token)
            .unwrap_or_else(|| builtin_manifest(token));
    }
    builtin_manifest(token)
}

/// The guide for what [`reader_manifest`] declares.
fn reader_guide(_platform: Platform, token: cerebellum_ability::Token) -> &'static str {
    #[cfg(organizer_changes_reviewed)]
    if _platform == Platform::MacOs {
        return cerebellum_ability::package::builtin_organizer_changes_guide(token)
            .unwrap_or_else(|| builtin_guide(token));
    }
    builtin_guide(token)
}

pub(crate) enum ResolvedPackage {
    Local(Package),
    Applied(reconcile::SelectedCopy),
}

impl ResolvedPackage {
    pub(crate) fn package(&self) -> &Package {
        match self {
            Self::Local(package) => package,
            Self::Applied(selected) => &selected.copy.package,
        }
    }

    pub(crate) fn selected(&self) -> Option<&reconcile::SelectedCopy> {
        match self {
            Self::Local(_) => None,
            Self::Applied(selected) => Some(selected),
        }
    }
}

#[derive(Debug)]
pub(crate) enum ResolutionError {
    Local(PackageError),
    Applied(reconcile::SelectionError),
}

impl ResolutionError {
    pub(crate) fn reply(self) -> Value {
        match self {
            Self::Local(error) => json!({"outcome": error.code(), "detail": {
                "field": error.field, "reason": error.reason.as_str(),
            }}),
            Self::Applied(error) => catalog_refusal(error.code()),
        }
    }
}

/// A catalog caller holds `serving` while resolving and pairing a copy with grants.
pub(crate) fn resolve_package(
    planes: &Planes,
    catalog: Option<&reconcile::Reconciler>,
    name: &str,
) -> Result<Option<ResolvedPackage>, ResolutionError> {
    if reconcile::builtin(name) {
        return Ok(builtins(planes.management.abilities.platform)
            .find(|package| package.manifest()["name"] == name)
            .map(ResolvedPackage::Local));
    }
    if let Some(catalog) = catalog {
        if let Some(selected) = catalog.select(name).map_err(ResolutionError::Applied)? {
            return Ok(Some(ResolvedPackage::Applied(selected)));
        }
    }
    resolve_local(planes, name)
        .map(|local| local.map(ResolvedPackage::Local))
        .map_err(ResolutionError::Local)
}

pub(crate) fn resolve_local(planes: &Planes, name: &str) -> Result<Option<Package>, PackageError> {
    let Some((scope, _package)) = ability_name_parts(name) else {
        return Ok(None);
    };
    let platform = planes.management.abilities.platform;
    if reconcile::builtin(name) {
        return Ok(builtins(platform).find(|p| p.manifest()["name"] == name));
    }
    #[cfg(test)]
    if let Some(resolve) = &planes.management.ability_access_fixture.resolve {
        return Ok(resolve(name));
    }
    #[cfg(feature = "test-support")]
    if let Some(folder) = &planes.management.ability_package_folder {
        return packaged::resolve(folder, scope, _package, platform);
    }
    let _ = scope;
    Ok(None)
}

fn state(row: Option<&GrantRow>) -> AccessState {
    if row.is_some() {
        AccessState::Granted
    } else {
        AccessState::None
    }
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
        && ability == crate::ability::MAIL_DRAFTS
        && planes.management.email_rules.handoffs.outstanding(agent_id)
    {
        reply["withdrawal"] = json!("unconfirmed");
        reply["message"] = json!(crate::mail_handoffs::ACCESS_IS_OFF);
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
                Ok(reply) => reply,
                Err(StoreError::CatalogCommitting) if !gate.gate.stopped() => {
                    let h = &frame.header;
                    return crate::tool_provider::send_error(
                        reconcile::retryable_error(),
                        (h.ver, h.channel, h.epoch, h.corr),
                        writer,
                    )
                    .await;
                }
                Err(error) => Some(refusal(error.code())),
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
    crate::ability_catalog::reconcile_in_call(planes).await;
    let store = planes
        .management
        .ability_grants
        .as_ref()
        .ok_or(StoreError::DataHomeUnavailable)?;
    if method == LIST {
        let catalog = reconcile::installations(planes)?;
        let _commit = catalog.map(reconcile::Reconciler::serving).transpose()?;
        let abilities = listed_abilities(
            store,
            planes,
            catalog,
            params.agent_id,
            ListView::Settings,
            || !gate.gate.stopped(),
        )?;
        return Ok(Some(json!({"result": {
            "abilities": abilities,
            "grant_items": {"max": MAX_GRANT_ITEMS},
        }})));
    }
    if method == GUIDES {
        let catalog = reconcile::installations(planes)?;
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
    };
    if let Some(items) = params.items {
        return call.run_items(store, params.agent_id, items).await;
    }

    let catalog = reconcile::catalog(planes, params.ability)?;
    let publish = |change| planes.calls.events.ability_access_changed(change);
    // The store owns and invalidates its pending turn-on offers under the lock.
    let invalidate_external = |_: &str| Default::default();
    if method == REVOKE {
        let capture_mail = || {
            (params.ability == crate::ability::MAIL_DRAFTS).then(|| {
                planes
                    .management
                    .email_rules
                    .handoffs
                    .for_agent(params.agent_id)
            })
        };
        let revoke = || -> Result<_, StoreError> {
            if let Some(catalog) = catalog.filter(|catalog| catalog.installed(params.ability)) {
                let (change, drain) =
                    store.revoke_then(params.agent_id, params.ability, capture_mail)?;
                if let Some(change) = change {
                    if change.row_removed {
                        publish(change);
                        catalog.revoked(params.agent_id, params.ability)?;
                    }
                }
                Ok((None, drain))
            } else {
                store.revoke_named_then(
                    params.agent_id,
                    params.ability,
                    // A hidden built-in doesn't resolve but isn't missing
                    // either: a missing ability loses every agent's row.
                    || {
                        let platform = planes.management.abilities.platform;
                        if crate::ability::hidden_builtin(platform, params.ability) {
                            Ok(Some(()))
                        } else {
                            resolve_local(planes, params.ability).map(|found| found.map(drop))
                        }
                    },
                    invalidate_external,
                    publish,
                    capture_mail,
                )
            }
        };
        #[cfg(any(test, organizer_changes_reviewed))]
        let started_changes;
        let (owed, drain) = {
            let _commit = catalog.map(reconcile::Reconciler::serving).transpose()?;
            #[cfg(any(test, organizer_changes_reviewed))]
            {
                let live = || !gate.gate.stopped();
                let (revoked, drain) =
                    store.revoke_with_changes(params.agent_id, params.ability, live, revoke);
                started_changes = drain;
                revoked?
            }
            #[cfg(not(any(test, organizer_changes_reviewed)))]
            revoke()?
        };
        if params.ability == crate::ability::MAIL_DRAFTS {
            // The text of an email must not stay in Mail's list of signatures
            // when no later call would remove it. The reply doesn't wait.
            planes.management.email_rules.leftovers.try_now();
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
                return Ok(Some(crate::mail_handoffs::unconfirmed_withdrawal()));
            }
        }
        if let Some(owed) = owed {
            store.publish_notice(owed, publish)?;
        }
        #[cfg(any(test, organizer_changes_reviewed))]
        {
            use crate::ability_changes::store::withdrawals::{unconfirmed_withdrawal, Settlement};
            if started_changes.wait().await == Settlement::Unsettled {
                return Ok(Some(unconfirmed_withdrawal()));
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
    let request = match caller {
        Caller::Desktop => PickRequest::DesktopChoices,
        Caller::Device => PickRequest::ChoicesWithoutSetup,
        Caller::Prefrontal | Caller::AgentRun => {
            unreachable!("prefrontal and agent runs are not admitted to choices")
        }
    };
    let saved = grant.row.as_ref();
    let mut offer =
        match OfferedPicks::read(planes, facts, gate, &version.reach, request, saved, |_| {
            None
        })
        .await
        {
            Ok(offer) => offer,
            Err(error) => return Ok(pick_refusal(error)),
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
        "sections": offer.choice_sections(),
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
    // Answer before the store looks for the package: a build that hides the
    // ability doesn't resolve it, and a missing package deletes its grants.
    if crate::ability::hidden_builtin(planes.management.abilities.platform, ability) {
        store.check_usable()?;
        return Ok(Err(refusal("ability_unknown")));
    }
    let _commit = catalog.map(reconcile::Reconciler::serving).transpose()?;
    Ok(
        match store.resolve_named(
            agent_id,
            ability,
            || resolve_package(planes, catalog, ability),
            // The store owns and invalidates its pending turn-on offers under the lock.
            |_: &str| Default::default(),
            |change| planes.calls.events.ability_access_changed(change),
        )? {
            NamedResolution::Resolved { ability, grant } => Ok((ability, *grant)),
            NamedResolution::Missing(missing) => Err(refusal(missing.code())),
            NamedResolution::Invalid(error) => Err(error.reply()),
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
    resolve: Option<TestResolver>,
    #[cfg(test)]
    before_grant_commit: Option<crate::RouteTestHandler>,
    pub(crate) invoke_app_command: Option<crate::ability_use::host_command::TestAdapter>,
    #[cfg(test)]
    pub(crate) fail_app_command_spawn: bool,
    /// Serve changes to Calendar, Reminders and Contacts although this build's
    /// manifests may not declare them.
    #[cfg(test)]
    pub(crate) serve_changes: bool,
    /// Takes an admitted change in place of the steps that send it.
    #[cfg(test)]
    pub(crate) finish_change: Option<crate::ability_use::organizer::TestFinish>,
    /// Holds a change that passed its final check, before it takes the locks
    /// for its commit.
    #[cfg(test)]
    pub(crate) before_change_commit: Option<crate::RouteTestHandler>,
    /// Runs under the store locks, between the journal row of a change and
    /// its handoff to the helper.
    #[cfg(test)]
    pub(crate) after_change_commit: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    /// The computer's name and time zone on the card for a change.
    #[cfg(test)]
    pub(crate) computer: Option<(&'static str, &'static str)>,
}

#[cfg(test)]
mod tests;
