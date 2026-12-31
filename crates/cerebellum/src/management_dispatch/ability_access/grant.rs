use super::{
    chosen::{self, Chosen},
    desktop_operator, history, invalid, mail_address, resolve_named, why, GrantItem, GrantParams,
    RequestedPicks,
};
use crate::ability_catalog::{
    lookup::{self, ResolvedPackage},
    reconcile::{self, CatalogIdentity, Reconciler, SelectionError},
};
use crate::ability_grants::{
    card_picks::{OfferedPicks, PickError, PickRequest},
    card_text,
    mail_limit::{self, SettingsMailProof},
    turn_on::{map_picks, AbilityVersion},
    AbilityGrants, GrantCommit, GrantRow, GuardRefusal, Picks, Snapshot, Stamp, StoreError,
};
use crate::management_dispatch::operator_confirmation::{self, Check, Subject};
use crate::{AcceptedBindFacts, Planes, TerminalArbiter};
use cerebellum_ability::{package::Package, tokens::TOKENS};
use serde_json::{json, Value};
use std::sync::Arc;
use subc_protocol::Frame;
use tokio::sync::mpsc;
use tokio::time::Instant;

/// The longest summary `operator.confirm` accepts, in characters; the operator
/// confirmation refuses a longer one as `summary_invalid`.
const CONFIRM_SUMMARY_LIMIT: usize = 200;

pub(super) struct Call<'a> {
    pub(super) frame: &'a Frame,
    pub(super) writer: &'a mpsc::Sender<Frame>,
    pub(super) facts: &'a AcceptedBindFacts,
    pub(super) planes: &'a Planes,
    pub(super) gate: Arc<TerminalArbiter>,
    pub(super) pressed_at: u64,
    pub(super) started: Instant,
}

/// A request that passed the checks made before the operator is asked.
struct Checked {
    title: String,
    version: AbilityVersion,
    picks: Picks,
    /// The grant this one replaces, if any. Its addresses stay offered.
    saved: Option<GrantRow>,
    /// The picked calendars, mailboxes and the like, for the confirmation.
    chosen: Vec<Chosen>,
}

/// One `items` entry that passed its checks, held until the confirmation.
struct CheckedItem<'r> {
    ability: &'r str,
    resolved: ResolvedPackage,
    stamp: Stamp,
    requested: RequestedPicks<'r>,
    checked: Checked,
}

impl CheckedItem<'_> {
    fn identity(&self) -> Option<&CatalogIdentity> {
        self.resolved.selected().map(|copy| &copy.identity)
    }
}

