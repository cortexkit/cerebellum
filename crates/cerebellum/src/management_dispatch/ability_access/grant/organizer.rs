//! Settings saves of Calendar, Contacts and Reminders on a computer that can
//! change their items: what is checked before the confirmation, which saves need
//! none, and what the reply to a finished save has to wait for.

use std::collections::{BTreeMap, BTreeSet};

use cerebellum_ability::{Platform, Token};
use serde_json::{json, Value};

use super::{invalid, refusal, Call, GrantParams, Saved};
use crate::ability_changes::store::{
    withdrawals::{unconfirmed_withdrawal, Settlement as Handoffs},
    LoadError, StoreState,
};
use crate::ability_grants::{
    card_picks::OfferedPicks,
    card_text::SAVE_UNCONFIRMED,
    settings_save::{OrganizerItem, SavedAccess, Settling},
    turn_on::{map_picks, AbilityVersion, Settlement},
    AbilityGrants, GrantRow, Picks, StoreError,
};

/// One such ability of a save, as it was before the confirmation.
#[derive(Clone, Copy)]
pub(super) struct Organizer {
    /// The state of the change store, which is one for all abilities.
    pub(super) state: StoreState,
    pub(super) item: OrganizerItem,
}

impl Call<'_> {
    /// Capture whether changes are on and refuse what can't be saved. The
    /// second value holds the picks of a pure withdrawal, which needs neither
    /// live places nor a confirmation. `Err(None)` means the request stopped.
    pub(super) fn organizer(
        &self,
        store: &AbilityGrants,
        version: &AbilityVersion,
        saved: Option<&GrantRow>,
        request: &GrantParams<'_>,
    ) -> Result<Option<(Organizer, Option<Picks>)>, Option<Value>> {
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
        let on = saved.filter(|row| {
            generation.is_some() && super::super::covering(Some(row), version).is_some()
        });
        if on.is_some() && request.changes.is_none() {
            // Not `ability_changed`: a client that doesn't know `changes` would
            // let the person choose again and send the same request.
            return Err(Some(refusal("ability_changes_required")));
        }
        let changes = request.changes == Some(true);
        if changes && matches!(state, StoreState::Unreadable { newer: true }) {
            // A newer build owns the store, so this one can't save an opt-in.
            return Err(Some(refusal("changes_unavailable")));
        }
        let withdrawn = match on {
            Some(row) if row.reach_digest == version.reach_digest => {
                let platform = self.planes.management.abilities.platform;
                withdrawn_picks(row, platform, &request.picks, changes).map_err(|error| {
                    Some(invalid("picks", error.reason().expect("pick refusal")))
                })?
            }
            _ => None,
        };
        let item = OrganizerItem {
            changes,
            pure_withdrawal: withdrawn.is_some(),
            generation,
        };
        Ok(Some((Organizer { state, item }, withdrawn)))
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

/// The requested picks when the save only turns changes off or drops picks of
/// the saved grant. They are checked against that grant alone, by option id.
///
/// `Ok(None)` when the request adds a pick, or changes nothing. A malformed
/// selection is refused as [`map_picks`] refuses it.
fn withdrawn_picks(
    saved: &GrantRow,
    platform: Platform,
    requested: &BTreeMap<String, Vec<String>>,
    keeps_changes: bool,
) -> Result<Option<Picks>, Settlement> {
    for (section, ids) in requested {
        let known = saved
            .reach
            .stores
            .iter()
            .filter_map(|store| Token::parse(store))
            .any(|token| token.info().scope_key == section);
        if !known || ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
            return Err(Settlement::NotOffered);
        }
    }
    if requested.values().all(Vec::is_empty) {
        return Err(Settlement::NoPicks);
    }
    let Some(offer) = OfferedPicks::from_saved(saved, platform) else {
        return Ok(None);
    };
    let added = requested
        .iter()
        .any(|(section, ids)| ids.iter().any(|id| offer.target(section, id).is_none()));
    if added {
        return Ok(None);
    }
    let picks = map_picks(&offer, requested)?;
    let count = |picks: &Picks| picks.stores.values().map(Vec::len).sum::<usize>();
    let drops_picks = count(&picks) < count(&saved.picks);
    Ok((!keeps_changes || drops_picks).then_some(picks))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cerebellum_ability::package::{builtin_manifest, parse_builtin};

    /// A saved Calendar grant and the option ids a live offer gives `ids`.
    fn saved(ids: &[&str]) -> (GrantRow, Vec<String>) {
        let version = AbilityVersion::from_package(
            &parse_builtin(builtin_manifest(Token::Calendar)).unwrap(),
        );
        let row: GrantRow = serde_json::from_value(json!({
            "agent_id": "test-fonso",
            "ability": version.ability,
            "reach": version.reach,
            "picks": {"apps": [], "sites": [], "stores": {(Token::Calendar.as_str()): ids}},
            "reach_digest": version.reach_digest,
            "acts_allowed": false,
            "granted_at_ms": 1,
            "machine_uuid": "test-computer",
        }))
        .unwrap();
        let options = ids
            .iter()
            .map(|id| {
                use sha2::{Digest, Sha256};
                let hash = Sha256::digest(format!("{}\n{id}", Token::Calendar.as_str()));
                format!("s{}", &format!("{hash:x}")[..24])
            })
            .collect();
        (row, options)
    }

    #[test]
    fn only_a_smaller_selection_or_turning_changes_off_is_a_withdrawal() {
        let (row, ids) = saved(&["home", "work"]);
        let check = |section: &str, picked: &[&str], keeps_changes| {
            let picked = picked.iter().map(|id| (*id).to_owned()).collect();
            let requested = [(section.to_owned(), picked)].into();
            withdrawn_picks(&row, Platform::MacOs, &requested, keeps_changes)
                .map(|picks| picks.map(|picks| picks.stores[Token::Calendar.as_str()].clone()))
        };
        let (home, work) = (ids[0].as_str(), ids[1].as_str());
        let places = |ids: &[&str]| Ok(Some(ids.iter().map(|id| (*id).to_owned()).collect()));

        // Order doesn't matter: the picks are the same set.
        assert_eq!(
            check("calendar", &[work, home], false),
            places(&["work", "home"])
        );
        assert_eq!(check("calendar", &[work, home], true), Ok(None));
        assert_eq!(check("calendar", &[work], true), places(&["work"]));
        assert_eq!(check("calendar", &[work], false), places(&["work"]));
        // A swap adds a pick, however few are left.
        for keeps_changes in [false, true] {
            assert_eq!(check("calendar", &["other"], keeps_changes), Ok(None));
            assert_eq!(check("calendar", &[home, "other"], keeps_changes), Ok(None));
            for (section, picked, refused) in [
                ("reminders", &[home][..], Settlement::NotOffered),
                ("calendar", &[home, home], Settlement::NotOffered),
                ("calendar", &[], Settlement::NoPicks),
            ] {
                assert_eq!(check(section, picked, keeps_changes), Err(refused));
            }
        }
    }
}
