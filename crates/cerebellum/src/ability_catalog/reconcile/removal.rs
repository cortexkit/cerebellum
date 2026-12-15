use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Duration,
};

use super::{
    generation::GenerationRead,
    records::{AppliedSnapshot, InstalledPackage},
};

pub(in crate::ability_catalog) const LEGACY_REMOVAL_GRACE: Duration = Duration::from_secs(30);
pub(super) static UNACKED_REMOVALS: AtomicU64 = AtomicU64::new(0);

pub(super) type DeferredRemovals = BTreeMap<String, InstalledPackage>;

#[derive(Default)]
pub(super) struct LegacyOmissions {
    revision: u64,
    first_seen: BTreeMap<String, Omission>,
}

struct Omission {
    incarnation: String,
    generation_id: String,
}

impl LegacyOmissions {
    pub(super) fn defer(
        &mut self,
        read: &GenerationRead,
        applied: &AppliedSnapshot,
        reset: bool,
        in_grace: bool,
    ) -> DeferredRemovals {
        let active = read.active.as_ref();
        let required = active.and_then(|target| target.requires_cerebellum());
        if reset || required.is_some() || active.is_none() {
            *self = Self::default();
        }
        if required == Some(true) || (required.is_none() && !in_grace) {
            return DeferredRemovals::new();
        }

        let pruning_locked = reset || (active.is_none() && read.ready().is_none());
        let locked = pruning_locked.then(|| read.locked_incarnations());
        let mut deferred = DeferredRemovals::new();
        let mut first_seen = BTreeMap::new();
        for (name, entry) in &applied.packages {
            let omitted =
                active.is_some_and(|target| !target.includes_incarnation(name, &entry.incarnation));
            let pruned = locked
                .as_ref()
                .is_some_and(|locked| locked.get(name) != Some(&entry.incarnation));
            if !omitted && !pruned {
                continue;
            }
            if let Some(target) =
                active.filter(|_| omitted && required.is_none() && read.revision >= self.revision)
            {
                // Confirm the same incarnation's omission, not just a changed registry revision.
                // Keep the first ID so another read of the confirming generation can retry a failed commit.
                if let Some(first) = self
                    .first_seen
                    .remove(name)
                    .filter(|first| first.incarnation == entry.incarnation)
                {
                    let confirmed = first.generation_id != target.id;
                    first_seen.insert(name.clone(), first);
                    if confirmed {
                        continue;
                    }
                } else {
                    first_seen.insert(
                        name.clone(),
                        Omission {
                            incarnation: entry.incarnation.clone(),
                            generation_id: target.id.clone(),
                        },
                    );
                }
            }
            deferred.insert(name.clone(), entry.clone());
        }
        if required.is_none() && active.is_some() && read.revision >= self.revision {
            self.revision = read.revision;
            self.first_seen = first_seen;
        }
        UNACKED_REMOVALS.fetch_add(deferred.len() as u64, Relaxed);
        deferred
    }
}