impl Call<'_> {
    async fn check_mail(
        &self,
        store: &Arc<AbilityGrants>,
        agent_id: &str,
        version: &AbilityVersion,
    ) -> Result<Option<SettingsMailProof>, Value> {
        if !mail_limit::broad(&version.reach) {
            return Ok(None);
        }
        let deadline = crate::call_context::CALL_DEADLINE.try_with(|end| *end).ok();
        store
            .settings_mail_proof(agent_id, mail_limit::hold_cutoff(self.started, deadline))
            .await
            .map(Some)
            .map_err(|reason| mail_refusal(reason, &version.ability))
    }

    async fn choices(
        &self,
        version: &AbilityVersion,
        saved: Option<&GrantRow>,
    ) -> Result<OfferedPicks, PickError> {
        OfferedPicks::read(
            self.planes.ability_pick_source(),
            self.facts,
            self.gate.clone(),
            &version.reach,
            PickRequest::Grant,
            saved,
            |_| None,
        )
        .await
    }

    /// Check a request against the package it names. `Err(None)` means the
    /// request stopped while the choices were read.
    async fn check(
        &self,
        package: &Package,
        saved: Option<GrantRow>,
        request: &GrantParams<'_>,
    ) -> Result<Checked, Option<Value>> {
        let version = AbilityVersion::from_package(package);
        if request.reach_digest != version.reach_digest {
            return Err(Some(why::changed()));
        }
        let selections = match &request.picks {
            RequestedPicks::Options(selections) => selections,
            RequestedPicks::MailAddress(raw) => {
                let picks = mail_address::picks(*raw).map_err(Some)?;
                return Ok(Checked {
                    title: title(package).into(),
                    version,
                    picks,
                    saved,
                    chosen: Vec::new(),
                });
            }
        };
        let offer = match self.choices(&version, saved.as_ref()).await {
            Ok(offer) => offer,
            Err(PickError::NothingToPick) => {
                let reason = if selections.is_empty() {
                    "no_picks"
                } else {
                    "not_offered"
                };
                return Err(Some(invalid("picks", reason)));
            }
            Err(error) => return Err(why::unoffered(error)),
        };
        match map_picks(&offer, selections) {
            Ok(picks) => Ok(Checked {
                title: title(package).into(),
                version,
                picks,
                saved,
                chosen: chosen::of(&offer, selections),
            }),
            Err(error) => Err(Some(invalid(
                "picks",
                error.reason().expect("pick refusal"),
            ))),
        }
    }

    /// Ask the operator once to turn on every ability of `subject`. `chosen` is
    /// what was picked for a single ability. `Err(None)` means the request
    /// stopped during the confirmation.
    async fn confirm(
        &self,
        subject: Subject<'_>,
        titles: &[Named<'_>],
        chosen: &[Chosen],
    ) -> Result<(), Option<Value>> {
        let name = match self.planes.management.abilities.ability_fleet_identity() {
            Some(fleet) => fleet.name(subject.agent_id).await,
            None => None,
        };
        let summary = match titles {
            [Named {
                title,
                address: Some(address),
                ..
            }] => {
                mail_address::confirmation(title, name.as_deref(), address, CONFIRM_SUMMARY_LIMIT)
            }
            _ => chosen::line(
                |name| summary(titles, name),
                name.as_deref(),
                chosen,
                CONFIRM_SUMMARY_LIMIT,
            ),
        };
        match operator_confirmation::confirm(
            self.frame,
            self.writer,
            self.facts,
            self.planes,
            subject,
            &summary,
        )
        .await
        {
            Check::Confirmed => Ok(()),
            Check::Refused(reply) => Err(Some(reply)),
            Check::Stopped => Err(None),
        }
    }

    /// Recheck a confirmed request against the current package and choices,
    /// without saving anything. `Err(None)` means the request stopped while
    /// the choices were read.
    async fn recheck(
        &self,
        identity: Option<&CatalogIdentity>,
        Checked {
            title,
            version,
            picks,
            saved,
            ..
        }: &Checked,
        requested: &RequestedPicks<'_>,
    ) -> Result<(AbilityVersion, history::Change), Option<Value>> {
        let changed = || Err(Some(why::changed()));
        // Rechecking a confirmed request must not clean up rows or publish a
        // notice. The stamp detects a removal observed by another request,
        // even if the package is back by the time we recheck.
        let current = if identity.is_some() {
            version.clone()
        } else {
            let Some(current) = lookup::find(
                self.planes.catalog.as_deref(),
                &self.planes.management.abilities,
                &version.ability,
            )
            .available() else {
                return changed();
            };
            AbilityVersion::from_package(current.package())
        };
        if current.reach_digest != version.reach_digest || current.acts != version.acts {
            return changed();
        }
        let RequestedPicks::Options(selections) = requested else {
            // Typed text doesn't come from a changing offer. Only the package
            // and the address's availability can change during confirmation.
            let change = history::change(title, saved.as_ref(), &current, picks, None);
            return Ok((current, change));
        };
        let offer = match self.choices(&current, saved.as_ref()).await {
            Ok(offer) => offer,
            Err(PickError::NothingToPick) => return changed(),
            Err(error) => return Err(why::unoffered(error)),
        };
        if !map_picks(&offer, selections).is_ok_and(|fresh| fresh == *picks) {
            return changed();
        }
        let change = history::change(title, saved.as_ref(), &current, picks, Some(&offer));
        Ok((current, change))
    }

    #[cfg(test)]
    async fn hold_before_commit(&self) {
        if let Some(hold) = &self
            .planes
            .management
            .abilities
            .ability_access_fixture
            .before_grant_commit
        {
            hold().await;
        }
    }

    /// Journal what came of a confirmed request, then pass it on.
    async fn record_result(
        &self,
        subject: Subject<'_>,
        result: Result<Option<Value>, StoreError>,
    ) -> Result<Option<Value>, StoreError> {
        let route = &self.frame.header;
        let recorded = match &result {
            Ok(Some(reply)) => match reply["outcome"].as_str() {
                Some(code) => Err(code),
                None => Ok(()),
            },
            Ok(None) => Err(operator_confirmation::stopped_code(
                self.planes,
                (route.channel, route.epoch),
            )),
            Err(error) => Err(error.code()),
        };
        operator_confirmation::record_result(self.facts, self.planes, subject, recorded);
        result
    }

    /// Whether the request may still save: its route is open and it has not
    /// been cancelled.
    fn live(&self) -> bool {
        let route = &self.frame.header;
        self.planes.routes.get(route.channel, route.epoch).is_some() && !self.gate.gate.stopped()
    }

    /// A saved mail address is of no use until macOS lets this program control
    /// Mail. The person at this computer expects that question now. From a
    /// phone or another computer nobody may be here to answer it. See
    /// `mail_address::permission::Question` for the whole rule.
    fn ask_for_mail(&self, picks: &Picks) {
        if picks.mail_address.is_some() && desktop_operator(self.facts) {
            if let Some(worker) = &self.planes.mail_address {
                worker.ask_permission();
            }
        }
    }

    /// Recheck a confirmed request, then save its row and publish the change.
    /// `Ok(None)` means the request stopped; [`TerminalArbiter`] sends the
    /// only reply.
    async fn commit(
        &self,
        store: &Arc<AbilityGrants>,
        agent_id: &str,
        stamp: Stamp,
        identity: Option<&CatalogIdentity>,
        (checked, mut mail): (Checked, Option<SettingsMailProof>),
        requested: &RequestedPicks<'_>,
    ) -> Result<Option<Value>, StoreError> {
        let (current, history) = match self.recheck(identity, &checked, requested).await {
            Ok(current) => current,
            Err(reply) => return Ok(reply),
        };
        if let Some(mail) = &mut mail {
            if let Err(reason) = store.refresh_settings_mail_proof(mail).await {
                return Ok(Some(mail_refusal(reason, &current.ability)));
            }
        }
        #[cfg(test)]
        self.hold_before_commit().await;
        let row = grant_row(agent_id, current, checked.picks.clone());
        let ability = row.ability.clone();
        let catalog = reconcile::catalog(self.planes.catalog.as_deref(), &ability)?;
        let _commit = catalog.map(Reconciler::serving).transpose()?;
        let mut refused = None;
        let committed = store.commit_settings_grant_checked(row, stamp, mail.as_ref(), || {
            if !self.live() {
                return false;
            }
            refused = verify_catalog(catalog, identity, &ability).err();
            refused.is_none()
        });
        if let Some(error) = refused {
            return Ok(Some(why::unselected(&error)));
        }
        let committed = match committed {
            Err(StoreError::AddressTaken { agent_id }) => {
                return Ok(Some(mail_address::taken(agent_id)));
            }
            other => other?,
        };
        match committed {
            Ok(GrantCommit::Saved(change)) => {
                history::report_save(
                    self.planes,
                    self.facts,
                    agent_id,
                    [(&*ability, history)],
                    self.pressed_at,
                );
                let state = change.state.as_str();
                if let (Some(catalog), Some(identity)) = (catalog, identity) {
                    // The row is saved, so a failed marker write must not be reported as unsaved.
                    let _ = catalog.granted(agent_id, identity);
                }
                self.planes.calls.events.ability_access_changed(change);
                self.ask_for_mail(&checked.picks);
                Ok(Some(json!({"result": {"state": state}})))
            }
            Ok(GrantCommit::Stale) => Ok(Some(why::changed())),
            Ok(GrantCommit::Stopped) => Ok(None),
            Err(reason) => Ok(Some(mail_refusal(reason, &ability))),
        }
    }

    pub(super) async fn run(
        &self,
        store: &Arc<AbilityGrants>,
        agent_id: &str,
        package: &Package,
        Snapshot { row, stamp }: Snapshot,
        request: GrantParams<'_>,
        identity: Option<&CatalogIdentity>,
    ) -> Result<Option<Value>, StoreError> {
        let version = AbilityVersion::from_package(package);
        let mail = match self.check_mail(store, agent_id, &version).await {
            Ok(mail) => mail,
            Err(reply) => return Ok(Some(reply)),
        };
        let checked = match self.check(package, row, &request).await {
            Ok(checked) => checked,
            Err(reply) => return Ok(reply),
        };
        if let Some(reply) = mail_address::conflict(store, agent_id, &checked.picks)? {
            return Ok(Some(reply));
        }
        let ability = checked.version.ability.clone();
        let subject = Subject {
            agent_id,
            abilities: &[&ability],
        };
        let named = Named::new(title(package), &checked.picks);
        if let Err(reply) = self.confirm(subject, &[named], &checked.chosen).await {
            return Ok(reply);
        }
        let result = self
            .commit(
                store,
                agent_id,
                stamp,
                identity,
                (checked, mail),
                &request.picks,
            )
            .await;
        self.record_result(subject, result).await
    }

    /// Grant several abilities under one confirmation. Every item is checked
    /// before the operator is asked, and any refusal refuses the whole request
    /// naming that item's ability. The operator approves the listed abilities
    /// together, so [`Self::commit_items`] then saves all of them or none.
    pub(super) async fn run_items(
        &self,
        store: &Arc<AbilityGrants>,
        agent_id: &str,
        items: Vec<GrantItem<'_>>,
    ) -> Result<Option<Value>, StoreError> {
        let mut resolved_items = Vec::with_capacity(items.len());
        let mut mail = None;
        for GrantItem { ability, grant } in items {
            let catalog = reconcile::catalog(self.planes.catalog.as_deref(), ability)?;
            let (resolved, snapshot) =
                match resolve_named(self.planes, store, catalog, agent_id, ability)? {
                    Ok(found) => found,
                    Err(reply) => return Ok(Some(naming(reply, ability))),
                };
            if mail.is_none() {
                let version = AbilityVersion::from_package(resolved.package());
                mail = match self.check_mail(store, agent_id, &version).await {
                    Ok(mail) => mail,
                    Err(reply) => return Ok(Some(reply)),
                };
            }
            resolved_items.push((ability, grant, resolved, snapshot));
        }
        let mut checked = Vec::with_capacity(resolved_items.len());
        for (ability, grant, resolved, snapshot) in resolved_items {
            let item = match self.check(resolved.package(), snapshot.row, &grant).await {
                Ok(item) => item,
                Err(reply) => {
                    return Ok(reply.map(|reply| {
                        if reply["detail"]["reason"] == "address_invalid" {
                            mail_address::name_in_batch(reply)
                        } else {
                            naming(reply, ability)
                        }
                    }))
                }
            };
            if let Some(reply) = mail_address::conflict(store, agent_id, &item.picks)? {
                return Ok(Some(mail_address::name_in_batch(reply)));
            }
            checked.push(CheckedItem {
                ability,
                resolved,
                stamp: snapshot.stamp,
                requested: grant.picks,
                checked: item,
            });
        }

        let titles: Vec<_> = checked
            .iter()
            .map(|item| Named::new(title(item.resolved.package()), &item.checked.picks))
            .collect();
        let abilities: Vec<_> = checked.iter().map(|item| item.ability).collect();
        let subject = Subject {
            agent_id,
            abilities: &abilities,
        };
        if let Err(reply) = self.confirm(subject, &titles, &[]).await {
            return Ok(reply);
        }
        let result = self.commit_items(store, agent_id, checked, mail).await;
        self.record_result(subject, result).await
    }

    /// Recheck every confirmed item, then save all their rows in one write and
    /// publish the changes in request order. Any refused item refuses the whole
    /// request, naming every refused ability, with nothing saved. `Ok(None)`
    /// means the request stopped; [`TerminalArbiter`] sends the only reply.
    async fn commit_items(
        &self,
        store: &Arc<AbilityGrants>,
        agent_id: &str,
        items: Vec<CheckedItem<'_>>,
        mut mail: Option<SettingsMailProof>,
    ) -> Result<Option<Value>, StoreError> {
        let mut refusals = Vec::with_capacity(items.len());
        let mut grants = Vec::with_capacity(items.len());
        let mut history = Vec::with_capacity(items.len());
        for item in &items {
            let checked = &item.checked;
            let (version, change, refused) = match self
                .recheck(item.identity(), checked, &item.requested)
                .await
            {
                Ok((current, change)) => (current, Some(change), None),
                // This row is never saved, but the later checks still run on
                // every item so that the refusal names all that changed.
                Err(Some(reply)) => (checked.version.clone(), None, Some(reply)),
                Err(None) => return Ok(None),
            };
            refusals.push(refused);
            if let Some(change) = change {
                history.push((item.ability, change));
            }
            let row = grant_row(agent_id, version, checked.picks.clone());
            grants.push((row, item.stamp));
        }
        if let Some(mail) = &mut mail {
            if let Err(reason) = store.refresh_settings_mail_proof(mail).await {
                let ability = items
                    .iter()
                    .find(|item| mail_limit::broad(&item.checked.version.reach))
                    .expect("Mail review belongs to a Mail item")
                    .ability;
                return Ok(Some(mail_refusal(reason, ability)));
            }
        }
        #[cfg(test)]
        self.hold_before_commit().await;

        let catalogs = items
            .iter()
            .map(|item| reconcile::catalog(self.planes.catalog.as_deref(), item.ability))
            .collect::<Result<Vec<_>, _>>()?;
        // Every catalog item has the same reconciler, whose commit lock must be
        // taken only once. As everywhere, it is taken before the store lock.
        let reconciler = catalogs.iter().copied().flatten().next();
        let _commit = reconciler.map(Reconciler::serving).transpose()?;
        for ((item, catalog), refused) in items.iter().zip(catalogs).zip(&mut refusals) {
            if refused.is_none() {
                *refused = verify_catalog(catalog, item.identity(), item.ability)
                    .err()
                    .map(|error| why::unselected(&error));
            }
        }
        let mut live = true;
        let committed =
            store.commit_settings_grants_checked(grants, mail.as_ref(), |stale, reasons| {
                live = self.live();
                for (((refused, stale), reason), item) in
                    refusals.iter_mut().zip(stale).zip(reasons).zip(&items)
                {
                    if let Some(reason) = reason {
                        *refused = Some(mail_refusal(*reason, item.ability));
                    } else if *stale {
                        refused.get_or_insert_with(why::changed);
                    }
                }
                live && refusals.iter().all(Option::is_none)
            });
        if !live {
            return Ok(None);
        }
        let committed = match committed {
            Err(StoreError::AddressTaken { agent_id }) => {
                return Ok(Some(mail_address::name_in_batch(mail_address::taken(
                    agent_id,
                ))));
            }
            other => other?,
        };
        let Some(changes) = committed else {
            let refused = items
                .iter()
                .zip(refusals)
                .filter_map(|(item, refused)| Some((item.ability, refused?)))
                .collect();
            return Ok(Some(refused_items(refused)));
        };
        history::report_save(self.planes, self.facts, agent_id, history, self.pressed_at);
        if let Some(reconciler) = reconciler {
            let identities: Vec<_> = items.iter().filter_map(CheckedItem::identity).collect();
            // The rows are already saved, and a marker has no effect while its
            // row exists. Failing here would tell the caller that nothing was
            // saved.
            let _ = reconciler.granted_all(agent_id, &identities);
        }
        // One queue entry, so a full queue can't announce only part of the save.
        self.planes.calls.events.ability_access_batch(&changes);
        for item in &items {
            self.ask_for_mail(&item.checked.picks);
        }
        let results: Vec<_> = changes
            .iter()
            .map(|change| json!({"ability": change.ability, "state": change.state.as_str()}))
            .collect();
        Ok(Some(json!({"result": {"items": results}})))
    }
}

