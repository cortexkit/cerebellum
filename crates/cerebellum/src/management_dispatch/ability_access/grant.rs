use super::{
    catalog_refusal, invalid, pick_refusal, refusal, resolve_local, resolve_named, GrantItem,
    GrantParams, ResolvedPackage,
};
use crate::ability_catalog::reconcile::{self, CatalogIdentity};
use crate::ability_grants::{
    card_picks::{OfferedPicks, PickError, PickRequest},
    card_text,
    turn_on::{map_picks, AbilityVersion},
    AbilityGrants, GrantCommit, GrantRow, Picks, Stamp, StoreError,
};
use crate::management_dispatch::operator_confirmation::{self, Check};
use crate::{AcceptedBindFacts, Planes, TerminalArbiter};
use cerebellum_ability::package::Package;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use subc_protocol::Frame;
use tokio::sync::mpsc;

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

/// A request that passed the checks made before the operator is asked.
struct Checked {
    version: AbilityVersion,
    picks: Picks,
}

/// How the commit after a confirmation ended.
enum Committed {
    Saved(&'static str),
    Refused(Value),
    /// The request stopped; [`TerminalArbiter`] sends the only reply.
    Stopped,
}

/// One `items` entry that passed its checks, held until the confirmation.
struct CheckedItem<'r> {
    ability: &'r str,
    resolved: ResolvedPackage,
    stamp: Stamp,
    requested: BTreeMap<String, Vec<String>>,
    checked: Checked,
}

