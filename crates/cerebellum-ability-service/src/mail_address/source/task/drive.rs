use futures_util::{future::BoxFuture, stream::FuturesUnordered, StreamExt};

use super::{
    run::{self, Answer, Memory, UNKNOWN},
    *,
};

type Reply = oneshot::Sender<Outcome>;
type Finished = (String, Arc<AtomicBool>, Answer);

struct Work {
    cancel: Arc<AtomicBool>,
    start: Instant,
    deadline: Option<Instant>,
    waiters: Vec<Reply>,
}

impl Drop for Work {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

struct Slot {
    route: Route,
    state: PageState,
    due: Option<Instant>,
    work: Option<Work>,
    memory: Memory,
}

impl Slot {
    fn new(route: Route) -> Self {
        Self {
            state: PageState {
                revision: route.revision,
                state: initial(&route),
                last_checked_ms: None,
                next_check_ms: None,
                gap: None,
            },
            due: None,
            work: None,
            memory: Memory::default(),
            route,
        }
    }
}

fn local(route: &Route) -> bool {
    route.here && route.active
}

pub(in crate::mail_address::source) fn initial(route: &Route) -> State {
    if route.elsewhere {
        State::FonsoElsewhere
    } else if !route.here {
        State::Unknown
    } else if !route.active {
        State::Pending
    } else {
        State::Starting
    }
}

struct Driver {
    services: Arc<Services>,
    restrictions: Weak<mail_restrictions::Task>,
    index: Option<Arc<Index>>,
    retry_index_at: Option<Instant>,
    slots: BTreeMap<String, Slot>,
    jobs: FuturesUnordered<BoxFuture<'static, Finished>>,
    page: watch::Sender<Page>,
    addresses: Option<[u8; 32]>,
}

pub(super) async fn run(
    services: Services,
    restrictions: Weak<mail_restrictions::Task>,
    mut updates: mail_restrictions::AssignmentUpdates,
    page: watch::Sender<Page>,
    mut receive: mpsc::Receiver<Request>,
) {
    let mut driver = Driver {
        services: Arc::new(services),
        restrictions,
        index: None,
        retry_index_at: None,
        slots: BTreeMap::new(),
        jobs: FuturesUnordered::new(),
        page,
        addresses: None,
    };
    driver.refresh(None, true).await;
    loop {
        let next = driver
            .slots
            .values()
            .filter(|slot| slot.work.is_none())
            .filter_map(|slot| slot.due)
            .chain(driver.retry_index_at)
            .min();
        tokio::select! {
            biased;
            changed = updates.changed() => {
                if !changed { break }
                driver.refresh(None, true).await;
            }
            Some(answer) = driver.jobs.next(), if !driver.jobs.is_empty() => {
                driver.finish(answer).await;
            }
            command = receive.recv() => match command {
                Some(Request::Check { assignment, revision, deadline, reply }) => {
                    driver.request(assignment, revision, deadline, reply).await;
                }
                Some(Request::Addresses(digest)) => {
                    if driver.addresses.replace(digest) != Some(digest) {
                        driver.publish(true);
                    }
                }
                Some(Request::ProgressChanged { assignment, revision }) => {
                    if let Some(slot) = driver.slots.get_mut(&assignment).filter(|slot| slot.route.revision == revision) {
                        if let Some(gap) = read_warning(&driver.services, &assignment, &slot.route).await {
                            slot.state.gap = gap;
                            driver.publish(false);
                        }
                    }
                }
                Some(Request::Recheck { assignment, revision, clock_reset }) => {
                    if let Some(slot) = driver.slots.get_mut(&assignment)
                        .filter(|slot| slot.route.revision == revision && local(&slot.route))
                    {
                        slot.work = None;
                        if clock_reset {
                            slot.memory = Memory::default();
                        } else {
                            slot.memory.revise();
                        }
                        // Keep the last published page state until the new check answers.
                        slot.due = Some(Instant::now());
                    }
                }
                None => break,
            },
            () = sleep(next) => {
                if driver.index.as_ref().is_none_or(|index| !index.complete()) {
                    driver.refresh(None, false).await;
                }
                let now = Instant::now();
                let ready: Vec<_> = driver.slots.iter().filter(|(_, slot)| slot.work.is_none()
                    && slot.due.is_some_and(|at| at <= now)).map(|(id, _)| id.clone()).collect();
                for id in ready {
                    driver.launch(&id, None, None);
                }
                driver.publish(false);
            }
        }
    }
    driver.services.ended.store(true, Ordering::Release);
}

async fn sleep(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

impl Driver {
    async fn refresh(&mut self, deadline: Option<Instant>, changed: bool) {
        let Some(reader) = self.restrictions.upgrade() else {
            self.retry_index_at = None;
            return;
        };
        let cutoff = run::cap(
            deadline,
            crate::ability_grants::mail_limit::CHECK_READ_BUDGET,
        );
        let next = reader.assignment_index(cutoff).await;
        drop(reader);
        // An incomplete index might contain no assignments to wake the driver.
        self.retry_index_at = next
            .as_ref()
            .is_none_or(|index| !index.complete())
            .then(|| Instant::now() + Duration::from_secs(60));
        let Some((index, routes, complete)) = next.as_ref().and_then(|index| {
            let (routes, complete) = index.routes()?;
            Some((index, routes, complete))
        }) else {
            self.index = None;
            // The restriction reader will wake us after it publishes the next
            // snapshot. An unknown snapshot is not proof of unassignment.
            for slot in self.slots.values_mut() {
                slot.due = None;
                slot.state.next_check_ms = None;
                slot.state.state = State::Unknown;
            }
            self.publish(false);
            return;
        };

        let mut list_changed = false;
        if complete {
            self.services
                .mail
                .assigned_reads
                .prune(routes, || index.complete());
            self.slots.retain(|id, _| {
                let keep = routes.contains_key(id);
                list_changed |= !keep;
                keep
            });
            let ids: Vec<_> = routes.keys().cloned().collect();
            let data_home = self.services.data_home.clone();
            let index = Arc::clone(index);
            let ended = Arc::clone(&self.services.ended);
            let _ = tokio::task::spawn_blocking(move || {
                ProgressFile::prune(&data_home, ids.iter(), || {
                    !ended.load(Ordering::Acquire) && index.complete()
                })
            })
            .await;
        } else {
            for (id, slot) in &mut self.slots {
                if !routes.contains_key(id) {
                    slot.work = None;
                    slot.due = None;
                    slot.state.next_check_ms = None;
                    slot.state.state = State::Unknown;
                }
            }
        }

        let now = Instant::now();
        for (id, route) in routes {
            let newly_routed = self.slots.get(id).is_none_or(|slot| slot.route != *route);
            let slot = self.slots.entry(id.clone()).or_insert_with(|| {
                list_changed = true;
                Slot::new(route.clone())
            });
            let replaced = slot.route.owner != route.owner || slot.route.address != route.address;
            if replaced {
                list_changed = true;
                *slot = Slot::new(route.clone());
            } else if slot.route.revision != route.revision {
                let mut memory = std::mem::take(&mut slot.memory);
                memory.revise();
                let gap = slot.state.gap.take();
                *slot = Slot::new(route.clone());
                slot.memory = memory;
                slot.state.gap = gap;
            } else if slot.route != *route {
                slot.state.state = initial(route);
                slot.route = route.clone();
            }
            if local(route) {
                // Another Fonso's change publishes an inventory, too. It is no reason
                // to look at this Inbox early unless the last look was refused.
                let look = newly_routed || (changed && slot.state.state != State::Ok);
                if slot.work.is_none() && (look || slot.due.is_none()) {
                    slot.due = Some(now);
                    slot.state.next_check_ms = (self.services.wall)();
                }
            } else {
                slot.work = None;
                slot.due = None;
                slot.state.next_check_ms = None;
            }
            if newly_routed {
                if let Some(gap) = read_warning(&self.services, id, route).await {
                    slot.state.gap = gap;
                }
            }
        }
        self.index = next;
        self.publish(list_changed);
    }

    async fn request(&mut self, id: String, revision: u64, deadline: Instant, reply: Reply) {
        if deadline <= Instant::now() || reply.is_closed() {
            return;
        }
        if self.index.as_ref().is_none_or(|index| !index.complete()) {
            self.refresh(Some(deadline), false).await;
        }
        let Some((routes, complete)) = self.index.as_ref().and_then(|index| index.routes()) else {
            let _ = reply.send(Err(UNKNOWN));
            return;
        };
        let refusal = match routes.get(&id) {
            Some(route) if route.revision != revision => Some(NotChecked::NotCurrent),
            Some(route) if !local(route) => Some(NotChecked::Unavailable(initial(route))),
            Some(_) => None,
            None if complete => Some(NotChecked::NotCurrent),
            None => Some(UNKNOWN),
        };
        if let Some(refusal) = refusal {
            let _ = reply.send(Err(refusal));
        } else if let Some(work) = self.slots.get_mut(&id).and_then(|slot| slot.work.as_mut()) {
            work.waiters.retain(|reply| !reply.is_closed());
            work.waiters.push(reply);
        } else if !reply.is_closed() && deadline > Instant::now() {
            self.launch(&id, Some(deadline), Some(reply));
            self.publish(false);
        }
    }

    fn launch(&mut self, id: &str, deadline: Option<Instant>, reply: Option<Reply>) {
        let Some(slot) = self.slots.get_mut(id) else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        slot.work = Some(Work {
            cancel: Arc::clone(&cancel),
            start: Instant::now(),
            deadline,
            waiters: reply.into_iter().collect(),
        });
        slot.due = None;
        slot.state.next_check_ms = None;
        let route = slot.route.clone();
        let memory = slot.memory.clone();
        let services = Arc::clone(&self.services);
        let id = id.to_owned();
        self.jobs.push(Box::pin(async move {
            let answer = match deadline {
                Some(at) => timeout_at(
                    at,
                    run::check(
                        services,
                        id.clone(),
                        route,
                        Arc::clone(&cancel),
                        deadline,
                        memory.clone(),
                    ),
                )
                .await
                .unwrap_or(Answer {
                    result: Err(UNKNOWN),
                    memory,
                }),
                None => {
                    run::check(
                        services,
                        id.clone(),
                        route,
                        Arc::clone(&cancel),
                        None,
                        memory,
                    )
                    .await
                }
            };
            (id, cancel, answer)
        }));
    }

    async fn finish(&mut self, (id, cancel, answer): Finished) {
        if self
            .index
            .as_ref()
            .and_then(|index| index.routes())
            .is_none()
        {
            self.refresh(None, false).await;
        }
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        let Some(mut work) = slot.work.take_if(|work| Arc::ptr_eq(&work.cancel, &cancel)) else {
            return;
        };
        let current = self
            .index
            .as_ref()
            .and_then(|index| index.routes())
            .is_some_and(|(routes, _)| {
                routes
                    .get(&id)
                    .is_some_and(|route| local(route) && *route == slot.route)
            });
        if let Some(gap) = read_warning(&self.services, &id, &slot.route).await {
            slot.state.gap = gap;
        }
        let mut memory = answer.memory;
        let result = match answer.result {
            Ok(found) if current => {
                release(&self.services, slot, &work, &id, &mut memory, found).await
            }
            Ok(_) => Err(UNKNOWN),
            Err(reason) => Err(reason),
        };
        slot.memory = memory;
        slot.state.state = match &result {
            Ok(complete) => {
                slot.state.last_checked_ms = Some(complete.checked_at_ms);
                State::Ok
            }
            Err(NotChecked::Unavailable(state)) => *state,
            Err(NotChecked::NotCurrent) => State::Unknown,
            Err(NotChecked::ClockReset) => State::ClockWrong,
        };
        if self
            .index
            .as_ref()
            .and_then(|index| index.routes())
            .is_some_and(|(routes, _)| routes.get(&id).is_some_and(local))
        {
            let delay = pause(work.start.elapsed());
            slot.due = Some(Instant::now() + delay);
            slot.state.next_check_ms = (self.services.wall)()
                .and_then(|now| now.checked_add(delay.as_millis() as u64))
                .filter(|&ms| ms <= crate::mail_address::LAST_MAIL_MS);
        }
        for reply in work.waiters.drain(..) {
            let _ = reply.send(result.clone());
        }
        self.publish(false);
    }

    fn publish(&self, list_changed: bool) {
        self.page.send_if_modified(|page| {
            let complete = self.index.as_ref().is_some_and(|index| index.complete());
            let index_changed =
                page.index.is_some() != self.index.is_some() || page.complete != complete;
            // Advance the authority reference even when only the registry's
            // marker changed and the visible page should not wake.
            page.index.clone_from(&self.index);
            page.complete = complete;
            let states = self
                .slots
                .iter()
                .map(|(id, slot)| (id.clone(), slot.state.clone()))
                .collect();
            if !list_changed && !index_changed && page.states == states {
                return false;
            }
            page.states = states;
            page.counter = page.counter.wrapping_add(1);
            true
        });
    }
}

async fn read_warning(services: &Services, assignment: &str, route: &Route) -> Option<Option<Gap>> {
    let file = services.file(assignment, route).ok()?;
    tokio::task::spawn_blocking(move || match file.read().ok()? {
        Some(progress) => run::warning(&file, &progress).ok(),
        None => Some(None),
    })
    .await
    .ok()
    .flatten()
}

async fn release(
    services: &Services,
    slot: &Slot,
    work: &Work,
    id: &str,
    memory: &mut Memory,
    mut found: run::Found,
) -> Outcome {
    let deadline = run::cap(
        work.deadline,
        crate::ability_grants::mail_limit::CHECK_READ_BUDGET,
    );
    let change_id = if found.hint { nonce() } else { None };
    loop {
        if services.ended.load(Ordering::Acquire) || Instant::now() >= deadline {
            return Err(UNKNOWN);
        }
        if found
            .authority
            .check(&services.grants, || {
                if let Some(change_id) = change_id {
                    (services.publisher)(MatchesChanged {
                        change_id,
                        assignment: id,
                        revision: slot.route.revision,
                    });
                }
            })
            .is_ok()
        {
            if change_id.is_some() {
                memory.offer(&found);
            }
            return Ok(found.complete);
        }
        found.authority = run::unchanged(
            services,
            &slot.route.owner,
            id,
            Some(deadline),
            &found.authority,
        )
        .await?;
    }
}
