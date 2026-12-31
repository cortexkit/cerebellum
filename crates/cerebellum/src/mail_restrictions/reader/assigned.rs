use std::sync::{Arc, Mutex};

use super::{spawn_blocking, Instant, Reader, Task};
use crate::{
    ability_grants::mail_limit::{AssignedMail, AssignedRefusal},
    mail_address::source::index::Index,
};

const UNKNOWN: AssignedRefusal = AssignedRefusal::Unknown { retryable: true };

pub(super) type IndexSlot = Arc<Mutex<Option<Arc<Index>>>>;

pub(crate) struct AssignmentUpdates(tokio::sync::watch::Receiver<super::Published>);

impl AssignmentUpdates {
    pub(crate) async fn changed(&mut self) -> bool {
        self.0.changed().await.is_ok()
    }
}

impl Task {
    #[allow(dead_code, reason = "the routing index has no served callers yet")]
    pub(crate) async fn assignment_index(&self, cutoff: Instant) -> Option<Arc<Index>> {
        self.reader.assignment_index(cutoff).await
    }

    pub(crate) fn assignment_updates(&self) -> AssignmentUpdates {
        let mut published = self.reader.inventory.clone();
        published.borrow_and_update();
        AssignmentUpdates(published)
    }
}

impl Reader {
    pub(super) async fn assignment_index(&self, cutoff: Instant) -> Option<Arc<Index>> {
        tokio::time::timeout_at(cutoff, async {
            // A replacement snapshot must not start another set of reads before
            // the prior build has stopped, even if they have different stamps.
            let _builder = self.index_build.lock().await;
            let store = self.store.upgrade()?;
            let mut lease = self.lease.clone();
            let stamp = *lease.borrow_and_update();
            if !stamp.open() || Instant::now() >= cutoff {
                return None;
            }
            // Index discovery follows the limit reader; it must not request
            // another inventory when that reader has not published one yet.
            let mut observed = self.inventory.clone();
            let inventory = loop {
                {
                    let published = observed.borrow_and_update();
                    if published.stamp == stamp {
                        break published.inventory.clone().filter(|i| !i.offline())?;
                    }
                }
                tokio::select! {
                    biased;
                    _ = lease.changed() => return None,
                    changed = observed.changed() => changed.ok()?,
                }
            };
            let slot = {
                let published = self.inventory.borrow();
                if published.stamp != stamp
                    || !published
                        .inventory
                        .as_ref()
                        .is_some_and(|latest| Arc::ptr_eq(latest, &inventory))
                {
                    return None;
                }
                Arc::clone(&published.assignment_index)
            };
            if let Some(index) = slot.lock().ok()?.clone() {
                return Some(index);
            }
            let index = tokio::select! {
                biased;
                _ = lease.changed() => return None,
                index = Index::build(&store, &inventory, (self.lease.clone(), stamp), |owner| async move {
                    let reply = self.live(stamp, &owner, cutoff).await;
                    (owner, reply)
                }) => Arc::new(index),
            };
            if index.complete() {
                *slot.lock().ok()? = Some(Arc::clone(&index));
            }
            Some(index)
        })
        .await
        .ok()
        .flatten()
    }

    pub(super) async fn lookup_assigned(
        &self,
        owner: &str,
        cutoff: Instant,
    ) -> Result<AssignedMail, AssignedRefusal> {
        let store = self.store.upgrade().ok_or(UNKNOWN)?;
        let first = *self.lease.borrow();
        loop {
            let stamp = *self.lease.borrow();
            if !stamp.open() || stamp.hard_end() != first.hard_end() || Instant::now() >= cutoff {
                return Err(UNKNOWN);
            }
            let pair = self.pair(stamp, owner, cutoff).await;
            if *self.lease.borrow() != stamp {
                continue;
            }
            let (inventory, access) = pair.ok_or(UNKNOWN)?;
            let store = store.clone();
            let owner = owner.to_owned();
            let write = self.write.clone();
            let result = spawn_blocking(move || loop {
                if Instant::now() >= cutoff {
                    return Err(UNKNOWN);
                }
                let (proof, repair) = store
                    .mail_file_proof(&owner)
                    .map_err(|_| AssignedRefusal::Unknown { retryable: false })?;
                if repair {
                    write.notify_one();
                }
                if let Some(mail) = store.verify_assigned_mail(
                    &owner,
                    (stamp, &inventory, &access),
                    proof,
                    cutoff,
                )? {
                    return Ok(mail);
                }
            })
            .await
            .map_err(|_| UNKNOWN)?;
            if *self.lease.borrow() == stamp {
                return result;
            }
        }
    }
}