fn mail_refusal(reason: GuardRefusal, ability: &str) -> Value {
    let mut reply = json!({"outcome": reason.code(), "detail": {"ability": ability}});
    if matches!(reason, GuardRefusal::MailLimitUnknown { retryable: true }) {
        reply["retryable"] = json!(true);
    }
    reply
}

fn grant_row(agent_id: &str, version: AbilityVersion, picks: Picks) -> GrantRow {
    GrantRow {
        agent_id: agent_id.into(),
        ability: version.ability,
        reach: version.reach,
        reach_digest: version.reach_digest,
        acts_allowed: version.acts,
        picks,
        granted_at_ms: crate::wall_clock_ms(),
        machine_uuid: None,
    }
}

/// Check that the installation the operator was asked about is still the one
/// in use. The caller holds the catalog's serving guard.
fn verify_catalog(
    catalog: Option<&Reconciler>,
    identity: Option<&CatalogIdentity>,
    ability: &str,
) -> Result<(), SelectionError> {
    match (catalog, identity) {
        (Some(catalog), Some(identity)) => catalog.verify_offer(identity),
        (Some(catalog), None) if catalog.installed(ability) => Err(SelectionError::Changed),
        _ => Ok(()),
    }
}

pub(super) fn title(package: &Package) -> &str {
    package.manifest()["title"]
        .as_str()
        .expect("validated ability title")
}

