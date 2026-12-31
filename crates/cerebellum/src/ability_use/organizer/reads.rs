//! Notes what a Fonso has read, so that it can change those items.

use std::sync::Arc;

use serde_json::Value;

use crate::{
    ability::call::AbilityCall,
    ability_grants::{
        organizer::{ReadItem, ReadScope},
        AbilityGrants, GrantRow,
    },
    ability_helper::change_turn::ApplyOutcome,
};
use cerebellum_ability::Token;

/// A read or an `apply` that is about to be sent under a live opt-in. Its
/// reply is recorded only if that opt-in is still live when it arrives. The
/// call answers the same either way.
#[derive(Clone)]
pub(crate) struct Reads {
    grants: Arc<AbilityGrants>,
    terminal: Arc<dyn AbilityCall>,
    grant: (String, String),
    ability: Token,
    scope: ReadScope,
}

impl Reads {
    /// Call before sending. `None` while changes are off, for an ability that
    /// has no changes and for a stopped call.
    pub(crate) fn begin(
        grants: &Arc<AbilityGrants>,
        terminal: &Arc<dyn AbilityCall>,
        grant: &GrantRow,
    ) -> Option<Self> {
        let ability = super::organizer_token(&grant.ability)?;
        let scope = grants.capture_read_scope(grant, || !terminal.stopped())?;
        Some(Self::under(grants, terminal, grant, ability, scope))
    }

    pub(super) fn under(
        grants: &Arc<AbilityGrants>,
        terminal: &Arc<dyn AbilityCall>,
        grant: &GrantRow,
        ability: Token,
        scope: ReadScope,
    ) -> Self {
        Self {
            grants: Arc::clone(grants),
            terminal: Arc::clone(terminal),
            grant: (grant.agent_id.clone(), grant.ability.clone()),
            ability,
            scope,
        }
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
    pub(crate) fn record_saved(&self, place: &str, outcome: &ApplyOutcome) {
        let (id, revision) = match outcome {
            ApplyOutcome::Done {
                id,
                revision: Some(revision),
                ..
            } => (id, revision),
            #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
            ApplyOutcome::NotesAppended { id, revision, .. } => (id, revision),
            _ => return,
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
        let (agent, ability) = &self.grant;
        self.grants
            .record_reads(&self.scope, agent, ability, items, || {
                !self.terminal.stopped()
            });
    }
}

/// One entry for each place the item was returned in, with whether the item
/// came back uncut.
fn returned(ability: Token, item: &Value) -> Vec<(ReadItem, bool)> {
    let (Some(id), Some(revision)) = (item["id"].as_str(), item["revision"].as_str()) else {
        return Vec::new();
    };
    let places = match ability {
        Token::Calendar => std::slice::from_ref(&item["calendar"]),
        Token::Reminders => std::slice::from_ref(&item["list"]),
        Token::Contacts => item["groups"].as_array().map_or(&[][..], Vec::as_slice),
        #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
        Token::Notes => std::slice::from_ref(&item["folder"]),
        _ => return Vec::new(),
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
