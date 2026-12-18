use super::{catalog_refusal, invalid, pick_refusal, refusal, resolve_local, GrantParams};
use crate::ability_catalog::reconcile::{self, CatalogIdentity};
use crate::ability_grants::{
    card_picks::{OfferedPicks, PickError, PickRequest},
    card_text,
    turn_on::{map_picks, AbilityVersion},
    AbilityGrants, GrantCommit, GrantRow, Stamp, StoreError,
};
use crate::management_dispatch::operator_confirmation::{self, Check};
use crate::{AcceptedBindFacts, Planes, TerminalArbiter};
use cerebellum_ability::package::Package;
use serde_json::{json, Value};
use std::sync::Arc;
use subc_protocol::Frame;
use tokio::sync::mpsc;

pub(super) struct Call<'a> {
    pub(super) frame: &'a Frame,
    pub(super) writer: &'a mpsc::Sender<Frame>,
    pub(super) facts: &'a AcceptedBindFacts,
    pub(super) planes: &'a Planes,
    pub(super) gate: Arc<TerminalArbiter>,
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

    pub(super) async fn run(
        &self,
        store: &AbilityGrants,
        agent_id: &str,
        package: &Package,
        stamp: Stamp,
        request: GrantParams<'_>,
        identity: Option<&CatalogIdentity>,
    ) -> Result<Option<Value>, StoreError> {
        let version = AbilityVersion::from_package(package);
        let changed = || Some(refusal("ability_changed"));
        if request.reach_digest != version.reach_digest {
            return Ok(changed());
        }
        let offer = match self.choices(&version).await {
            Ok(offer) => offer,
            Err(PickError::NothingToPick) => {
                let reason = if request.picks.is_empty() {
                    "no_picks"
                } else {
                    "not_offered"
                };
                return Ok(Some(invalid("picks", reason)));
            }
            Err(error) => return Ok(pick_refusal(error)),
        };
        let picks = match map_picks(&offer, &request.picks) {
            Ok(picks) => picks,
            Err(error) => {
                return Ok(Some(invalid(
                    "picks",
                    error.reason().expect("pick refusal"),
                )))
            }
        };

        let name = match self.planes.management.ability_fleet_identity() {
            Some(fleet) => fleet.name(agent_id).await,
            None => None,
        };
        let title = package.manifest()["title"]
            .as_str()
            .expect("validated ability title");
        let summary = card_text::summary(title, name.as_deref());
        match operator_confirmation::confirm(
            self.frame,
            self.writer,
            self.facts,
            self.planes,
            super::GRANT,
            &summary,
        )
        .await
        {
            Check::Confirmed => {}
            Check::Refused(reply) => return Ok(Some(reply)),
            Check::Stopped => return Ok(None),
        }

        // Rechecking a confirmed request must not clean up rows or publish a
        // notice. The stamp detects a removal observed by another request,
        // even if the package is back by the time we recheck.
        let current = if identity.is_some() {
            version.clone()
        } else {
            let Ok(Some(current)) = resolve_local(self.planes, &version.ability) else {
                return Ok(changed());
            };
            AbilityVersion::from_package(&current)
        };
        if current.reach_digest != version.reach_digest || current.acts != version.acts {
            return Ok(changed());
        }
        let offer = match self.choices(&current).await {
            Ok(offer) => offer,
            Err(PickError::NothingToPick) => return Ok(changed()),
            Err(error) => return Ok(pick_refusal(error)),
        };
        if !map_picks(&offer, &request.picks).is_ok_and(|fresh| fresh == picks) {
            return Ok(changed());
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
            return Ok(Some(catalog_refusal(error.code())));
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
                Ok(Some(json!({"result": {"state": state}})))
            }
            GrantCommit::Stale => Ok(changed()),
            GrantCommit::Stopped => Ok(None),
        }
    }
}