/// Name the refused item's ability in a refusal's `detail`.
fn naming(mut reply: Value, ability: &str) -> Value {
    match reply.get_mut("detail").and_then(Value::as_object_mut) {
        Some(detail) => {
            detail.insert("ability".into(), json!(ability));
        }
        None => reply["detail"] = json!({"ability": ability}),
    }
    reply
}

/// Refuse a whole confirmed request, naming a Mail limit before ordinary
/// refusals such as changed choices. When several items were refused,
/// `detail.abilities` also lists all of their abilities in request order.
fn refused_items(refused: Vec<(&str, Value)>) -> Value {
    let abilities: Vec<_> = refused.iter().map(|(ability, _)| *ability).collect();
    let several = (abilities.len() > 1).then(|| json!(abilities));
    let first = refused
        .iter()
        .position(|(_, reply)| {
            reply["outcome"]
                .as_str()
                .is_some_and(GuardRefusal::is_mail_code)
        })
        .unwrap_or(0);
    let (ability, reply) = refused
        .into_iter()
        .nth(first)
        .expect("a declined save has a refused item");
    let mut reply = naming(reply, ability);
    if let Some(abilities) = several {
        reply["detail"]["abilities"] = abilities;
    }
    reply
}

/// An ability in the confirmation, with whether its picks open every chat and
/// the mail address it is for.
#[derive(Clone, Copy)]
struct Named<'a> {
    title: &'a str,
    all_chats: bool,
    address: Option<&'a str>,
}

