use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU64,
};

use tokio::{task::JoinSet, time::timeout_at};

use crate::{
    ability_catalog::route::PreparedAck,
    ability_grants::mail_limit::{disk::Proof, AckCheck, ConfirmationWork},
};

use super::*;

struct Attempt {
    work: ConfirmationWork,
    retry: Option<Instant>,
}

pub(super) enum Outcome {
    Retry,
    Waiting,
    Checked(Option<ConfirmationWork>),
}

struct Pair {
    stamp: WatchStamp,
    inventory: Arc<Inventory>,
    access: CheckedAccess,
}

type Prepared = (Arc<Pair>, PreparedAck, NonZeroU64, Option<Proof>);

impl Pair {
    fn evidence(&self) -> Evidence<'_> {
        Evidence {
            stamp: self.stamp,
            inventory: &self.inventory,
            access: &self.access,
        }
    }
}

impl Reader {
    pub(super) async fn retry_owners(self: &Arc<Self>) {
        let mut attempts = JoinSet::new();
        let mut active = BTreeSet::new();
        let mut previous = BTreeMap::<String, Attempt>::new();
        let mut lease = self.lease.clone();
        loop {
            let stamp = *lease.borrow_and_update();
            let available = {
                let published = self.inventory.borrow();
                stamp.open && published.stamp == stamp && published.inventory.is_some()
            };
            let mut next_retry = None;
            if available {
                let Some(store) = self.store.upgrade() else {
                    return;
                };
                let Ok(owners) = spawn_blocking(move || store.mail_registry_owners()).await else {
                    return;
                };
                for (owner, work) in owners {
                    if active.contains(&owner) {
                        continue;
                    }
                    if let Some(last) = previous.get(&owner).filter(|last| {
                        if last.retry.is_some() {
                            // Saving the row in a failed try is not a reason to bypass backoff.
                            work.same_registry_evidence(&last.work)
                        } else {
                            last.work == work
                        }
                    }) {
                        let Some(at) = last.retry else { continue };
                        if at > Instant::now() {
                            next_retry = Some(next_retry.map_or(at, |next: Instant| next.min(at)));
                            continue;
                        }
                    }
                    active.insert(owner.clone());
                    let reader = Arc::clone(self);
                    attempts.spawn(async move {
                        let outcome = reader
                            .confirm_owner(stamp, &owner, Instant::now() + CHECK_READ_BUDGET)
                            .await;
                        (owner, work, outcome)
                    });
                }
            }
            tokio::select! {
                change = lease.changed() => if change.is_err() { return },
                () = self.confirm.notified() => {},
                () = wait_for_retry(next_retry) => {},
                result = attempts.join_next(), if !attempts.is_empty() => {
                    let Some(Ok((owner, mut work, outcome))) = result else { return };
                    active.remove(&owner);
                    let mut retry = None;
                    match outcome {
                        Outcome::Retry => retry = Some(Instant::now() + RETRY_DELAY),
                        Outcome::Checked(Some(current)) => work = current,
                        Outcome::Checked(None) | Outcome::Waiting => {},
                    }
                    previous.insert(owner, Attempt { work, retry });
                    #[cfg(test)]
                    self.attempts_done.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    pub(super) async fn confirm_owner(
        &self,
        stamp: WatchStamp,
        owner: &str,
        cutoff: Instant,
    ) -> Outcome {
        let mut lease = self.lease.clone();
        if !stamp.open || *lease.borrow_and_update() != stamp {
            return Outcome::Retry;
        }
        let result = tokio::select! {
            biased;
            _ = lease.changed() => return Outcome::Retry,
            result = timeout_at(cutoff, self.prepare_confirmation(stamp, owner, cutoff)) => result,
        };
        let (pair, mut route, revision, proof) = match result {
            Ok(Ok(prepared)) => prepared,
            Ok(Err(outcome)) => return outcome,
            Err(_) => return Outcome::Retry,
        };
        let Some(store) = self.store.upgrade() else {
            return Outcome::Retry;
        };
        let handoff = route.handoff();
        let owner = owner.to_owned();
        let (pair, sent) = match spawn_blocking({
            let store = Arc::clone(&store);
            let owner = owner.clone();
            move || {
                let sent = store.handoff_mail_ack(
                    &owner,
                    &pair.evidence(),
                    revision,
                    proof,
                    cutoff,
                    handoff,
                );
                (pair, sent)
            }
        })
        .await
        {
            Ok((pair, Some(sent))) => (pair, sent),
            _ => return Outcome::Retry,
        };
        // After the transfer the writer owns the frame, including a partial write.
        // Its absolute deadline closes the route before this owner can try again.
        if !route
            .reply()
            .await
            .is_ok_and(|reply| wire::acknowledged(&reply, revision))
        {
            return Outcome::Retry;
        }
        spawn_blocking(move || {
            store
                .settle_mail_ack(&owner, sent, &pair.evidence(), cutoff)
                .map_or(Outcome::Retry, Outcome::Checked)
        })
        .await
        .unwrap_or(Outcome::Retry)
    }

    async fn prepare_confirmation(
        &self,
        stamp: WatchStamp,
        owner: &str,
        cutoff: Instant,
    ) -> Result<Prepared, Outcome> {
        let (inventory, access) = self
            .pair(stamp, owner, cutoff)
            .await
            .ok_or(Outcome::Retry)?;
        let pair = Arc::new(Pair {
            stamp,
            inventory,
            access,
        });
        let Some(store) = self.store.upgrade() else {
            return Err(Outcome::Retry);
        };
        let mut writes = self.writes_done.subscribe();
        let mut tried_write = false;
        loop {
            let (proof, status) = spawn_blocking({
                let pair = Arc::clone(&pair);
                let store = Arc::clone(&store);
                let owner = owner.to_owned();
                move || {
                    let (proof, _) = store.mail_file_proof(&owner).ok()?;
                    let evidence = pair.evidence();
                    if !tried_write {
                        store.prepare_mail_lift(&owner, &evidence, cutoff);
                    }
                    let status = store.check_mail_confirmation(&owner, &evidence);
                    Some((proof, status))
                }
            })
            .await
            .ok()
            .flatten()
            .ok_or(Outcome::Retry)?;
            match status {
                AckCheck::Retry => return Err(Outcome::Retry),
                AckCheck::Wait => return Err(Outcome::Waiting),
                AckCheck::Done(completed) => return Err(Outcome::Checked(Some(completed))),
                AckCheck::Write if !tried_write => {
                    tried_write = true;
                    self.write.notify_one();
                    writes.changed().await.map_err(|_| Outcome::Retry)?;
                }
                AckCheck::Write => return Err(Outcome::Retry),
                AckCheck::Send(revision) => {
                    let route = self
                        .route
                        .open_mail_ack(owner, revision, cutoff)
                        .await
                        .map_err(|_| Outcome::Retry)?;
                    return Ok((pair, route, revision, proof));
                }
            }
        }
    }
}
