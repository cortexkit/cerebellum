//! An index routes to a Fonso; it never authorizes an assigned read.

use std::{
    collections::{btree_map::Entry, BTreeMap, BTreeSet},
    future::Future,
    sync::{Arc, Weak},
};

use futures_util::{stream, StreamExt};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::ability_grants::{
    mail_limit::{replies::Inventory, CheckedAccess, WatchStamp},
    AbilityGrants,
};

const MAX_READS: usize = 4;

pub(crate) struct Index {
    store: Weak<AbilityGrants>,
    inventory: Weak<Inventory>,
    lease: watch::Receiver<WatchStamp>,
    stamp: WatchStamp,
    routes: BTreeMap<String, Route>,
    complete: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Route {
    pub(super) owner: String,
    pub(super) revision: u64,
    pub(super) address: [u8; 32],
    pub(super) active: bool,
    pub(super) here: bool,
    pub(super) elsewhere: bool,
}

#[derive(Debug, Eq, PartialEq)]
#[cfg(test)]
pub(crate) enum Lookup<'a> {
    Owner(&'a str),
    NotCurrent,
    Unknown,
}

impl Index {
    pub(crate) async fn build<F>(
        store: &Arc<AbilityGrants>,
        inventory: &Arc<Inventory>,
        (lease, stamp): (watch::Receiver<WatchStamp>, WatchStamp),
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
            let Some(rows) = answer.and_then(|access| access.assignment_routes(inventory)) else {
                complete = false;
                continue;
            };
            for row in rows {
                if ambiguous.contains(&row.id) {
                    continue;
                }
                match routes.entry(row.id) {
                    Entry::Vacant(slot) => {
                        slot.insert(Route {
                            owner: owner.clone(),
                            revision: row.revision,
                            address: Sha256::digest(row.address_id).into(),
                            active: row.active,
                            here: row.here,
                            elsewhere: row.elsewhere,
                        });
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
            lease,
            stamp,
            routes,
            complete,
        }
    }

    #[cfg(test)]
    pub(crate) fn lookup(&self, assignment: &str) -> Lookup<'_> {
        if !self.current() {
            Lookup::Unknown
        } else if let Some(route) = self.routes.get(assignment) {
            Lookup::Owner(&route.owner)
        } else if self.complete {
            Lookup::NotCurrent
        } else {
            Lookup::Unknown
        }
    }

    pub(crate) fn complete(&self) -> bool {
        self.complete && self.current()
    }

    pub(super) fn routes(&self) -> Option<(&BTreeMap<String, Route>, bool)> {
        self.current().then_some((&self.routes, self.complete))
    }

    pub(super) fn route(&self, id: &str, revision: u64) -> Result<Route, super::task::NotChecked> {
        use super::task::{
            NotChecked::{NotCurrent, Unavailable},
            State,
        };
        let unknown = Unavailable(State::Unknown);
        let (routes, complete) = self.routes().ok_or(unknown)?;
        match routes.get(id) {
            Some(route) if route.revision == revision => Ok(route.clone()),
            Some(_) => Err(NotCurrent),
            None if complete => Err(NotCurrent),
            None => Err(unknown),
        }
    }

    /// Doesn't ask for the store's lock: "busy" must not look like "outdated",
    /// or a check would stop until the registry's next change.
    pub(super) fn current(&self) -> bool {
        self.store.strong_count() > 0
            && self.stamp.open()
            && self.inventory.upgrade().is_some_and(|held| held.held())
            && *self.lease.borrow() == self.stamp
    }
}
