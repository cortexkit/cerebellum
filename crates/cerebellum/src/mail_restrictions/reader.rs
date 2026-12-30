use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Weak,
};

use tokio::{
    sync::{watch, Notify},
    task::{spawn_blocking, JoinSet},
    time::{sleep, timeout_at, Instant},
};

use crate::{
    ability_catalog::{
        marker_watch::{Triggers, RETRY_DELAY},
        reader::CHECK_READ_BUDGET,
        route::CatalogOpener,
    },
    ability_grants::{
        mail_limit::{CheckedAccess, Evidence, FreshAnswer, FreshAnswers, Permit, WatchStamp},
        AbilityGrants, GuardRefusal,
    },
    module_runtime::shared_bus::SharedBus,
};

use super::{
    watch::Update,
    wire::{self, Inventory},
};

#[cfg(test)]
mod tests;

#[derive(Clone, Default)]
struct Published {
    attempt: u64,
    stamp: WatchStamp,
    inventory: Option<Arc<Inventory>>,
}

struct Reader {
    store: Weak<AbilityGrants>,
    route: Arc<dyn CatalogOpener>,
    lease: watch::Receiver<WatchStamp>,
    inventory: watch::Receiver<Published>,
    refresh: Notify,
    wanted: AtomicU64,
    write: Arc<Notify>,
    order: AtomicU64,
    limit: Option<usize>,
}

struct Lease(watch::Sender<WatchStamp>);

impl Lease {
    fn update(&self, event: Update) {
        self.0.send_modify(|stamp| {
            stamp.observation = stamp
                .observation
                .checked_add(1)
                .expect("Mail observation epoch exhausted");
            match event {
                Update::Opened => stamp.open = true,
                Update::Closed => {
                    stamp.open = false;
                    stamp.hard_end = stamp
                        .hard_end
                        .checked_add(1)
                        .expect("Mail watch epoch exhausted");
                }
                _ => {}
            }
            if matches!(event, Update::Closed | Update::Reset) {
                stamp.connection = stamp
                    .connection
                    .checked_add(1)
                    .expect("Mail connection epoch exhausted");
            }
        });
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.update(Update::Closed);
    }
}

/// Own the watch, inventory task and local retries for the service connection.
/// Startup supplies the identity attested by that connection, not grant hardware.
#[allow(dead_code, reason = "the module startup will run the Mail reader")]
pub(crate) async fn run(
    store: Arc<AbilityGrants>,
    bus: &SharedBus,
    triggers: Option<&Triggers>,
    route: Arc<dyn CatalogOpener>,
    machine_id: Option<&str>,
) {
    let Some((reader, lease, inventory)) = Reader::attach(&store, route, machine_id, None) else {
        return;
    };
    tokio::join!(
        async move { super::watch::run(bus, triggers, |event| lease.update(event)).await },
        reader.drive_inventory(inventory),
        reader.drive_writer(),
        reader.retry_owners(),
    );
}

impl Reader {
    fn attach(
        store: &Arc<AbilityGrants>,
        route: Arc<dyn CatalogOpener>,
        machine_id: Option<&str>,
        limit: Option<usize>,
    ) -> Option<(Arc<Self>, Lease, watch::Sender<Published>)> {
        let (lease, events) = watch::channel(WatchStamp::default());
        let (published, inventory) = watch::channel(Published::default());
        let reader = Arc::new(Self {
            store: Arc::downgrade(store),
            route,
            lease: events.clone(),
            inventory,
            refresh: Notify::new(),
            wanted: AtomicU64::new(0),
            write: Arc::new(Notify::new()),
            order: AtomicU64::new(0),
            limit,
        });
        if !store
            .install_mail_reader(Arc::clone(&reader), events, machine_id)
            .ok()?
        {
            return None;
        }
        Some((reader, Lease(lease), published))
    }

    async fn get_inventory(
        &self,
        stamp: WatchStamp,
        after: Option<&Arc<Inventory>>,
    ) -> Option<Arc<Inventory>> {
        let mut published = self.inventory.clone();
        let mut lease = self.lease.clone();
        if *lease.borrow_and_update() != stamp {
            return None;
        }
        let seen = published.borrow_and_update().clone();
        if seen.stamp == stamp {
            if let Some(inventory) = seen
                .inventory
                .filter(|i| after.is_none_or(|old| !Arc::ptr_eq(i, old)))
            {
                return Some(inventory);
            }
        }
        let wanted = seen
            .attempt
            .checked_add(1)
            .expect("Mail inventory attempts exhausted");
        self.wanted.fetch_max(wanted, Ordering::Relaxed);
        self.refresh.notify_one();
        loop {
            tokio::select! {
                biased;
                _ = lease.changed() => return None,
                result = published.changed() => result.ok()?,
            }
            let current = published.borrow_and_update().clone();
            if current.stamp == stamp && current.attempt >= wanted {
                return current.inventory;
            }
        }
    }

