//! Notes what a Fonso has read, so that it can change those items.

use std::sync::Arc;

use serde_json::Value;

use crate::{
    ability_changes::{
        image::StoredAbility,
        store::reads::{ReadItem, ReadScope},
    },
    ability_grants::GrantRow,
    ability_helper::change_turn::ApplyOutcome,
    management::ManagementPlane,
    TerminalArbiter,
};

/// A read or an `apply` that is about to be sent under a live opt-in. Its
/// reply is recorded only if that opt-in is still live when it arrives. The
/// call answers the same either way.
#[derive(Clone)]
pub(crate) struct Reads {
    management: Arc<ManagementPlane>,
    terminal: Arc<TerminalArbiter>,
    grant: (String, String),
    ability: StoredAbility,
    scope: ReadScope,
}

impl Reads {
    /// Call before sending. `None` while changes are off, for an ability that
    /// has no changes and for a stopped call.
    pub(crate) fn begin(
        management: &Arc<ManagementPlane>,
        terminal: &Arc<TerminalArbiter>,
        grant: &GrantRow,
    ) -> Option<Self> {
        let ability = StoredAbility::for_grant(&grant.ability)?;
        let changes = management.ability_changes.as_ref()?;
        let scope = changes
            .load(|| !terminal.gate.stopped())
            .ok()?
            .read_scope(grant)?;
        Some(Self::under(management, terminal, grant, ability, scope))
    }

    pub(super) fn under(
        management: &Arc<ManagementPlane>,
        terminal: &Arc<TerminalArbiter>,
        grant: &GrantRow,
        ability: StoredAbility,
        scope: ReadScope,
    ) -> Self {
        Self {
            management: Arc::clone(management),
            terminal: Arc::clone(terminal),
            grant: (grant.agent_id.clone(), grant.ability.clone()),
            ability,
            scope,
        }
    }

    /// The Fonso and the ability of the grant.
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "The step that sends the `apply` will need it")
    )]
    pub(super) fn grant(&self) -> (&str, &str) {
        (&self.grant.0, &self.grant.1)
    }

    pub(super) fn scope(&self) -> &ReadScope {
        &self.scope
    }

    /// The items of a list or get reply, as it goes back to the Fonso. An item
    /// without a revision can't be changed, so it is left out.
    pub(crate) fn record_reply(&self, result: &Value) {
        let items = match result["items"].as_array() {
            Some(items) => items.as_slice(),
            None => std::slice::from_ref(&result["item"]),
        };
        self.record(
            items
                .iter()
                .flat_map(|item| returned(self.ability, item))
                .collect(),
        );
    }

    /// The new revision of an item that was just changed, so that the next
    /// change to it needs no new read. A deletion has none.
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "The step that sends the `apply` will call it")
    )]
    pub(crate) fn record_saved(&self, place: &str, outcome: &ApplyOutcome) {
        let ApplyOutcome::Done {
            id,
            revision: Some(revision),
            ..
        } = outcome
        else {
            return;
        };
        let item = ReadItem {
            place: place.into(),
            item: id.clone(),
            revision: revision.clone(),
        };
        // An item is changed only after an uncut read, and what a change sets
        // is within the limits that a read cuts at.
        self.record(vec![(item, true)]);
    }

    fn record(&self, items: Vec<(ReadItem, bool)>) {
        let (Some(changes), Some(grants)) = (
            &self.management.ability_changes,
            &self.management.ability_grants,
        ) else {
            return;
        };
        if items.is_empty() {
            return;
        }
        // The change store is always locked before the grant store.
        let Ok(changes) = changes.load(|| !self.terminal.gate.stopped()) else {
            return;
        };
        let (agent, ability) = &self.grant;
        let Ok(current) = grants.snapshot(agent, ability) else {
            return;
        };
        changes.record_reads(&self.scope, current.row.as_ref(), items);
    }
}

/// One entry for each place the item was returned in, with whether the item
/// came back uncut.
fn returned(ability: StoredAbility, item: &Value) -> Vec<(ReadItem, bool)> {
    let (Some(id), Some(revision)) = (item["id"].as_str(), item["revision"].as_str()) else {
        return Vec::new();
    };
    let places = match ability {
        StoredAbility::Calendar => std::slice::from_ref(&item["calendar"]),
        StoredAbility::Reminders => std::slice::from_ref(&item["list"]),
        StoredAbility::Contacts => item["groups"].as_array().map_or(&[][..], Vec::as_slice),
    };
    let uncut = item["truncated"].as_array().is_some_and(Vec::is_empty);
    places
        .iter()
        .filter_map(Value::as_str)
        .map(|place| {
            let item = ReadItem {
                place: place.into(),
                item: id.into(),
                revision: revision.into(),
            };
            (item, uncut)
        })
        .collect()
}
