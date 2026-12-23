#[cfg(any(test, organizer_changes_reviewed))]
mod organizer;
mod withdrawal;

use super::{
    catalog_refusal, invalid, pick_refusal, refusal, resolve_local, resolve_named, GrantItem,
    GrantParams, ResolvedPackage,
};
use crate::ability_catalog::reconcile::{self, CatalogIdentity, Reconciler, SelectionError};
use crate::ability_grants::{
    card_picks::{OfferedPicks, PickError, PickRequest},
    card_text,
    turn_on::{map_picks, AbilityVersion, Settlement},
    AbilityGrants, AccessState, CommittedChange, GrantCommit, GrantRow, Picks, Snapshot, Stamp,
    StoreError,
};
use crate::management_dispatch::operator_confirmation::{self, Check, Subject};
use crate::organizer_wording;
use crate::{AcceptedBindFacts, Planes, TerminalArbiter};
use cerebellum_ability::{package::Package, tokens::TOKENS};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use subc_protocol::Frame;
use tokio::sync::mpsc;

#[cfg(any(test, organizer_changes_reviewed))]
use crate::ability_grants::settings_save::{CheckedSave, SaveItem, SettingsSave, Settling};

/// The longest summary `operator.confirm` accepts, in characters; the operator
/// confirmation refuses a longer one as `summary_invalid`.
const CONFIRM_SUMMARY_LIMIT: usize = 200;

pub(super) struct Call<'a> {
    pub(super) frame: &'a Frame,
    pub(super) writer: &'a mpsc::Sender<Frame>,
    pub(super) facts: &'a AcceptedBindFacts,
    pub(super) planes: &'a Planes,
    pub(super) gate: Arc<TerminalArbiter>,
}

/// A request that passed the checks made before the operator is asked or, for a
/// pure withdrawal, before the commit.
struct Checked {
    version: AbilityVersion,
    picks: Picks,
    /// The grant this one replaces, if any. Its addresses stay offered.
    saved: Option<GrantRow>,
    /// Whether the Fonso can make changes afterwards, where the confirmation
    /// has to say so.
    changes: Option<bool>,
    /// Whether the save only takes something away or changes nothing: the saved
    /// grant already allows every pick, and changes aren't turned on. Like
    /// turning the ability off, it needs no confirmation.
    pure_withdrawal: bool,
    /// Set for an ability whose items this computer can change.
    #[cfg(any(test, organizer_changes_reviewed))]
    organizer: Option<organizer::Organizer>,
}

impl Checked {
    /// Whether the save withdraws the changes and standing approvals of every
    /// Fonso, because the saved ones can't be read.
    fn withdraws_all_changes(&self) -> bool {
        #[cfg(any(test, organizer_changes_reviewed))]
        return self
            .organizer
            .is_some_and(|organizer| organizer.state.needs_emptying());
        #[cfg(not(any(test, organizer_changes_reviewed)))]
        false
    }

    fn listed<'a>(&self, package: &'a Package) -> Listed<'a> {
        Listed {
            title: title(package),
            changes: self.changes,
            withdraws_all_changes: self.withdraws_all_changes(),
            all_chats: picks_every_chat(&self.picks),
        }
    }
}

/// How the confirmation names one ability.
#[derive(Clone, Copy)]
struct Listed<'a> {
    title: &'a str,
    /// Whether the Fonso can also make changes, or `None` for an ability
    /// without that choice.
    changes: Option<bool>,
    withdraws_all_changes: bool,
    /// Whether the picks open every chat.
    all_chats: bool,
}

/// One `items` entry that passed its checks, held until the confirmation.
struct CheckedItem<'r> {
    ability: &'r str,
    resolved: ResolvedPackage,
    stamp: Stamp,
    requested: BTreeMap<String, Vec<String>>,
    checked: Checked,
}

/// A request whose grant rows are saved.
struct Saved {
    /// The rows that were written.
    rows: Vec<CommittedChange>,
    /// For each requested ability, whether the Fonso can make changes now.
    /// `None` for an ability without that choice.
    changes: Vec<Option<bool>>,
    /// What an organizer save still has to settle.
    #[cfg(any(test, organizer_changes_reviewed))]
    settling: Option<Settling>,
}