    async fn drive_inventory(&self, published: watch::Sender<Published>) {
        let mut lease = self.lease.clone();
        let mut last = Published::default();
        let mut retry_at = Instant::now();
        loop {
            let stamp = *lease.borrow_and_update();
            let changed = stamp != last.stamp;
            if changed {
                let Some(store) = self.store.upgrade() else {
                    return;
                };
                if !matches!(
                    spawn_blocking(move || store.update_mail_watch()).await,
                    Ok(Ok(()))
                ) {
                    return;
                }
            }
            let requested = self.wanted.load(Ordering::Relaxed) > last.attempt;
            if stamp.open
                && (changed || requested || last.inventory.is_none() && Instant::now() >= retry_at)
            {
                let Some(store) = self.store.upgrade() else {
                    return;
                };
                // Load the durable decisions before reading inventory rows.
                let initialized = spawn_blocking(move || store.check_mail_files()).await;
                if *lease.borrow() != stamp {
                    continue;
                }
                let result = if matches!(initialized, Ok(Ok(()))) {
                    tokio::select! {
                        biased;
                        _ = lease.changed() => continue,
                        result = wire::read_inventory(&*self.route, Instant::now() + CHECK_READ_BUDGET, self.limit) => result,
                    }
                } else {
                    None
                };
                let Some(store) = self.store.upgrade() else {
                    return;
                };
                let inventory = result.map(Arc::new);
                let checked = inventory.clone();
                if !matches!(
                    spawn_blocking(move || store.publish_mail_inventory(stamp, checked)).await,
                    Ok(true)
                ) {
                    if *lease.borrow() == stamp {
                        return;
                    }
                    continue;
                }
                last = Published {
                    attempt: last
                        .attempt
                        .checked_add(1)
                        .expect("Mail inventory attempts exhausted"),
                    stamp,
                    inventory,
                };
                published.send_replace(last.clone());
                self.write.notify_one();
                retry_at = Instant::now() + RETRY_DELAY;
                continue;
            }
            if changed {
                last.stamp = stamp;
                last.inventory = None;
                published.send_replace(last.clone());
            }
            tokio::select! {
                result = lease.changed() => if result.is_err() { return },
                () = self.refresh.notified() => {},
                () = tokio::time::sleep_until(retry_at), if stamp.open && last.inventory.is_none() => {},
            }
        }
    }

    async fn drive_writer(&self) {
        loop {
            let Some(store) = self.store.upgrade() else {
                return;
            };
            let _ = spawn_blocking(move || store.write_mail_registry_state()).await;
            tokio::select! {
                () = self.write.notified() => {},
                () = sleep(RETRY_DELAY) => {},
            }
        }
    }

    async fn retry_owners(self: &Arc<Self>) {
        let mut attempts = JoinSet::new();
        let mut active = std::collections::BTreeSet::new();
        let mut ticks = tokio::time::interval(RETRY_DELAY);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                result = attempts.join_next(), if !attempts.is_empty() => {
                    if let Some(Ok(owner)) = result { active.remove(&owner); }
                }
                _ = ticks.tick() => {
                    if self.inventory.borrow().inventory.is_none() || !self.lease.borrow().open { continue; }
                    let Some(store) = self.store.upgrade() else { return };
                    let Ok(owners) = spawn_blocking(move || store.mail_registry_owners()).await else { return };
                    for owner in owners {
                        if !active.insert(owner.clone()) { continue; }
                        let reader = Arc::clone(self);
                        attempts.spawn(async move {
                            let cutoff = Instant::now() + CHECK_READ_BUDGET;
                            let _ = timeout_at(cutoff, reader.lookup(&owner, cutoff)).await;
                            owner
                        });
                    }
                }
            }
        }
    }
}

impl Reader {
    fn next_order(&self) -> u64 {
        self.order
            .fetch_add(1, Ordering::Relaxed)
            .checked_add(1)
            .expect("Mail read order exhausted")
    }