impl<'a> Named<'a> {
    fn new(title: &'a str, picks: &'a Picks) -> Self {
        let all_chats = TOKENS.iter().any(|info| {
            info.scope_check.covering_id().is_some_and(|all| {
                picks
                    .stores
                    .get(info.token.as_str())
                    .is_some_and(|ids| ids.iter().any(|id| id == all))
            })
        });
        Self {
            title,
            all_chats,
            address: picks.mail_address.as_deref(),
        }
    }
}

const ALL_CHATS_PICKED: &str = " (all chats)";

/// The confirmation summary. It names every ability while the names fit: "Turn on
/// Calendar, Contacts and Reminders for Lin". Otherwise it says how many there
/// are, "Turn on 7 abilities for Lin", because the page that asks for the
/// confirmation shows them all. One line for one check is better than several
/// checks for one save.
fn summary(titles: &[Named<'_>], name: Option<&str>) -> String {
    let fits = |summary: &String| summary.chars().count() <= CONFIRM_SUMMARY_LIMIT;
    let named = named_summary(titles, name);
    if titles.len() < 2 || fits(&named) {
        return named;
    }
    let count = format!("{} abilities", titles.len());
    let counted = card_text::summary(&count, name);
    if fits(&counted) {
        counted
    } else {
        card_text::summary(&count, None)
    }
}

/// The summary with every name. It also says when every chat was picked: "Turn
/// on Messages for Lin (all chats)", or next to the title when it names several
/// abilities.
fn named_summary(titles: &[Named<'_>], name: Option<&str>) -> String {
    let note = |named: &Named<'_>| {
        if named.all_chats {
            ALL_CHATS_PICKED
        } else {
            ""
        }
    };
    if let [named] = titles {
        return card_text::summary(named.title, name) + note(named);
    }
    let titles: Vec<_> = titles
        .iter()
        .map(|named| match named.address {
            Some(address) => mail_address::batch_title(named.title, address),
            None => format!("{}{}", named.title, note(named)),
        })
        .collect();
    let listed = match titles.as_slice() {
        [] => String::new(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    card_text::summary(&listed, name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(titles: &[&str], name: Option<&str>) -> String {
        super::summary(&plain(titles), name)
    }

    fn plain<'a>(titles: &[&'a str]) -> Vec<Named<'a>> {
        titles
            .iter()
            .map(|title| Named {
                title,
                all_chats: false,
                address: None,
            })
            .collect()
    }

    #[test]
    fn a_summary_says_when_every_chat_was_picked() {
        let messages = Named {
            title: "Messages",
            all_chats: true,
            address: None,
        };
        assert_eq!(
            super::summary(&[messages], Some("Lin")),
            "Turn on Messages for Lin (all chats)"
        );
        let calendar = plain(&["Calendar"])[0];
        assert_eq!(
            super::summary(&[calendar, messages, calendar], Some("Lin")),
            "Turn on Calendar, Messages (all chats) and Calendar for Lin"
        );
    }

    #[test]
    fn a_summary_names_every_ability_while_the_names_fit() {
        assert_eq!(
            summary(&["Calendar"], Some("Lin")),
            "Turn on Calendar for Lin"
        );
        assert_eq!(
            summary(&["Calendar", "Contacts"], None),
            "Turn on Calendar and Contacts for this Fonso"
        );
        assert_eq!(
            summary(&["Calendar", "Contacts", "Reminders"], Some("Lin")),
            "Turn on Calendar, Contacts and Reminders for Lin"
        );
        let fits = "y".repeat(CONFIRM_SUMMARY_LIMIT - "Turn on  and x for Lin".len());
        let named = summary(&[fits.as_str(), "x"], Some("Lin"));
        assert_eq!(named.chars().count(), CONFIRM_SUMMARY_LIMIT);
        assert!(named.contains(&fits));
        // One character more, and the line says how many there are.
        assert_eq!(
            summary(&[&fits, "xy"], Some("Lin")),
            "Turn on 2 abilities for Lin"
        );
    }

    #[test]
    fn a_summary_counts_the_abilities_when_their_names_do_not_fit() {
        let long = "x".repeat(60);
        assert_eq!(
            summary(&[long.as_str(); 7], Some("Linda")),
            "Turn on 7 abilities for Linda"
        );
        assert_eq!(
            summary(&["Calendar", "Contacts"], Some(&"L".repeat(200))),
            "Turn on 2 abilities for this Fonso"
        );
        // Nothing stands in for the name of a single ability.
        let one = summary(&["x".repeat(200).as_str()], None);
        assert!(one.chars().count() > CONFIRM_SUMMARY_LIMIT);
    }
}
