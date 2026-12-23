//! Settings saves of Calendar, Contacts and Reminders on a computer that can
//! change their items: what is checked before the confirmation, and what the
//! reply to a finished save has to wait for.

use serde_json::{json, Value};

use super::{refusal, Call, GrantParams, Saved};
use crate::ability_changes::store::{
    withdrawals::{unconfirmed_withdrawal, Settlement as Handoffs},
    LoadError, StoreState,
};
use crate::ability_grants::{
    settings_save::{OrganizerItem, SavedAccess, Settling},
    turn_on::AbilityVersion,
    AbilityGrants, GrantRow, StoreError,
};
use crate::organizer_wording::SAVE_UNCONFIRMED;

/// One such ability of a save, as it was before the confirmation.
#[derive(Clone, Copy)]
pub(super) struct Organizer {
    /// The state of the change store, which is one for all abilities.
    pub(super) state: StoreState,
    pub(super) item: OrganizerItem,
}

impl Organizer {
    /// Whether the save leaves changes as they are or turns them off, for this
    /// Fonso alone. An unreadable store has to be emptied, which turns off the
    /// changes of every Fonso, so the person is told first.
    pub(super) fn gives_nothing(&self) -> bool {
        let turns_changes_on = self.item.changes && self.item.generation.is_none();
        !turns_changes_on && !self.state.needs_emptying()
    }
}

impl Call<'_> {
    /// Capture whether changes are on and refuse what can't be saved.
    /// `Err(None)` means the request stopped.
    pub(super) fn organizer(
        &self,
        store: &AbilityGrants,
        version: &AbilityVersion,
        saved: Option<&GrantRow>,
        request: &GrantParams<'_>,
    ) -> Result<Option<Organizer>, Option<Value>> {
        let (state, generation) = match store
            .capture_changes(&version.ability, saved, || self.live())
        {
            Ok(Some(captured)) => captured,
            Ok(None) => return Ok(None),
            Err(LoadError::Stopped) => return Err(None),
            Err(LoadError::Unavailable) => return Err(Some(refusal(StoreError::Poisoned.code()))),
        };
        // A grant that no longer covers the ability allows nothing, and the
        // list shows its changes as off.
        let on = generation.is_some() && super::super::covering(saved, version).is_some();
        if on && request.changes.is_none() {
            // Not `ability_changed`: a client that doesn't know `changes` would
            // let the person choose again and send the same request.
            return Err(Some(refusal("ability_changes_required")));
        }
        let changes = request.changes == Some(true);
        if changes && matches!(state, StoreState::Unreadable { newer: true }) {
            // A newer build owns the store, so this one can't save an opt-in.
            return Err(Some(refusal("changes_unavailable")));
        }
        let item = OrganizerItem {
            changes,
            generation,
        };
        Ok(Some(Organizer { state, item }))
    }
}

impl From<SavedAccess> for Saved {
    fn from(saved: SavedAccess) -> Self {
        Self {
            rows: saved.rows,
            changes: saved.changes,
            settling: Some(saved.settling),
        }
    }
}

/// The reply to a save that can't say whether changes are on or off.
pub(super) fn unconfirmed_save() -> Value {
    json!({"outcome": "save_unconfirmed", "message": SAVE_UNCONFIRMED})
}

/// Wait for what the save left open. Returns the reply to a save that is
/// written but can't be confirmed.
pub(super) async fn settle(settling: Settling) -> Option<Value> {
    match settling {
        Settling::OptInUnknown => Some(unconfirmed_save()),
        Settling::Handoffs(drain) => {
            (drain.wait().await == Handoffs::Unsettled).then(unconfirmed_withdrawal)
        }
    }
}

/// The store state the person was told about. Every item of a batch captured it
/// at its own check. `None` when it changed in between, because the text then
/// describes no single state.
pub(super) fn confirmed_state(
    organizers: impl DoubleEndedIterator<Item = Organizer> + Clone,
) -> Option<StoreState> {
    let last = organizers.clone().next_back()?.state;
    organizers
        .map(|organizer| organizer.state)
        .all(|state| state.matches_confirmation(last))
        .then_some(last)
}