    async fn live(&self, stamp: WatchStamp, owner: &str, cutoff: Instant) -> Option<CheckedAccess> {
        if Instant::now() >= cutoff {
            return None;
        }
        let mut lease = self.lease.clone();
        if *lease.borrow_and_update() != stamp {
            return None;
        }
        let began = self.next_order();
        let deadline = cutoff.min(Instant::now() + CHECK_READ_BUDGET);
        let answer = tokio::select! {
            biased;
            _ = lease.changed() => return None,
            answer = wire::read_access(&*self.route, owner, deadline) => answer?,
        };
        let store = self.store.upgrade()?;
        let owner = owner.to_owned();
        let arrived = self.next_order();
        let restricted = answer.restricted;
        let checked = spawn_blocking(move || {
            store.publish_mail_access(&owner, stamp, answer, began, arrived)
        })
        .await
        .ok()
        .flatten();
        if restricted && checked.is_some() {
            self.write.notify_one();
        }
        checked
    }

    async fn lookup(&self, owner: &str, cutoff: Instant) -> Result<Permit, GuardRefusal> {
        let Some(store) = self.store.upgrade() else {
            return Err(GuardRefusal::MailLimitUnknown { retryable: true });
        };
        let refusal = || async {
            let read = Arc::clone(&store);
            let name = owner.to_owned();
            spawn_blocking(move || read.mail_refusal_within(&name, cutoff))
                .await
                .unwrap_or_else(|_| store.mail_refusal(owner))
        };
        let read_files = Arc::clone(&store);
        let file_owner = owner.to_owned();
        let Ok(Ok((_, repair))) =
            spawn_blocking(move || read_files.mail_file_proof(&file_owner)).await
        else {
            return Err(refusal().await);
        };
        if repair {
            self.write.notify_one();
        }
        let first = *self.lease.borrow();
        loop {
            let stamp = *self.lease.borrow();
            if !stamp.open || stamp.hard_end != first.hard_end || Instant::now() >= cutoff {
                return Err(refusal().await);
            }
            // A live limit does not have to wait for the other reply to finish.
            let (mut inventory, mut access) = tokio::join!(
                self.get_inventory(stamp, None),
                self.live(stamp, owner, cutoff)
            );
            if *self.lease.borrow() != stamp {
                continue;
            }
            if let Some(snapshot) = &inventory {
                if access
                    .as_ref()
                    .is_some_and(|live| snapshot.position != live.position())
                {
                    inventory = self.get_inventory(stamp, Some(snapshot)).await;
                    access = self.live(stamp, owner, cutoff).await;
                } else if access
                    .as_ref()
                    .is_none_or(CheckedAccess::residence_conflict)
                {
                    access = self.live(stamp, owner, cutoff).await;
                }
            }
            if *self.lease.borrow() != stamp {
                continue;
            }
            let (Some(inventory), Some(access)) = (inventory, access) else {
                return Err(refusal().await);
            };
            let store = Arc::clone(&store);
            let owner = owner.to_owned();
            let write = Arc::clone(&self.write);
            let result = spawn_blocking(move || {
                let scan = || {
                    let (proof, repair) = store
                        .mail_file_proof(&owner)
                        .map_err(|_| store.mail_refusal(&owner))?;
                    if repair {
                        write.notify_one();
                    }
                    Ok::<_, GuardRefusal>(proof)
                };
                let mut proof = scan()?;
                let evidence = Evidence {
                    stamp,
                    inventory: &inventory,
                    access: &access,
                };
                if Instant::now() < cutoff && store.prepare_mail_lift(&owner, &evidence) {
                    let _ = store.write_mail_registry_state();
                    proof = scan()?;
                }
                loop {
                    if let Some(permit) =
                        store.verify_mail_pair(&owner, &evidence, proof, cutoff)?
                    {
                        break Ok(permit);
                    }
                    proof = scan()?;
                }
            })
            .await;
            if *self.lease.borrow() == stamp {
                return match result {
                    Ok(result) => result,
                    Err(_) => Err(refusal().await),
                };
            }
        }
    }
}

impl FreshAnswers for Arc<Reader> {
    fn answer<'a>(
        &'a self,
        _store: &'a AbilityGrants,
        owner: &'a str,
        cutoff: Instant,
    ) -> FreshAnswer<'a> {
        Box::pin(self.lookup(owner, cutoff))
    }
}