impl Saved {
    /// A save of these rows and nothing else.
    fn plain(rows: Vec<CommittedChange>) -> Self {
        Self {
            changes: vec![None; rows.len()],
            rows,
            #[cfg(any(test, organizer_changes_reviewed))]
            settling: None,
        }
    }

    /// Wait until the save can be confirmed. Returns the reply if it can't be.
    async fn unconfirmed(self) -> Option<Value> {
        #[cfg(any(test, organizer_changes_reviewed))]
        if let Some(settling) = self.settling {
            return organizer::settle(settling).await;
        }
        None
    }
}

/// Complete one saved ability's entry in the reply.
fn granted(mut entry: Value, changes: Option<bool>) -> Value {
    entry["state"] = json!(AccessState::Granted.as_str());
    if let Some(changes) = changes {
        entry["changes"] = json!(changes);
    }
    entry
}

/// `Err` holds the refusal of a request that saved nothing, or `None` if the
/// request stopped; [`TerminalArbiter`] then sends the only reply.
type SaveResult = Result<Result<Saved, Option<Value>>, StoreError>;

impl CheckedItem<'_> {
    fn identity(&self) -> Option<&CatalogIdentity> {
        self.resolved.selected().map(|copy| &copy.identity)
    }
}

impl Call<'_> {
    async fn choices(
        &self,
        version: &AbilityVersion,
        saved: Option<&GrantRow>,
    ) -> Result<OfferedPicks, PickError> {
        OfferedPicks::read(
            self.planes,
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
        store: &AbilityGrants,
        package: &Package,
        saved: Option<GrantRow>,
        request: &GrantParams<'_>,
    ) -> Result<Checked, Option<Value>> {
        let version = AbilityVersion::from_package(package);
        if request.reach_digest != version.reach_digest {
            return Err(Some(refusal("ability_changed")));
        }
        if request.changes == Some(true) && !store.supports_changes(&version.ability) {
            return Err(Some(invalid(&request.changes_path, "invalid_value")));
        }
        let changes = store
            .confirmation_states_changes(&version.ability)
            .then_some(request.changes == Some(true));
        #[cfg(any(test, organizer_changes_reviewed))]
        let organizer = self.organizer(store, &version, saved.as_ref(), request)?;
        let checked = |picks, saved, pure_withdrawal| Checked {
            version: version.clone(),
            picks,
            saved,
            changes,
            pure_withdrawal,
            #[cfg(any(test, organizer_changes_reviewed))]
            organizer,
        };
        // A grant that allows less than this version needs, or was given for
        // another reach, can't show that the save gives nothing.
        let allowed = super::covering(saved.as_ref(), &version)
            .filter(|row| row.reach_digest == version.reach_digest);
        #[cfg(any(test, organizer_changes_reviewed))]
        let allowed =
            allowed.filter(|_| organizer.is_none_or(|organizer| organizer.gives_nothing()));
        if let Some(row) = allowed {
            // Without a live read, a place that is gone can't block dropping
            // it, and turning changes off doesn't wait behind a running change.
            let platform = self.planes.management.abilities.platform;
            match withdrawal::withdrawn_picks(row, platform, &request.picks) {
                Ok(Some(picks)) => return Ok(checked(picks, saved, true)),
                Ok(None) => {}
                Err(error) => return Err(Some(invalid_picks(error))),
            }
        }
        let offer = match self.choices(&version, saved.as_ref()).await {
            Ok(offer) => offer,
            Err(PickError::NothingToPick) => {
                let reason = if request.picks.is_empty() {
                    "no_picks"
                } else {
                    "not_offered"
                };
                return Err(Some(invalid("picks", reason)));
            }
            Err(error) => return Err(pick_refusal(error)),
        };
        match map_picks(&offer, &request.picks) {
            Ok(picks) => {
                // Only a grant of a whole store still allows them here: it
                // doesn't name the places in it, so the live choices had to say
                // which ones were picked.
                let pure_withdrawal = allowed.is_some_and(|row| picks.within(&row.picks));
                Ok(checked(picks, saved, pure_withdrawal))
            }
            Err(error) => Err(Some(invalid_picks(error))),
        }
    }

    /// Ask the operator once to turn on every ability of `subject`, naming each
    /// by its title and, where there is that choice, whether the Fonso can also
    /// make changes. A batch whose full text doesn't fit is refused before
    /// anyone is asked. `Err(None)` means the request stopped during the
    /// confirmation.
    async fn confirm(
        &self,
        subject: Subject<'_>,
        items: &[Listed<'_>],
    ) -> Result<(), Option<Value>> {
        let name = match self.planes.management.ability_fleet_identity() {
            Some(fleet) => fleet.name(subject.agent_id).await,
            None => None,
        };
        let fits = items_that_fit(items, name.as_deref());
        // When not even the first item fits, no smaller batch would help, and
        // the operator confirmation refuses the summary as it does for a
        // single ability.
        if (1..items.len()).contains(&fits) {
            let mut reply = invalid("/items", "invalid_value");
            reply["detail"]["max"] = json!(fits);
            return Err(Some(reply));
        }
        let summary = summary(items, name.as_deref());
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

    /// Recheck a checked request against the current package and choices,
    /// without saving anything. `Err(None)` means the request stopped while
    /// the choices were read.
    async fn recheck(
        &self,
        identity: Option<&CatalogIdentity>,
        checked: &Checked,
        requested: &BTreeMap<String, Vec<String>>,
    ) -> Result<AbilityVersion, Option<Value>> {
        let Checked {
            version,
            picks,
            saved,
            ..
        } = checked;
        let changed = || Err(Some(refusal("ability_changed")));
        // Rechecking a request must not clean up rows or publish a notice. The
        // stamp detects a removal observed by another request, even if the
        // package is back by the time we recheck.
        let current = if identity.is_some() {
            version.clone()
        } else {
            let Ok(Some(current)) = resolve_local(self.planes, &version.ability) else {
                return changed();
            };
            AbilityVersion::from_package(&current)
        };
        if current.reach_digest != version.reach_digest || current.acts != version.acts {
            return changed();
        }
        if checked.pure_withdrawal {
            // The saved grant allows these picks, and the commit still compares
            // that grant under its locks. The live choices don't matter.
            return Ok(current);
        }
        let offer = match self.choices(&current, saved.as_ref()).await {
            Ok(offer) => offer,
            Err(PickError::NothingToPick) => return changed(),
            Err(error) => return Err(pick_refusal(error)),
        };
        if !map_picks(&offer, requested).is_ok_and(|fresh| fresh == *picks) {
            return changed();
        }
        Ok(current)
    }

    #[cfg(test)]
    async fn hold_before_commit(&self) {
        if let Some(hold) = &self
            .planes
            .management
            .ability_access_fixture
            .before_grant_commit
        {
            hold().await;
        }
    }

    /// Journal what came of a request that reached its commit, then pass it on.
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
        operator_confirmation::record_result(self.facts, self.planes, subject, recorded).await;
        result
    }

    /// Whether the request may still save: its route is open and it has not
    /// been cancelled.
    fn live(&self) -> bool {
        let route = &self.frame.header;
        self.planes.routes.get(route.channel, route.epoch).is_some() && !self.gate.gate.stopped()
    }

    /// Recheck a checked request, then save its row, publish the change and
    /// wait for what the save left open. `Ok(None)` means the request stopped;
    /// [`TerminalArbiter`] sends the only reply.
    async fn commit(
        &self,
        store: &AbilityGrants,
        agent_id: &str,
        stamp: Stamp,
        identity: Option<&CatalogIdentity>,
        checked: Checked,
        requested: &BTreeMap<String, Vec<String>>,
    ) -> Result<Option<Value>, StoreError> {
        let current = match self.recheck(identity, &checked, requested).await {
            Ok(current) => current,
            Err(reply) => return Ok(reply),
        };
        #[cfg(test)]
        self.hold_before_commit().await;
        let row = grant_row(agent_id, current, checked.picks.clone());
        let saved = match self.save(store, row, stamp, identity, &checked)? {
            Ok(saved) => saved,
            Err(reply) => return Ok(reply),
        };
        let result = granted(json!({}), saved.changes.first().copied().flatten());
        let unconfirmed = saved.unconfirmed().await;
        Ok(unconfirmed.or_else(|| Some(json!({"result": result}))))
    }

    /// Save one rechecked row and publish the change. All locks are released
    /// on return.
    fn save(
        &self,
        store: &AbilityGrants,
        row: GrantRow,
        stamp: Stamp,
        identity: Option<&CatalogIdentity>,
        _checked: &Checked,
    ) -> SaveResult {
        let agent_id = row.agent_id.clone();
        let ability = row.ability.clone();
        let catalog = reconcile::catalog(self.planes, &ability)?;
        let _commit = catalog.map(Reconciler::serving).transpose()?;
        #[cfg(any(test, organizer_changes_reviewed))]
        {
            let items = vec![SaveItem {
                row: row.clone(),
                stamp,
                organizer: _checked.organizer.map(|organizer| organizer.item),
            }];
            if store.needs_organizer_recheck(&items) {
                // These abilities are built in, so there is no installation
                // to verify.
                let state = _checked.organizer.map(|organizer| organizer.state);
                let live = || self.live();
                let save = store
                    .recheck_settings_save(_commit.as_ref(), state, items, live, |_| true)?
                    .map(CheckedSave::commit)
                    .transpose()?;
                return Ok(match save {
                    Some(SettingsSave::Saved(saved)) => {
                        let saved = Saved::from(saved);
                        self.planes.calls.events.ability_access_batch(&saved.rows);
                        Ok(saved)
                    }
                    _ if !self.live() => Err(None),
                    Some(SettingsSave::Unconfirmed) => Err(Some(organizer::unconfirmed_save())),
                    None => Err(Some(refusal("ability_changed"))),
                });
            }
        }
        let mut refused = None;
        let committed = store.commit_settings_grant(row, stamp, || {
            if !self.live() {
                return false;
            }
            refused = verify_catalog(catalog, identity, &ability).err();
            refused.is_none()
        })?;
        if let Some(error) = refused {
            return Ok(Err(Some(catalog_refusal(error.code()))));
        }
        Ok(match committed {
            GrantCommit::Saved(change) => {
                if let (Some(catalog), Some(identity)) = (catalog, identity) {
                    // The row is saved, so a failed marker write must not be reported as unsaved.
                    let _ = catalog.granted(&agent_id, identity);
                }
                self.planes
                    .calls
                    .events
                    .ability_access_changed(change.clone());
                Ok(Saved::plain(vec![change]))
            }
            GrantCommit::Stale => Err(Some(refusal("ability_changed"))),
            GrantCommit::Stopped => Err(None),
        })
    }

    pub(super) async fn run(
        &self,
        store: &AbilityGrants,
        agent_id: &str,
        package: &Package,
        Snapshot { row, stamp }: Snapshot,
        request: GrantParams<'_>,
        identity: Option<&CatalogIdentity>,
    ) -> Result<Option<Value>, StoreError> {
        let checked = match self.check(store, package, row, &request).await {
            Ok(checked) => checked,
            Err(reply) => return Ok(reply),
        };
        let ability = checked.version.ability.clone();
        let subject = Subject {
            agent_id,
            abilities: &[&ability],
        };
        if !checked.pure_withdrawal {
            if let Err(reply) = self.confirm(subject, &[checked.listed(package)]).await {
                return Ok(reply);
            }
        }
        let result = self
            .commit(store, agent_id, stamp, identity, checked, &request.picks)
            .await;
        self.record_result(subject, result).await
    }

    /// Grant several abilities under one confirmation. Every item is checked
    /// before the operator is asked, and any refusal refuses the whole request
    /// naming that item's ability. The operator approves the listed abilities
    /// together, so [`Self::commit_items`] then saves all of them or none.
    /// Nobody is asked when every item is a pure withdrawal. Otherwise the
    /// confirmation names all items, pure withdrawals included.
    pub(super) async fn run_items(
        &self,
        store: &AbilityGrants,
        agent_id: &str,
        items: Vec<GrantItem<'_>>,
    ) -> Result<Option<Value>, StoreError> {
        let mut checked = Vec::with_capacity(items.len());
        for GrantItem { ability, grant } in items {
            let catalog = reconcile::catalog(self.planes, ability)?;
            let (resolved, snapshot) =
                match resolve_named(self.planes, store, catalog, agent_id, ability)? {
                    Ok(found) => found,
                    Err(reply) => return Ok(Some(naming(reply, ability))),
                };
            let item = match self
                .check(store, resolved.package(), snapshot.row, &grant)
                .await
            {
                Ok(item) => item,
                Err(reply) => return Ok(reply.map(|reply| naming(reply, ability))),
            };
            checked.push(CheckedItem {
                ability,
                resolved,
                stamp: snapshot.stamp,
                requested: grant.picks,
                checked: item,
            });
        }

        let listed: Vec<_> = checked
            .iter()
            .map(|item| item.checked.listed(item.resolved.package()))
            .collect();
        let abilities: Vec<_> = checked.iter().map(|item| item.ability).collect();
        let subject = Subject {
            agent_id,
            abilities: &abilities,
        };
        if !checked.iter().all(|item| item.checked.pure_withdrawal) {
            if let Err(reply) = self.confirm(subject, &listed).await {
                return Ok(reply);
            }
        }
        let result = self.commit_items(store, agent_id, checked).await;
        self.record_result(subject, result).await
    }

    /// Recheck every checked item, then save all their rows in one write and
    /// publish the changes in request order. Any refused item refuses the whole
    /// request, naming every refused ability, with nothing saved. `Ok(None)`
    /// means the request stopped; [`TerminalArbiter`] sends the only reply.
    async fn commit_items(
        &self,
        store: &AbilityGrants,
        agent_id: &str,
        items: Vec<CheckedItem<'_>>,
    ) -> Result<Option<Value>, StoreError> {
        let mut refusals = Vec::with_capacity(items.len());
        let mut grants = Vec::with_capacity(items.len());
        for item in &items {
            let checked = &item.checked;
            let (version, refused) = match self
                .recheck(item.identity(), checked, &item.requested)
                .await
            {
                Ok(current) => (current, None),
                // This row is never saved, but the later checks still run on
                // every item so that the refusal names all that changed.
                Err(Some(reply)) => (checked.version.clone(), Some(reply)),
                Err(None) => return Ok(None),
            };
            refusals.push(refused);
            let row = grant_row(agent_id, version, checked.picks.clone());
            grants.push((row, item.stamp));
        }
        #[cfg(test)]
        self.hold_before_commit().await;
        let saved = match self.save_items(store, agent_id, &items, grants, refusals)? {
            Ok(saved) => saved,
            Err(reply) => return Ok(reply),
        };
        let results: Vec<_> = items
            .iter()
            .zip(&saved.changes)
            .map(|(item, changes)| granted(json!({"ability": item.ability}), *changes))
            .collect();
        let unconfirmed = saved.unconfirmed().await;
        Ok(unconfirmed.or_else(|| Some(json!({"result": {"items": results}}))))
    }

    /// Save the rechecked rows unless an item was refused, and publish the
    /// changes. All locks are released on return.
    fn save_items(
        &self,
        store: &AbilityGrants,
        agent_id: &str,
        items: &[CheckedItem<'_>],
        grants: Vec<(GrantRow, Stamp)>,
        mut refusals: Vec<Option<Value>>,
    ) -> SaveResult {
        let catalogs = items
            .iter()
            .map(|item| reconcile::catalog(self.planes, item.ability))
            .collect::<Result<Vec<_>, _>>()?;
        // Every catalog item has the same reconciler, whose commit lock must be
        // taken only once. As everywhere, it is taken before the store lock.
        let reconciler = catalogs.iter().copied().flatten().next();
        let _commit = reconciler.map(Reconciler::serving).transpose()?;
        for ((item, catalog), refused) in items.iter().zip(catalogs).zip(&mut refusals) {
            if refused.is_none() {
                *refused = verify_catalog(catalog, item.identity(), item.ability)
                    .err()
                    .map(|error| catalog_refusal(error.code()));
            }
        }
        let mut live = true;
        let admit = |stale: &[bool]| {
            live = self.live();
            for (refused, stale) in refusals.iter_mut().zip(stale) {
                if *stale {
                    refused.get_or_insert_with(|| refusal("ability_changed"));
                }
            }
            live && refusals.iter().all(Option::is_none)
        };
        #[cfg(any(test, organizer_changes_reviewed))]
        let committed = {
            let rechecked: Vec<_> = grants
                .iter()
                .zip(items)
                .map(|((row, stamp), item)| SaveItem {
                    row: row.clone(),
                    stamp: *stamp,
                    organizer: item.checked.organizer.map(|organizer| organizer.item),
                })
                .collect();
            if store.needs_organizer_recheck(&rechecked) {
                let state = organizer::confirmed_state(
                    items.iter().filter_map(|item| item.checked.organizer),
                );
                let route_live = || self.live();
                let save = store
                    .recheck_settings_save(_commit.as_ref(), state, rechecked, route_live, admit)?
                    .map(CheckedSave::commit)
                    .transpose()?;
                match save {
                    Some(SettingsSave::Saved(saved)) => Some(Saved::from(saved)),
                    // The request can stop before any item is compared.
                    _ if !self.live() => return Ok(Err(None)),
                    Some(SettingsSave::Unconfirmed) => {
                        return Ok(Err(Some(organizer::unconfirmed_save())));
                    }
                    None => None,
                }
            } else {
                store
                    .commit_settings_grants(grants, admit)?
                    .map(Saved::plain)
            }
        };
        #[cfg(not(any(test, organizer_changes_reviewed)))]
        let committed = store
            .commit_settings_grants(grants, admit)?
            .map(Saved::plain);
        if !live {
            return Ok(Err(None));
        }
        let Some(saved) = committed else {
            let refused = items
                .iter()
                .zip(refusals)
                .filter_map(|(item, refused)| Some((item.ability, refused?)))
                .collect();
            return Ok(Err(Some(refused_items(refused))));
        };
        if let Some(reconciler) = reconciler {
            let identities: Vec<_> = items.iter().filter_map(CheckedItem::identity).collect();
            // The rows are already saved, and a marker has no effect while its
            // row exists. Failing here would tell the caller that nothing was
            // saved.
            let _ = reconciler.granted_all(agent_id, &identities);
        }
        // One queue entry, so a full queue can't announce only part of the save.
        self.planes.calls.events.ability_access_batch(&saved.rows);
        Ok(Ok(saved))
    }
}

/// The refusal of picks that can't be used.
fn invalid_picks(error: Settlement) -> Value {
    invalid("picks", error.reason().expect("pick refusal"))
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

fn title(package: &Package) -> &str {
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

/// Refuse a whole request at its commit with the refusal of its first refused
/// item, naming that item's ability. When several items were refused,
/// `detail.abilities` also lists all of their abilities in request order.
fn refused_items(refused: Vec<(&str, Value)>) -> Value {
    let abilities: Vec<_> = refused.iter().map(|(ability, _)| *ability).collect();
    let several = (abilities.len() > 1).then(|| json!(abilities));
    let (ability, reply) = refused
        .into_iter()
        .next()
        .expect("a declined save has a refused item");
    let mut reply = naming(reply, ability);
    if let Some(abilities) = several {
        reply["detail"]["abilities"] = abilities;
    }
    reply
}

/// How many items from the start of the list fit in one confirmation summary.
fn items_that_fit(items: &[Listed<'_>], name: Option<&str>) -> usize {
    (1..=items.len())
        .take_while(|&count| {
            summary(&items[..count], name).chars().count() <= CONFIRM_SUMMARY_LIMIT
        })
        .count()
}

/// Whether the picks open every chat, now and later.
fn picks_every_chat(picks: &Picks) -> bool {
    TOKENS.iter().any(|info| {
        info.scope_check.covering_id().is_some_and(|all| {
            picks
                .stores
                .get(info.token.as_str())
                .is_some_and(|ids| ids.iter().any(|id| id == all))
        })
    })
}

const ALL_CHATS_PICKED: &str = " (all chats)";

/// The confirmation summary, naming every ability: "Turn on Calendar,
/// Contacts and Reminders for Lin". It never stands in a count for the names:
/// the person must see what they turn on. It also never leaves out that a Fonso
/// can make changes, that every chat was picked ("Turn on Messages for Lin (all
/// chats)", or next to the title when it names several abilities), or that the
/// save withdraws every Fonso's changes.
fn summary(items: &[Listed<'_>], name: Option<&str>) -> String {
    let title = |item: &Listed<'_>| match item.changes {
        Some(changes) => organizer_wording::title_with_access(item.title, changes),
        None => item.title.into(),
    };
    let note = |item: &Listed<'_>| if item.all_chats { ALL_CHATS_PICKED } else { "" };
    let mut summary = if let [item] = items {
        card_text::summary(&title(item), name) + note(item)
    } else {
        let titles: Vec<_> = items.iter().map(|item| title(item) + note(item)).collect();
        let listed = match titles.as_slice() {
            [] => String::new(),
            [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        };
        card_text::summary(&listed, name)
    };
    if items.iter().any(|item| item.withdraws_all_changes) {
        summary.push_str(organizer_wording::ALL_CHANGES_OFF);
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed<'a>(titles: &[&'a str]) -> Vec<Listed<'a>> {
        titles
            .iter()
            .map(|title| Listed {
                title,
                changes: None,
                withdraws_all_changes: false,
                all_chats: false,
            })
            .collect()
    }

    #[test]
    fn a_summary_says_when_every_chat_was_picked() {
        let calendar = listed(&["Calendar"])[0];
        let messages = Listed {
            title: "Messages",
            all_chats: true,
            ..calendar
        };
        assert_eq!(
            summary(&[messages], Some("Lin")),
            "Turn on Messages for Lin (all chats)"
        );
        assert_eq!(
            summary(&[calendar, messages, calendar], Some("Lin")),
            "Turn on Calendar, Messages (all chats) and Calendar for Lin"
        );
    }

    #[test]
    fn a_summary_lists_every_title_and_never_counts_them() {
        let summary = |titles: &[&str], name| summary(&listed(titles), name);
        let titles_that_fit = |titles: &[&str], name| items_that_fit(&listed(titles), name);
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
        let long = "x".repeat(60);
        let titles = [long.as_str(); 16];
        assert_eq!(summary(&titles, Some("Lin")).matches(&long).count(), 16);
        assert_eq!(titles_that_fit(&titles, Some("Lin")), 2);
        assert_eq!(titles_that_fit(&["x".repeat(200).as_str(), "y"], None), 0);
        // Exactly at the limit the list still fits, and one more doesn't.
        let fits = "y".repeat(CONFIRM_SUMMARY_LIMIT - "Turn on  and x for Lin".len());
        let named = summary(&[fits.as_str(), "x"], Some("Lin"));
        assert_eq!(named.chars().count(), CONFIRM_SUMMARY_LIMIT);
        assert!(named.contains(&fits));
        assert_eq!(titles_that_fit(&[&fits, "x"], Some("Lin")), 2);
        assert_eq!(titles_that_fit(&[&fits, "xy"], Some("Lin")), 1);
    }

    #[test]
    fn a_summary_says_what_each_fonso_can_do_and_never_drops_the_notice() {
        let item = |title, changes, withdraws_all_changes| Listed {
            all_chats: false,
            title,
            changes,
            withdraws_all_changes,
        };
        assert_eq!(
            summary(
                &[
                    item("Calendar", Some(true), false),
                    item("Notes", None, false),
                    item("Reminders", Some(false), false),
                ],
                Some("Lin")
            ),
            "Turn on Calendar (read and change), Notes and Reminders (read only) for Lin"
        );
        let all = ["Calendar", "Contacts", "Reminders"].map(|title| item(title, Some(true), true));
        let longest = summary(&all, None);
        assert!(
            longest.ends_with(organizer_wording::ALL_CHANGES_OFF),
            "{longest}"
        );
        assert_eq!(items_that_fit(&all, None), 3);
        // The notice counts from the first item that causes it.
        let title = "y".repeat(CONFIRM_SUMMARY_LIMIT - "Turn on  for Lin".len());
        let items = [
            item(title.as_str(), None, false),
            item("Calendar", Some(false), true),
        ];
        assert_eq!(items_that_fit(&items, Some("Lin")), 1);
        let title = "y".repeat(
            CONFIRM_SUMMARY_LIMIT
                - "Turn on  and Calendar (read only) for Lin".len()
                - organizer_wording::ALL_CHANGES_OFF.len(),
        );
        let items = [item(title.as_str(), None, false), items[1]];
        assert_eq!(items_that_fit(&items, Some("Lin")), 2);
        assert_eq!(items_that_fit(&items, Some("Lina")), 1);
    }
}
