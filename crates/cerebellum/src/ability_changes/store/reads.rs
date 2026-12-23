//! What each Fonso has read of its calendars, lists and contacts while it
//! could make changes.
//!
//! A Fonso may change an existing item only if it has read exactly that
//! revision of it in that place. The record is kept in memory only and belongs
//! to one opt-in: nothing is recorded while changes are off, and a withdrawal
//! forgets it. It is kept per Fonso, not per call or conversation, so what a
//! worker reads for a Fonso counts for that Fonso.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use cerebellum_ability::changes::target::{AuthorizedRead, Caller, GrantGeneration, KnownBool};

use super::{mutations::grant_pair, LockedStore};
use crate::{ability_changes::image::StoredAbility, ability_grants::GrantRow};

const MAX_ITEMS: usize = 2_000;

/// The opt-in a read or an `apply` was sent under. Capture it before sending.
#[derive(Clone, Eq, Hash, PartialEq)]
pub(crate) struct ReadScope {
    computer: String,
    agent_id: String,
    ability: StoredAbility,
    generation: u64,
}

/// One item as it was returned, in one of the places that contain it.
#[derive(Eq, Hash, PartialEq)]
pub(crate) struct ReadItem {
    pub(crate) place: String,
    pub(crate) item: String,
    pub(crate) revision: String,
}

/// The records of every Fonso and ability.
#[derive(Default)]
pub(super) struct Records(HashMap<ReadScope, Items>);

impl Records {
    pub(super) fn forget(&mut self, pairs: &[(&str, StoredAbility)]) {
        self.0
            .retain(|scope, _| !pairs.contains(&(scope.agent_id.as_str(), scope.ability)));
    }

    pub(super) fn forget_all(&mut self) {
        self.0.clear();
    }
}

#[derive(Default)]
struct Items {
    known: HashMap<Arc<ReadItem>, Known>,
    /// The same items by the turn in which each was last returned.
    by_age: BTreeMap<u64, Arc<ReadItem>>,
    next_turn: u64,
}

#[derive(Clone, Copy)]
struct Known {
    turn: u64,
    /// No part of the item was cut from a reply.
    uncut: bool,
}

impl Items {
    fn add(&mut self, item: ReadItem, uncut: bool) {
        let item = Arc::new(item);
        let turn = self.next_turn;
        self.next_turn += 1;
        let earlier = self.known.remove(&item);
        if let Some(earlier) = earlier {
            self.by_age.remove(&earlier.turn);
        }
        // The revision is the same, so an earlier uncut reply still shows
        // everything that a later, cut one leaves out.
        let uncut = uncut || earlier.is_some_and(|earlier| earlier.uncut);
        self.known.insert(item.clone(), Known { turn, uncut });
        self.by_age.insert(turn, item);
        while self.by_age.len() > MAX_ITEMS {
            let Some((_, oldest)) = self.by_age.pop_first() else {
                break;
            };
            self.known.remove(&oldest);
        }
    }
}

impl<Live: Fn() -> bool> LockedStore<'_, Live> {
    /// The scope for what is sent under this live grant row. `None` when
    /// changes are off or the store can't say.
    pub(crate) fn read_scope(&self, grant: &GrantRow) -> Option<ReadScope> {
        let GrantGeneration(generation) = self.live_opt_in(grant).ok()??;
        let (agent_id, ability) = grant_pair(grant).ok()?;
        Some(ReadScope {
            computer: grant.machine_uuid.clone()?,
            agent_id: agent_id.into(),
            ability,
            generation,
        })
    }

    /// Record what a reply returned, with whether each item came back uncut.
    /// Nothing is recorded if the opt-in the request was sent under is no
    /// longer live. `grant` is the row now in the grant store.
    pub(crate) fn record_reads(
        &self,
        scope: &ReadScope,
        grant: Option<&GrantRow>,
        items: Vec<(ReadItem, bool)>,
    ) {
        let live = grant.and_then(|grant| self.read_scope(grant));
        if items.is_empty() || live.as_ref() != Some(scope) {
            return;
        }
        let mut reads = self.registry.reads();
        let known = reads.0.entry(scope.clone()).or_default();
        for (item, uncut) in items {
            known.add(item, uncut);
        }
    }

    /// Forget what was read under this grant, but leave its opt-in alone.
    #[cfg(test)]
    pub(crate) fn forget_reads_for_test(&self, grant: &GrantRow) {
        self.registry.reads().forget(&[grant_pair(grant).unwrap()]);
    }

    /// The recorded read of exactly this revision of the item in this place.
    pub(crate) fn authorized_read(
        &self,
        scope: &ReadScope,
        item: ReadItem,
    ) -> Option<AuthorizedRead> {
        let known = *self.registry.reads().0.get(scope)?.known.get(&item)?;
        Some(AuthorizedRead {
            caller: Caller {
                computer: scope.computer.clone(),
                fonso: scope.agent_id.clone(),
            },
            ability: scope.ability.into(),
            generation: GrantGeneration(scope.generation),
            place: item.place,
            item: item.item,
            revision: item.revision,
            untruncated: if known.uncut {
                KnownBool::Yes
            } else {
                KnownBool::No
            },
        })
    }
}

#[cfg(test)]
mod tests;
