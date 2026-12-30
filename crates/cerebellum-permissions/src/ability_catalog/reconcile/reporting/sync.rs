use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use super::{Ledger, Pin, Use};

const MAX_USES: usize = 256;

pub(super) struct Snapshot {
    pub(super) sequence: u64,
    pub(super) unaligned: bool,
    pub(super) locked: BTreeMap<String, String>,
    pub(super) batch: Batch,
}

pub(super) struct Batch {
    pub(super) seen: BTreeSet<Pin>,
    pub(super) users: BTreeSet<String>,
    pub(super) uses: Ledger,
}

impl Batch {
    pub(super) fn split(self) -> Vec<Self> {
        if self.uses.len() <= MAX_USES {
            return vec![self];
        }
        let mut per_package: BTreeMap<_, Ledger> = BTreeMap::new();
        for entry in self.uses {
            per_package
                .entry(entry.pin.clone())
                .or_default()
                .insert(entry);
        }
        let mut batches = Vec::new();
        for pin in self.seen {
            let uses = per_package.remove(&pin).unwrap_or_default();
            let mut other_users = self.users.clone();
            for entry in &uses {
                other_users.remove(&entry.user);
            }
            let uses: Vec<_> = uses.into_iter().collect();
            for group in uses.chunks(MAX_USES) {
                let mut users = std::mem::take(&mut other_users);
                users.extend(group.iter().map(|entry| entry.user.clone()));
                batches.push(Self {
                    seen: [pin.clone()].into(),
                    users,
                    uses: group.iter().cloned().collect(),
                });
            }
            // A package can still have ledger users to clear even with no positive uses.
            if uses.is_empty() {
                batches.push(Self {
                    seen: [pin].into(),
                    users: other_users,
                    uses: Ledger::new(),
                });
            }
        }
        batches
    }

    pub(super) fn params(&self, request_key: &str) -> Value {
        json!({
            "owner": "cerebellum",
            "request_key": request_key,
            "seen": self.seen,
            "users": self.users.iter().map(|id| super::agent(id)).collect::<Vec<_>>(),
            "uses": self.uses.iter().map(Use::wire).collect::<Vec<_>>(),
        })
    }

    pub(super) fn drop_users(&mut self, users: &BTreeSet<String>) -> bool {
        let before = self.users.len();
        self.users.retain(|user| !users.contains(user));
        self.uses.retain(|entry| !users.contains(&entry.user));
        self.users.len() != before
    }

    pub(super) fn drop_packages(&mut self, packages: &BTreeSet<String>) -> bool {
        let before = self.seen.len();
        self.seen.retain(|pin| !packages.contains(&pin.package));
        self.uses
            .retain(|entry| !packages.contains(&entry.pin.package));
        self.seen.len() != before
    }

    pub(super) fn covers(&self, entry: &Use, locked: &BTreeMap<String, String>) -> bool {
        self.users.contains(&entry.user)
            && (self.seen.contains(&entry.pin) || !locked.contains_key(&entry.pin.package))
    }
}
