//! An index routes to a Fonso; it never authorizes an assigned read.

use std::{
    collections::{btree_map::Entry, BTreeMap, BTreeSet},
    future::Future,
    sync::{Arc, Weak},
};

use futures_util::{stream, StreamExt};

use crate::ability_grants::{
    mail_limit::{replies::Inventory, CheckedAccess, WatchStamp},
    AbilityGrants,
};

const MAX_READS: usize = 4;

pub(crate) struct Index {
    store: Weak<AbilityGrants>,
    inventory: Weak<Inventory>,
    stamp: WatchStamp,
    routes: BTreeMap<String, String>,
    complete: bool,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Lookup<'a> {
    Owner(&'a str),
    NotCurrent,
    Unknown,
}

impl Index {
    pub(crate) async fn build<F>(
        store: &Arc<AbilityGrants>,
        inventory: &Arc<Inventory>,
        stamp: WatchStamp,
        live: impl FnMut(String) -> F,
    ) -> Self
    where
        F: Future<Output = (String, Option<CheckedAccess>)>,
    {
        let owners: Vec<_> = inventory.limited_owners().map(str::to_owned).collect();
        let mut reads = stream::iter(owners).map(live).buffer_unordered(MAX_READS);
        let mut routes = BTreeMap::new();
        let mut ambiguous = BTreeSet::new();
        let mut complete = true;
        while let Some((owner, answer)) = reads.next().await {
            let Some(ids) = answer.and_then(|access| access.assignment_ids(inventory)) else {
                complete = false;
                continue;
            };
            for id in ids {
                if ambiguous.contains(&id) {
                    continue;
                }
                match routes.entry(id) {
                    Entry::Vacant(slot) => {
                        slot.insert(owner.clone());
                    }
                    Entry::Occupied(slot) => {
                        // A conflicted id cannot route to whichever reply won the race.
                        ambiguous.insert(slot.remove_entry().0);
                        complete = false;
                    }
                }
            }
        }
        Self {
            store: Arc::downgrade(store),
            inventory: Arc::downgrade(inventory),
            stamp,
            routes,
            complete,
        }
    }

    pub(crate) fn lookup(&self, assignment: &str) -> Lookup<'_> {
        if !self.current() {
            Lookup::Unknown
        } else if let Some(owner) = self.routes.get(assignment) {
            Lookup::Owner(owner)
        } else if self.complete {
            Lookup::NotCurrent
        } else {
            Lookup::Unknown
        }
    }

    pub(crate) fn complete(&self) -> bool {
        self.complete && self.current()
    }

    fn current(&self) -> bool {
        self.store
            .upgrade()
            .zip(self.inventory.upgrade())
            .is_some_and(|(store, inventory)| store.mail_inventory_current(self.stamp, &inventory))
    }
}