impl Call<'_> {
    async fn choices(&self, version: &AbilityVersion) -> Result<OfferedPicks, PickError> {
        OfferedPicks::read(
            self.planes,
            self.facts,
            self.gate.clone(),
            &version.reach,
            PickRequest::Grant,
            |_| None,
        )
        .await
    }

    /// Check a request against the package it names. `Err(None)` means the
    /// request stopped while the choices were read.
    async fn check(
        &self,
        package: &Package,
        request: &GrantParams<'_>,
    ) -> Result<Checked, Option<Value>> {
        let version = AbilityVersion::from_package(package);
        if request.reach_digest != version.reach_digest {
            return Err(Some(refusal("ability_changed")));
        }
        let offer = match self.choices(&version).await {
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
            Ok(picks) => Ok(Checked { version, picks }),
            Err(error) => Err(Some(invalid(
                "picks",
                error.reason().expect("pick refusal"),
            ))),
        }
    }

    /// Ask the operator once to turn on every titled ability. `Err(None)`
    /// means the request stopped during the confirmation.
    async fn confirm(&self, agent_id: &str, titles: &[&str]) -> Result<(), Option<Value>> {
        let name = match self.planes.management.ability_fleet_identity() {
            Some(fleet) => fleet.name(agent_id).await,
            None => None,
        };
        let summary = summary(titles, name.as_deref());
        match operator_confirmation::confirm(
            self.frame,
            self.writer,
            self.facts,
            self.planes,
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
    /// then save its row and publish the change.
    async fn commit(
        &self,
        store: &AbilityGrants,
        agent_id: &str,
        stamp: Stamp,
        identity: Option<&CatalogIdentity>,
        Checked { version, picks }: Checked,
        requested: &BTreeMap<String, Vec<String>>,
    ) -> Result<Committed, StoreError> {
        let changed = || Ok(Committed::Refused(refusal("ability_changed")));
        // Rechecking a confirmed request must not clean up rows or publish a
        // notice. The stamp detects a removal observed by another request,
        // even if the package is back by the time we recheck.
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
        let offer = match self.choices(&current).await {
            Ok(offer) => offer,
            Err(PickError::NothingToPick) => return changed(),
            Err(error) => {
                return Ok(pick_refusal(error).map_or(Committed::Stopped, Committed::Refused))
            }
        };
        if !map_picks(&offer, requested).is_ok_and(|fresh| fresh == picks) {
            return changed();
        }
        #[cfg(test)]
        if let Some(hold) = &self
            .planes
            .management
            .ability_access_fixture
            .before_grant_commit
        {
            hold().await;
        }
        let row = GrantRow {
            agent_id: agent_id.into(),
            ability: current.ability,
            reach: current.reach,
            reach_digest: current.reach_digest,
            acts_allowed: current.acts,
            picks,
            granted_at_ms: crate::wall_clock_ms(),
            machine_uuid: None,
        };
        let route = &self.frame.header;
        let catalog = reconcile::catalog(self.planes, &row.ability)?;
        let _commit = catalog.map(reconcile::Reconciler::serving).transpose()?;
        let mut refused = None;
        let committed = store.commit_settings_grant(row, stamp, || {
            if self.planes.routes.get(route.channel, route.epoch).is_none()
                || self.gate.gate.stopped()
            {
                return false;
            }
            if let (Some(catalog), Some(identity)) = (catalog, identity) {
                refused = catalog.verify_offer(identity).err();
            } else if catalog.is_some_and(|catalog| catalog.installed(&version.ability)) {
                refused = Some(reconcile::SelectionError::Changed);
            }
            refused.is_none()
        })?;
        if let Some(error) = refused {
            return Ok(Committed::Refused(catalog_refusal(error.code())));
        }
        match committed {
            GrantCommit::Saved(change) => {
                let state = change.state.as_str();
                let marker = match (catalog, identity) {
                    (Some(catalog), Some(identity)) => catalog.granted(agent_id, identity),
                    _ => Ok(()),
                };
                self.planes.calls.events.ability_access_changed(change);
                marker?;
                Ok(Committed::Saved(state))
            }
            GrantCommit::Stale => changed(),
            GrantCommit::Stopped => Ok(Committed::Stopped),
        }
    }

    pub(super) async fn run(
        &self,
        store: &AbilityGrants,
        agent_id: &str,
        package: &Package,
        stamp: Stamp,
        request: GrantParams<'_>,
        identity: Option<&CatalogIdentity>,
    ) -> Result<Option<Value>, StoreError> {
        let checked = match self.check(package, &request).await {
            Ok(checked) => checked,
            Err(reply) => return Ok(reply),
        };
        if let Err(reply) = self.confirm(agent_id, &[title(package)]).await {
            return Ok(reply);
        }
        let committed = self
            .commit(store, agent_id, stamp, identity, checked, &request.picks)
            .await?;
        Ok(match committed {
            Committed::Saved(state) => Some(json!({"result": {"state": state}})),
            Committed::Refused(reply) => Some(reply),
            Committed::Stopped => None,
        })
    }

    /// Grant several abilities under one confirmation. Every item is checked
    /// before the operator is asked, and any refusal refuses the whole request
    /// naming that item's ability. After the confirmation each item is
    /// rechecked and committed on its own, in request order, so one changed
    /// ability does not undo the others.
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
            let item = match self.check(resolved.package(), &grant).await {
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

        let titles: Vec<_> = checked
            .iter()
            .map(|item| title(item.resolved.package()))
            .collect();
        if let Err(reply) = self.confirm(agent_id, &titles).await {
            return Ok(reply);
        }

        let mut results = Vec::with_capacity(checked.len());
        for item in checked {
            let identity = item.resolved.selected().map(|copy| &copy.identity);
            let committed = self
                .commit(
                    store,
                    agent_id,
                    item.stamp,
                    identity,
                    item.checked,
                    &item.requested,
                )
                .await;
            let ability = item.ability;
            results.push(match committed {
                Ok(Committed::Saved(state)) => json!({"ability": ability, "state": state}),
                Ok(Committed::Refused(reply)) => json!({"ability": ability, "refusal": reply}),
                Ok(Committed::Stopped) => return Ok(None),
                // Earlier items may already be saved, so a store failure is
                // this item's refusal rather than the whole request's.
                Err(error) => json!({"ability": ability, "refusal": refusal(error.code())}),
            });
        }
        Ok(Some(json!({"result": {"items": results}})))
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

/// The confirmation summary, naming every ability: "Turn on Calendar,
/// Contacts and Reminders for Lin". When the list would make the summary too
/// long for `operator.confirm`, it counts the abilities instead. One ability
/// is always named, as the single form has always done.
fn summary(titles: &[&str], name: Option<&str>) -> String {
    let listed = match titles {
        [] | [_] => titles.concat(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    let summary = card_text::summary(&listed, name);
    if titles.len() < 2 || summary.chars().count() <= CONFIRM_SUMMARY_LIMIT {
        summary
    } else {
        card_text::summary(&format!("{} abilities", titles.len()), name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_summary_lists_every_title_and_counts_them_past_the_limit() {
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
        assert_eq!(
            summary(&titles, Some("Lin")),
            "Turn on 16 abilities for Lin"
        );
        // Exactly at the limit the list is still named.
        let fits = "y".repeat(CONFIRM_SUMMARY_LIMIT - "Turn on  and x for Lin".len());
        let named = summary(&[fits.as_str(), "x"], Some("Lin"));
        assert_eq!(named.chars().count(), CONFIRM_SUMMARY_LIMIT);
        assert!(named.contains(&fits));
    }
}
