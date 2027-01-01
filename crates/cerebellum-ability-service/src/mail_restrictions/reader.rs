use cerebellum_permissions::fleet_permissions::MailMembership;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Weak,
};

use tokio::{
    sync::{watch, Notify},
    task::{spawn_blocking, JoinHandle},
    time::Instant,
};

use crate::{
    ability_catalog::{marker_watch::RETRY_DELAY, route::MailOpener, Consumer},
    ability_grants::{
        mail_limit::{
            replies::Inventory, CheckedAccess, FreshAnswer, FreshAnswers, MailListMark, Permit,
            WatchLease, WatchStamp, CHECK_READ_BUDGET,
        },
        AbilityGrants, GuardRefusal,
    },
};

#[cfg(any(
    any(test, ability_fixtures),
    all(feature = "desk-probe", mail_source_reviewed)
))]
use super::watch::Update;
use super::wire;

#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
mod assigned;
#[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
pub use assigned::AssignmentUpdates;
mod confirmation;
#[cfg(any(test, ability_fixtures))]
pub(crate) mod for_tests;
mod ordinary;
#[cfg(test)]
mod tests;
#[cfg(all(test, not(mail_source_reviewed)))]
pub(crate) use tests::delivery_store;

#[derive(Clone)]
struct Published {
    attempt: u64,
    stamp: WatchStamp,
    inventory: Option<Arc<Inventory>>,
    member: Option<MailMembership>,
    #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
    assignment_index: assigned::IndexSlot,
}

impl Published {
    fn no_current_list(&self) -> bool {
        self.inventory.as_ref().is_none_or(|list| {
            list.offline()
                || self
                    .member
                    .as_ref()
                    .is_some_and(|member| !list.of_group(member))
        })
    }
}

struct Reader {
    store: Weak<AbilityGrants>,
    route: Arc<dyn MailOpener>,
    lease: watch::Receiver<WatchStamp>,
    inventory: watch::Receiver<Published>,
    refresh: Notify,
    wanted: AtomicU64,
    write: Arc<Notify>,
    confirm: Arc<Notify>,
    writes_done: watch::Sender<u64>,
    #[cfg(test)]
    attempts_done: AtomicU64,
    #[cfg(test)]
    live_completed: AtomicU64,
    order: AtomicU64,
    limit: Option<usize>,
    mark: Option<Arc<MailListMark>>,
    #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
    index_build: tokio::sync::Mutex<()>,
}

// Ending the bus watcher closes the authority even if the service task still exists.
struct Lease(Arc<WatchLease>);

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.end();
    }
}

impl std::ops::Deref for Lease {
    type Target = WatchLease;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

pub struct Task {
    lease: Arc<WatchLease>,
    worker: JoinHandle<()>,
    #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
    reader: Arc<Reader>,
}

impl Drop for Task {
    fn drop(&mut self) {
        // Close authority now, including for blocking checks that can outlive
        // cancellation of the async reader and its acknowledgment routes.
        self.lease.end();
        self.worker.abort();
    }
}

/// Own the watch, inventory task and local retries for the service connection.
/// Startup supplies the identity attested by that connection.
pub fn start<B: super::watch::Bus + Send + Sync + 'static>(
    store: Arc<AbilityGrants>,
    bus: Arc<SharedBus<B>>,
    catalog: Option<Arc<Consumer>>,
    route: Arc<dyn MailOpener>,
    machine_id: Option<&str>,
    mark: Option<MailListMark>,
) -> Option<Task> {
    let (reader, lease, inventory) = Reader::attach(&store, route, machine_id, None, mark)?;
    let events = lease.0.clone();
    #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
    let index_reader = Arc::clone(&reader);
    let worker = tokio::spawn(async move {
        let triggers = catalog.as_deref().map(Consumer::triggers);
        tokio::join!(
            async move { super::watch::watch(&bus, triggers, |event| lease.update(event)).await },
            reader.drive_inventory(inventory),
            reader.drive_writer(),
            reader.retry_owners(),
        );
    });
    Some(Task {
        lease: events,
        worker,
        #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
        reader: index_reader,
    })
}

