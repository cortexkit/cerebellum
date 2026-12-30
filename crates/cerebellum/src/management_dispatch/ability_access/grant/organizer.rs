//! The report for a settings save that can't be confirmed.

use serde_json::{json, Value};

use super::Saved;
use crate::ability_grants::settings_save::{SaveSettlement, SavedAccess, Settling};
use crate::organizer_wording::{unconfirmed_withdrawal, SAVE_UNCONFIRMED};

impl From<SavedAccess> for Saved {
    fn from(saved: SavedAccess) -> Self {
        let (rows, changes, settling) = saved.into_parts();
        Self {
            rows,
            changes,
            settling: Some(settling),
        }
    }
}

/// The computer can't say whether changes are on or off.
pub(super) fn unconfirmed_save() -> Value {
    json!({"outcome": "save_unconfirmed", "message": SAVE_UNCONFIRMED})
}

pub(super) async fn settle(settling: Settling) -> Option<Value> {
    match settling.wait().await {
        SaveSettlement::OptInUnknown => Some(unconfirmed_save()),
        SaveSettlement::HandoffUnsettled => Some(unconfirmed_withdrawal()),
        SaveSettlement::Settled => None,
    }
}