#[cfg(all(not(test), feature = "desk-probe", mail_source_reviewed))]
pub async fn start_attended(
    store: &Arc<AbilityGrants>,
    route: Arc<dyn MailOpener>,
    machine: &str,
) -> Option<Arc<Task>> {
    let (reader, lease, inventory) = Reader::attach(store, route, Some(machine), None, None)?;
    lease.update(Update::Opened);
    let events = Arc::clone(&lease.0);
    let mut lease_view = lease.subscribe();
    let stamp = *lease_view.borrow_and_update();
    let worker = tokio::spawn({
        let reader = Arc::clone(&reader);
        async move {
            let _lease = lease;
            reader.drive_inventory(inventory).await;
        }
    });
    let task = Arc::new(Task {
        lease: events,
        worker,
        reader,
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        task.reader.get_inventory(stamp, None),
    )
    .await
    .ok()??;
    store.write_mail_registry_state().ok()?;
    Some(task)
}

impl Reader {
    fn attach(
        store: &Arc<AbilityGrants>,
        route: Arc<dyn MailOpener>,
        machine_id: Option<&str>,
        limit: Option<usize>,
        mark: Option<MailListMark>,
    ) -> Option<(Arc<Self>, Lease, watch::Sender<Published>)> {
        let lease = Arc::new(WatchLease::default());
        let events = lease.subscribe();
        let (published, inventory) = watch::channel(Published {
            attempt: 0,
            stamp: *events.borrow(),
            inventory: None,
            member: None,
            #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
            assignment_index: Default::default(),
        });
        let reader = Arc::new(Self {
            store: Arc::downgrade(store),
            route,
            lease: events.clone(),
            inventory,
            refresh: Notify::new(),
            wanted: AtomicU64::new(0),
            write: Arc::new(Notify::new()),
            confirm: Arc::new(Notify::new()),
            writes_done: watch::channel(0).0,
            #[cfg(test)]
            attempts_done: AtomicU64::new(0),
            #[cfg(test)]
            live_completed: AtomicU64::new(0),
            order: AtomicU64::new(0),
            limit,
            mark: mark.map(Arc::new),
            #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
            index_build: Default::default(),
        });
        if !store
            .install_mail_reader(
                MailAnswers(Arc::clone(&reader)),
                &lease,
                machine_id,
                Arc::clone(&reader.confirm),
                Arc::clone(&reader.write),
            )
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
        self.get_snapshot(stamp, after)
            .await?
            .inventory
            .filter(|i| !i.offline())
    }

    async fn get_snapshot(
        &self,
        stamp: WatchStamp,
        after: Option<&Arc<Inventory>>,
    ) -> Option<Published> {
        let mut published = self.inventory.clone();
        let mut lease = self.lease.clone();
        if *lease.borrow_and_update() != stamp {
            return None;
        }
        let seen = published.borrow_and_update().clone();
        if seen.stamp == stamp
            && seen
                .inventory
                .as_ref()
                .is_some_and(|i| !i.offline() && after.is_none_or(|old| !Arc::ptr_eq(i, old)))
        {
            return Some(seen);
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
                return Some(current);
            }
        }
    }

    async fn drive_inventory(&self, published: watch::Sender<Published>) {
        let mut lease = self.lease.clone();
        let mut last = published.borrow().clone();
        let mut retry_at = Instant::now();
        let mut members = self.mark.as_ref().map(|mark| mark.members());
        let mut last_member = None;
        let mut written = self.writes_done.subscribe();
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
            let member = members
                .as_mut()
                .and_then(|members| members.borrow_and_update().clone());
            let joined = stamp.open() && member != last_member && member.is_some();
            last_member.clone_from(&member);
            let needs_list = if joined && !changed && !requested {
                let mark = Arc::clone(self.mark.as_ref().expect("membership watch has a mark"));
                let member = member.clone().expect("joined membership");
                spawn_blocking(move || !mark.matches(&member))
                    .await
                    .unwrap_or(false)
            } else {
                false
            };
            if stamp.ended() {
                return;
            }
            if requested
                || stamp.open()
                    && (changed
                        || needs_list
                        || last.no_current_list() && Instant::now() >= retry_at)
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
                let inventory = result
                    .filter(|inventory| stamp.open() || inventory.offline())
                    .map(Arc::new);
                let checked = inventory.clone();
                if !matches!(
                    spawn_blocking({
                        let write = Arc::clone(&self.write);
                        move || {
                            let published = store.publish_mail_inventory(stamp, checked);
                            if published && store.mail_write_pending() {
                                write.notify_one();
                            }
                            published
                        }
                    })
                    .await,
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
                    member,
                    #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
                    assignment_index: Default::default(),
                };
                published.send_replace(last.clone());
                self.remember_list(&last).await;
                self.confirm.notify_one();
                retry_at = Instant::now() + RETRY_DELAY;
                continue;
            }
            if changed {
                last.stamp = stamp;
                last.inventory = None;
                last.member = None;
                #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
                {
                    last.assignment_index = Default::default();
                }
                published.send_replace(last.clone());
            }
            tokio::select! {
                result = lease.changed() => if result.is_err() { return },
                () = self.refresh.notified() => {},
                () = membership_changed(&mut members) => {},
                Ok(()) = written.changed(), if last.member.is_some() => {
                    self.remember_list(&last).await;
                },
                () = tokio::time::sleep_until(retry_at), if stamp.open() && last.no_current_list() => {},
            }
        }
    }

    async fn remember_list(&self, published: &Published) {
        if let (Some(store), Some(mark), Some(inventory), Some(member)) = (
            self.store.upgrade(),
            self.mark.clone(),
            published.inventory.clone().filter(|i| !i.offline()),
            published.member.clone(),
        ) {
            let stamp = published.stamp;
            let _ =
                spawn_blocking(move || store.remember_mail_list(&inventory, stamp, &mark, &member))
                    .await;
        }
    }

    async fn drive_writer(&self) {
        let mut retry = None;
        loop {
            tokio::select! {
                () = self.write.notified() => {},
                () = wait_for_retry(retry) => {},
            }
            let Some(store) = self.store.upgrade() else {
                return;
            };
            let Ok(pending) = spawn_blocking(move || {
                store.write_mail_registry_state().is_err() || store.mail_write_pending()
            })
            .await
            else {
                return;
            };
            self.writes_done.send_modify(|done| {
                *done = done.checked_add(1).expect("Mail writer attempts exhausted")
            });
            retry = pending.then(|| Instant::now() + RETRY_DELAY);
        }
    }
}

async fn membership_changed(members: &mut Option<watch::Receiver<Option<MailMembership>>>) {
    if let Some(watch) = members {
        if watch.changed().await.is_ok() {
            return;
        }
    }
    std::future::pending().await
}

async fn wait_for_retry(at: Option<Instant>) {
    if let Some(at) = at {
        tokio::time::sleep_until(at).await;
    } else {
        std::future::pending().await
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
        let result = spawn_blocking(move || {
            store.publish_mail_access(&owner, stamp, answer, began, arrived)
        })
        .await
        .ok()
        .flatten();
        #[cfg(test)]
        self.live_completed.fetch_add(1, Ordering::Relaxed);
        result
    }

    async fn pair(
        &self,
        stamp: WatchStamp,
        owner: &str,
        cutoff: Instant,
    ) -> Option<(Arc<Inventory>, CheckedAccess)> {
        // A live limit does not have to wait for the other reply to finish.
        let (inventory, access) = tokio::join!(
            self.get_inventory(stamp, None),
            self.live(stamp, owner, cutoff)
        );
        self.finish_pair(stamp, owner, cutoff, inventory, access)
            .await
    }

    async fn finish_pair(
        &self,
        stamp: WatchStamp,
        owner: &str,
        cutoff: Instant,
        mut inventory: Option<Arc<Inventory>>,
        mut access: Option<CheckedAccess>,
    ) -> Option<(Arc<Inventory>, CheckedAccess)> {
        if *self.lease.borrow() != stamp {
            return None;
        }
        if let Some(snapshot) = &inventory {
            if access
                .as_ref()
                .is_some_and(|live| snapshot.position() != live.position())
            {
                inventory = self
                    .get_snapshot(stamp, Some(snapshot))
                    .await
                    .and_then(|p| p.inventory);
                if inventory.as_ref().is_some_and(|list| list.offline()) {
                    return None;
                }
                access = self.live(stamp, owner, cutoff).await;
            } else if access
                .as_ref()
                .is_none_or(CheckedAccess::residence_conflict)
            {
                access = self.live(stamp, owner, cutoff).await;
            }
        }
        Some((inventory?, access?))
    }

    async fn lookup(
        self: &Arc<Self>,
        owner: &str,
        cutoff: Instant,
    ) -> Result<Permit, GuardRefusal> {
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
            if stamp.ended() || stamp.hard_end() != first.hard_end() || Instant::now() >= cutoff {
                return Err(refusal().await);
            }
            let evidence = self.ordinary_evidence(stamp, owner, cutoff).await;
            if *self.lease.borrow() != stamp {
                continue;
            }
            let Some(evidence) = evidence else {
                return Err(refusal().await);
            };
            let store = Arc::clone(&store);
            let owner = owner.to_owned();
            let write = Arc::clone(&self.write);
            let mark = self.mark.clone();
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
                match evidence {
                    ordinary::Evidence::Current(inventory, access) => {
                        let evidence = (stamp, &inventory, &access);
                        if store.prepare_mail_lift(&owner, evidence, cutoff) {
                            let _ = store.write_mail_registry_state();
                            proof = scan()?;
                        }
                        loop {
                            if let Some(permit) =
                                store.verify_mail_pair(&owner, evidence, proof, cutoff)?
                            {
                                break Ok(permit);
                            }
                            proof = scan()?;
                        }
                    }
                    ordinary::Evidence::Offline(snapshot) => {
                        let Some(((mark, member), inventory)) = mark
                            .as_deref()
                            .zip(snapshot.member.as_ref())
                            .zip(snapshot.inventory.as_ref())
                        else {
                            return Err(store.mail_refusal(&owner));
                        };
                        loop {
                            if let Some(permit) = store.verify_mail_offline(
                                &owner,
                                (stamp, inventory),
                                (mark, member),
                                proof,
                                cutoff,
                            )? {
                                break Ok(permit);
                            }
                            proof = scan()?;
                        }
                    }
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

struct MailAnswers(Arc<Reader>);

impl FreshAnswers for MailAnswers {
    fn answer<'a>(
        &'a self,
        _store: &'a AbilityGrants,
        owner: &'a str,
        cutoff: Instant,
    ) -> FreshAnswer<'a> {
        Box::pin(self.0.lookup(owner, cutoff))
    }

    #[cfg(any(any(test, ability_fixtures), mail_source_reviewed))]
    fn assigned<'a>(
        &'a self,
        _store: &'a AbilityGrants,
        owner: &'a str,
        cutoff: Instant,
    ) -> crate::ability_grants::mail_limit::AssignedAnswer<'a> {
        Box::pin(self.0.lookup_assigned(owner, cutoff))
    }
}
use cerebellum_permissions::shared_bus::SharedBus;
