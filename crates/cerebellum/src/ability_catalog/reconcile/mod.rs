//! Durable staging and activation for the computer's catalog ability set.

mod commit;
mod generation;
mod records;
mod removal;
pub(super) mod reporting;
pub(crate) mod resolve;
mod selection;
mod snapshot;
mod stage;

pub(crate) use records::{APPLIED_FORMAT, PENDING_FORMAT, USE_LEDGER_FORMAT, WITHDRAWN_FORMAT};
pub(crate) use selection::{
    builtin, retryable_error, CatalogIdentity, SelectedCopy, SelectionError,
};

use std::{
    collections::BTreeSet,
    io,
    path::Path,
    sync::{
        atomic::{
            AtomicBool, AtomicU64,
            Ordering::{Acquire, Relaxed, Release},
        },
        Arc, Mutex, MutexGuard,
    },
    time::Duration,
};

use serde_json::{json, Map, Value};
use tokio::{
    sync::{watch, Mutex as AsyncMutex, Semaphore},
    time::{timeout_at, Instant},
};

use super::{
    copy_store::CopyStore,
    reader::{open_route, remaining, CallError, CatalogOpener, CatalogReadRoute},
    report_intent::Intents,
};
use crate::ability_grants::{AbilityGrants, CommittedChange, StoreError};
use generation::{ack_matches, Generation, GenerationRead};
use records::{copy_references, AppliedSnapshot, Effects, Pending, Records};
pub(in crate::ability_catalog) use removal::LEGACY_REMOVAL_GRACE;
use removal::{DeferredRemovals, LegacyOmissions, UNACKED_REMOVALS};
use snapshot::PublishedSnapshot;

/// Identifies the review that allows this build to run installed abilities.
/// Without it, the host refuses to run them.
pub const ABILITY_PACKAGE_HOST_REVIEW_REVISION: Option<&str> =
    if cfg!(ability_package_host_reviewed) {
        option_env!("CEREBELLUM_ABILITY_PACKAGE_HOST_REVIEW_REVISION")
    } else {
        None
    };

const MALFORMED: &str = "ability_install_generation_malformed";
const BLOCKED: &str = "activation_blocked";
const UNAVAILABLE: &str = "unavailable";
const DEADLINE: &str = "action_deadline_exceeded";
const COPY_WORKER_BUSY: &str = "ability_install_copy_worker_busy";
const EMPTY_CONFIRMATION_DELAY: Duration = Duration::from_secs(60);
static MALFORMED_COUNT: AtomicU64 = AtomicU64::new(0);
static FAILED_COUNT: AtomicU64 = AtomicU64::new(0);
static COMMIT_REFUSED: AtomicU64 = AtomicU64::new(0);
static COPY_WORKER_BUSY_COUNT: AtomicU64 = AtomicU64::new(0);
static LAST_FAILURE: Mutex<Option<Failure>> = Mutex::new(None);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Failure {
    generation_id: Option<String>,
    code: String,
    retry_ack: bool,
}

impl Failure {
    fn new(generation_id: Option<&str>, code: impl Into<String>) -> Self {
        Self {
            generation_id: generation_id.map(str::to_owned),
            code: code.into(),
            retry_ack: false,
        }
    }

    fn record(self) -> Self {
        #[cfg(test)]
        let _ =
            tests::RECORDED_FAILURES.try_with(|failures| failures.borrow_mut().push(self.clone()));
        if self.code == MALFORMED {
            MALFORMED_COUNT.fetch_add(1, Relaxed);
        }
        *LAST_FAILURE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(self.clone());
        FAILED_COUNT.fetch_add(1, Relaxed);
        self
    }
}

pub(crate) fn add_health_metrics(metrics: &mut Map<String, Value>) {
    metrics.insert(
        "ability_install_commit_refused".into(),
        json!(COMMIT_REFUSED.load(Relaxed)),
    );
    metrics.insert(MALFORMED.into(), json!(MALFORMED_COUNT.load(Relaxed)));
    metrics.insert(
        COPY_WORKER_BUSY.into(),
        json!(COPY_WORKER_BUSY_COUNT.load(Relaxed)),
    );
    metrics.insert(
        "ability_install_reconcile_failed".into(),
        json!(FAILED_COUNT.load(Relaxed)),
    );
    metrics.insert(
        "ability_install_removal_unacked".into(),
        json!(UNACKED_REMOVALS.load(Relaxed)),
    );
    let last = LAST_FAILURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(last) = last {
        metrics.insert(
            "ability_install_reconcile_last_failure".into(),
            json!({
                "generation_id": last.generation_id, "code": last.code,
            }),
        );
    }
}

pub(super) fn storage_unavailable() -> Failure {
    Failure::new(None, UNAVAILABLE).record()
}

#[derive(Default)]
struct State {
    pending: Option<Pending>,
    refused_pending: bool,
    unrequired_acks: BTreeSet<String>,
    blocked: Option<Blocked>,
    marker: Option<String>,
    last_revision: u64,
    marks_unwritten: bool,
    legacy_omissions: LegacyOmissions,
    empty_answer: Option<EmptyAnswer>,
    confirming_route: Option<Box<dyn CatalogReadRoute>>,
}

struct EmptyAnswer {
    reply: Value,
    confirm_at: Instant,
}

struct Blocked {
    generation_id: String,
    revision: u64,
    marker: Option<String>,
}

#[derive(PartialEq, Eq)]
enum AckOutcome {
    Confirmed,
    NotRequired,
}

// The watch and inbound triggers share this reconciler; only the reconcile lock spans catalog I/O.
pub(crate) struct Reconciler {
    copies: Arc<CopyStore>,
    copy_worker_slot: Arc<Semaphore>,
    copy_retry_at: watch::Sender<Option<Instant>>,
    empty_retry_at: watch::Sender<Option<Instant>>,
    removal_grace_until: Instant,
    records: Records,
    reconcile_lock: AsyncMutex<State>,
    commit_lock: Mutex<()>,
    applied: PublishedSnapshot,
    // Serving cannot wait for the reconcile lock while an ack is in flight.
    staged_effects: Mutex<Option<Effects>>,
    committing: AtomicBool,
    checking_empty: AtomicBool,
    grants: Arc<AbilityGrants>,
    opener: Arc<dyn CatalogOpener>,
    publish_batch: Arc<PublishBatch>,
    #[cfg(test)]
    events: Arc<crate::event_publish::Publisher>,
    reports: Intents,
    report_locks: Mutex<reporting::Locks>,
    #[cfg(test)]
    host_review_override: Mutex<Option<bool>>,
    #[cfg(test)]
    replay_stop: Mutex<Option<commit::ReplayStop>>,
    #[cfg(test)]
    marker_writes_fail: AtomicBool,
    #[cfg(test)]
    before_commit_lock: Mutex<Option<tests::CommitLockProbe>>,
}

pub(crate) type PublishBatch = dyn Fn(&[CommittedChange]) -> bool + Send + Sync;

pub(crate) struct ProductionCatalog {
    pub(crate) copies: Option<Arc<CopyStore>>,
    pub(crate) installations: Option<Arc<Reconciler>>,
}

pub(crate) struct Serving<'a> {
    owner: &'a Reconciler,
    _lock: MutexGuard<'a, ()>,
}

impl<'a> Serving<'a> {
    pub(crate) fn owner(&self) -> &'a Reconciler {
        self.owner
    }
}

impl ProductionCatalog {
    pub(crate) fn load(
        grants: Arc<AbilityGrants>,
        opener: Arc<dyn CatalogOpener>,
        publish_batch: Arc<PublishBatch>,
    ) -> Self {
        let home = cerebellum_core::platform_dirs::data_home();
        let copies = home.as_deref().map(CopyStore::at_data_home).map(Arc::new);
        let installations = home
            .as_deref()
            .zip(copies.as_ref())
            .and_then(|(home, copies)| {
                Reconciler::load_with(
                    home,
                    Arc::clone(copies),
                    grants,
                    opener,
                    publish_batch,
                    Default::default(),
                )
                .ok()
            });
        Self {
            copies,
            installations,
        }
    }
}

impl Reconciler {
    pub(crate) fn belongs_to(&self, grants: &AbilityGrants) -> bool {
        std::ptr::eq(self.grants.as_ref(), grants)
    }

    fn load_with(
        home: &Path,
        copies: Arc<CopyStore>,
        grants: Arc<AbilityGrants>,
        opener: Arc<dyn CatalogOpener>,
        publish_batch: Arc<PublishBatch>,
        fixtures: LoadFixtures,
    ) -> io::Result<Arc<Self>> {
        #[cfg(not(test))]
        let _ = fixtures;
        let removal_grace_until = Instant::now() + LEGACY_REMOVAL_GRACE;
        let records = Records::at_data_home(home, grants.platform());
        let (applied, mut pending) = records.load().inspect_err(|_| {
            Failure::new(None, UNAVAILABLE).record();
        })?;
        let recovery = if pending.as_ref().is_some_and(|p| p.committing.is_some()) {
            pending.take()
        } else {
            None
        };
        let committing = recovery.is_some();
        if !committing {
            // A failed record read must never become an empty reference set.
            let _ = copies.sweep_unreferenced(&copy_references(&applied, pending.as_ref()));
            copies.sweep_temps();
        }
        let last_revision = recovery.as_ref().map_or_else(
            || {
                applied
                    .revision
                    .max(pending.as_ref().map_or(0, |p| p.target.revision))
            },
            |p| p.target.revision,
        );
        let staged_effects = pending.as_ref().map(|pending| pending.effects.clone());
        let this = Arc::new(Self {
            copies,
            copy_worker_slot: Arc::new(Semaphore::new(1)),
            copy_retry_at: watch::Sender::new(None),
            empty_retry_at: watch::Sender::new(None),
            removal_grace_until,
            records,
            reconcile_lock: AsyncMutex::new(State {
                pending,
                last_revision,
                ..State::default()
            }),
            commit_lock: Mutex::new(()),
            applied: PublishedSnapshot::new(applied),
            staged_effects: Mutex::new(staged_effects),
            committing: AtomicBool::new(committing),
            checking_empty: AtomicBool::new(false),
            grants,
            opener,
            publish_batch,
            #[cfg(test)]
            events: fixtures.events,
            reports: Intents::default(),
            report_locks: Mutex::default(),
            #[cfg(test)]
            host_review_override: Mutex::new(None),
            #[cfg(test)]
            replay_stop: Mutex::new(None),
            #[cfg(test)]
            marker_writes_fail: AtomicBool::new(false),
            #[cfg(test)]
            before_commit_lock: Mutex::new(None),
        });
        if let Some(mut pending) = recovery {
            if let Err(error) = this.commit_attempt(&mut pending, true) {
                error.record();
                drop(this.finish_detached(pending, true));
            }
        }
        Ok(this)
    }

    fn sweep_startup(&self, applied: &AppliedSnapshot, pending: Option<&Pending>) {
        let _ = self
            .copies
            .sweep_unreferenced(&copy_references(applied, pending));
        self.copies.sweep_temps();
    }

    fn lock_commit(&self) -> MutexGuard<'_, ()> {
        #[cfg(test)]
        {
            let probe = self.before_commit_lock.lock().unwrap().take();
            if let Some(probe) = probe {
                probe(&self.commit_lock);
            }
        }
        self.commit_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn check_serving(&self) -> Result<(), StoreError> {
        if self.committing.load(Acquire) {
            COMMIT_REFUSED.fetch_add(1, Relaxed);
            return Err(StoreError::CatalogCommitting);
        }
        Ok(())
    }

    pub(crate) fn serving(&self) -> Result<Serving<'_>, StoreError> {
        self.check_serving()?;
        let guard = self.lock_commit();
        self.check_serving()?;
        Ok(Serving {
            owner: self,
            _lock: guard,
        })
    }

    pub(super) async fn reconcile(
        self: &Arc<Self>,
        marker: Option<&str>,
        deadline: Instant,
    ) -> Result<(), Failure> {
        self.reconcile_on(self.opener.as_ref(), marker, deadline)
            .await
    }

    #[cfg(test)]
    pub(super) async fn reconcile_from_test_consumer(
        self: &Arc<Self>,
        opener: &dyn CatalogOpener,
        marker: Option<&str>,
        deadline: Instant,
    ) -> Result<(), Failure> {
        self.reconcile_on(opener, marker, deadline).await
    }

    async fn reconcile_on(
        self: &Arc<Self>,
        opener: &dyn CatalogOpener,
        marker: Option<&str>,
        deadline: Instant,
    ) -> Result<(), Failure> {
        let mut state = timeout_at(deadline, self.reconcile_lock.lock())
            .await
            .map_err(|_| {
                self.defer_expired_empty_retry();
                Failure::new(None, DEADLINE).record()
            })?;
        if self.committing.load(Acquire) {
            self.defer_expired_empty_retry();
            return Err(Failure::new(None, UNAVAILABLE));
        }
        let mut route = match state.confirming_route.take() {
            Some(route) => route,
            None => match open_route(Some(opener), deadline).await {
                Ok(route) => route,
                Err(error) => {
                    self.schedule_empty_retry(&state);
                    return Err(Failure::new(None, error.code).record());
                }
            },
        };
        // A stale ack can race with the next plan. Read again once within the
        // original deadline rather than waiting for another marker or spinning.
        let result = self
            .reconcile_once(&mut state, route.as_mut(), marker, deadline)
            .await;
        let result = if matches!(&result, Err(error) if error.retry_ack) {
            self.reconcile_once(&mut state, route.as_mut(), marker, deadline)
                .await
        } else {
            result
        };
        if result.is_ok() && state.empty_answer.is_some() {
            state.confirming_route = Some(route);
        } else {
            state.empty_answer = None;
        }
        self.schedule_empty_retry(&state);
        result.map_err(Failure::record)
    }

    fn schedule_empty_retry(&self, state: &State) {
        let retry_at = self.checking_empty.load(Acquire).then(|| {
            state.empty_answer.as_ref().map_or_else(
                || Instant::now() + EMPTY_CONFIRMATION_DELAY,
                |answer| answer.confirm_at,
            )
        });
        self.empty_retry_at.send_replace(retry_at);
    }

    fn defer_expired_empty_retry(&self) {
        let now = Instant::now();
        self.empty_retry_at.send_if_modified(|at| {
            if at.is_some_and(|at| at <= now) {
                *at = Some(now + EMPTY_CONFIRMATION_DELAY);
                true
            } else {
                false
            }
        });
    }

    pub(in crate::ability_catalog) async fn wait_for_empty_retry(&self) {
        let mut requested = self.empty_retry_at.subscribe();
        loop {
            let at = requested
                .wait_for(Option::is_some)
                .await
                .expect("the reconciler owns the retry sender")
                .expect("waited for a confirmation time");
            tokio::select! {
                biased;
                changed = requested.changed() => changed.expect("the reconciler owns the retry sender"),
                () = tokio::time::sleep_until(at) => return,
            }
        }
    }

    async fn reconcile_once(
        self: &Arc<Self>,
        state: &mut State,
        route: &mut dyn CatalogReadRoute,
        marker: Option<&str>,
        deadline: Instant,
    ) -> Result<(), Failure> {
        remaining(deadline).map_err(|error| Failure::new(None, error.code))?;
        let in_removal_grace = Instant::now() < self.removal_grace_until;
        let reply = timeout_at(
            deadline,
            route.call("catalog.install_generation", json!({})),
        )
        .await
        .map_err(|_| Failure::new(None, DEADLINE))?
        .map_err(|error| Failure::new(None, call_code(error)))?;
        let read =
            GenerationRead::parse(reply.clone()).ok_or_else(|| Failure::new(None, MALFORMED))?;
        // A failed read leaves the retry pending. If staging finds the copy
        // slot occupied after a successful read, it requests another refresh.
        self.copy_retry_at
            .send_if_modified(|requested| requested.take().is_some());
        let mut applied = self.applied.get();
        let reset = read.revision < state.last_revision
            && !applied
                .generation_id
                .as_deref()
                .is_some_and(|id| read.contains_generation(id));
        let older_than_applied = !reset && read.revision < applied.revision;
        let older_than_pending = !reset
            && state
                .pending
                .as_ref()
                .is_some_and(|pending| read.revision < pending.target.revision);
        if !older_than_applied
            && !older_than_pending
            && read.is_empty()
            && (!applied.packages.is_empty()
                || self.empty_would_end_first_refresh(&applied, read.revision)?)
        {
            let now = Instant::now();
            if state
                .empty_answer
                .as_ref()
                .is_none_or(|first| first.reply != reply)
            {
                state.empty_answer = Some(EmptyAnswer {
                    reply,
                    confirm_at: now + EMPTY_CONFIRMATION_DELAY,
                });
            }
            if state
                .empty_answer
                .as_ref()
                .is_some_and(|first| now < first.confirm_at)
            {
                let _commit = self.lock_commit();
                if !self.checking_empty.swap(true, Release) {
                    self.grants.invalidate_catalog(|name| {
                        applied.packages.contains_key(name) && !selection::builtin(name)
                    });
                }
                return Ok(());
            }
        }
        state.empty_answer = None;
        if !reset {
            state.last_revision = state.last_revision.max(read.revision);
        }
        // Pin revocation and loss of a committed lock stop use immediately.
        // Only the destructive step (deleting grants and retiring the copy) needs generation evidence.
        let mut marked = (*applied).clone();
        read.mark_revoked(&mut marked);
        if read.revision >= applied.revision && !older_than_pending {
            read.mark_unlocked(&mut marked);
        }
        let changed = marked != *applied;
        let empty_check_ended = !read.is_empty() && self.checking_empty.load(Acquire);
        if changed || state.marks_unwritten || empty_check_ended {
            let _commit = self.lock_commit();
            if changed {
                applied = self.publish_memory(marked);
                state.marks_unwritten = true;
            }
            // Resume using the installed list once it is no longer reported
            // empty, but not before publishing any revocations in the reply.
            if empty_check_ended {
                self.checking_empty.store(false, Release);
            }
            if state.marks_unwritten {
                self.persist_applied(&applied)?;
                state.marks_unwritten = false;
            }
        }
        if older_than_applied || older_than_pending {
            // A delayed pin revocation still counts, but a delayed lock view cannot
            // roll back one installation or confirm the activation of another.
            return Ok(());
        }
        self.read_report_locks(&read, reset);
        let mut deferred = state
            .legacy_omissions
            .defer(&read, &applied, reset, in_removal_grace);
        if reset {
            applied = self
                .reset(state, &read, &applied, &deferred, deadline)
                .await?;
            if let Some(active) = &read.active {
                // A lock mismatch may prevent use, but it does not prevent a same-incarnation update.
                deferred
                    .retain(|name, entry| !active.includes_incarnation(name, &entry.incarnation));
            }
        }
        // An inbound fallback may not carry a marker. Retain the last value delivered by the watch.
        if let Some(marker) = marker {
            state.marker = Some(marker.into());
        }
        if state.blocked.as_ref().is_some_and(|blocked| {
            blocked.revision != read.revision || blocked.marker != state.marker
        }) {
            state.blocked = None;
        }
        self.apply_read(state, route, read, applied, &deferred, deadline)
            .await?;
        self.checking_empty.store(false, Release);
        Ok(())
    }

    fn empty_would_end_first_refresh(
        &self,
        applied: &AppliedSnapshot,
        revision: u64,
    ) -> Result<bool, Failure> {
        if !applied.never_refreshed() || revision == 0 {
            return Ok(false);
        }
        // A restored permission may be all that is left of an installation.
        // Confirm the catalog's first claim of absence before lookups can remove it.
        self.grants
            .plan_catalog(|rows| Ok(rows.iter().any(|row| !builtin(&row.ability))))
            .map_err(|_| Failure::new(None, UNAVAILABLE))
    }

    async fn reset(
        self: &Arc<Self>,
        state: &mut State,
        read: &GenerationRead,
        applied: &AppliedSnapshot,
        deferred: &DeferredRemovals,
        deadline: Instant,
    ) -> Result<Arc<AppliedSnapshot>, Failure> {
        self.discard(state)?;
        state.blocked = None;
        let mut next = applied.clone();
        read.retain_locked(&mut next, deferred);
        next.revision = read.revision;
        next.generation_id = None;
        self.stage(state, Pending::new(applied, next))?;
        // Once the reset commit starts it finishes even if this caller times out.
        state.last_revision = read.revision;
        self.commit(
            state.pending.take().expect("reset staged a target"),
            deadline,
        )
        .await
    }

    async fn apply_read(
        self: &Arc<Self>,
        state: &mut State,
        route: &mut dyn CatalogReadRoute,
        read: GenerationRead,
        mut applied: Arc<AppliedSnapshot>,
        deferred: &DeferredRemovals,
        deadline: Instant,
    ) -> Result<(), Failure> {
        if state.refused_pending {
            self.discard(state)?;
        }
        let mut ready = read.ready().filter(|target| {
            target.requires_cerebellum() != Some(false)
                && !state.unrequired_acks.contains(&target.id)
        });
        let none = DeferredRemovals::new();
        if let Some(pending) = &state.pending {
            match (&read.active, ready) {
                (Some(active), _) if active.matches(&pending.target, deferred) => {
                    applied = self.commit_staged(state, &read, &applied, deadline).await?;
                }
                (_, Some(target)) if target.matches(&pending.target, &none) => {
                    if self.ack(state, route, &read, target, deadline).await?
                        == AckOutcome::Confirmed
                    {
                        self.commit_staged(state, &read, &applied, deadline).await?;
                        return Ok(());
                    }
                    ready = None;
                }
                _ => self.discard(state)?,
            }
        }

        for (target, needs_ack) in ready
            .map(|target| (target, true))
            .into_iter()
            .chain(read.active.as_ref().map(|target| (target, false)))
        {
            // Even when the builder omits `consumers`, accepting our ready ack proves
            // this module was required. Apply removals only after that ack succeeds.
            let retained = if needs_ack { &none } else { deferred };
            if target.matches(&applied, retained) {
                // An ack can leave a generation ready while another consumer prepares it.
                // Remember a newer registry revision without restaging or repeating effects.
                if read.revision != applied.revision {
                    let mut next = (*applied).clone();
                    next.revision = read.revision;
                    self.publish(next)?;
                }
                return Ok(());
            }
            if needs_ack
                && state
                    .blocked
                    .as_ref()
                    .is_some_and(|blocked| blocked.generation_id == target.id)
            {
                return Ok(());
            }

            let (next, _holds) = self
                .verify_target(route, target, read.revision, retained, deadline)
                .await?;
            remaining(deadline).map_err(|error| Failure::new(Some(&target.id), error.code))?;
            self.stage(state, Pending::new(&applied, next))?;
            if needs_ack
                && self.ack(state, route, &read, target, deadline).await? == AckOutcome::NotRequired
            {
                continue;
            }
            self.commit_staged(state, &read, &applied, deadline).await?;
            return Ok(());
        }

        // The unfiltered `ready` is deliberate: while a generation this module is not
        // required for is still ready, leave installed abilities alone rather than
        // pruning them against the locked set.
        if read.ready().is_none() {
            let mut next = (*applied).clone();
            read.retain_locked(&mut next, deferred);
            next.revision = read.revision;
            next.generation_id = None;
            if let Some(error) = &read.pending_error {
                Failure::new(None, &error.code).record();
            }
            if next != *applied {
                self.stage(state, Pending::new(&applied, next))?;
                self.commit_staged(state, &read, &applied, deadline).await?;
            }
        }
        Ok(())
    }

    fn stage(&self, state: &mut State, pending: Pending) -> Result<(), Failure> {
        let _commit = self.lock_commit();
        self.records
            .write_pending(&pending)
            .map_err(|_| Failure::new(pending.target.generation_id.as_deref(), UNAVAILABLE))?;
        self.copies
            .keep_referenced(&copy_references(&pending.target, None));
        *self.staged_effects() = Some(pending.effects.clone());
        state.pending = Some(pending);
        Ok(())
    }

    fn discard(&self, state: &mut State) -> Result<(), Failure> {
        let _commit = self.lock_commit();
        self.discard_locked(state)
    }

    fn discard_locked(&self, state: &mut State) -> Result<(), Failure> {
        self.records.remove_pending().map_err(|_| {
            Failure::new(
                state
                    .pending
                    .as_ref()
                    .and_then(|pending| pending.target.generation_id.as_deref()),
                UNAVAILABLE,
            )
        })?;
        *self.staged_effects() = None;
        state.pending = None;
        state.refused_pending = false;
        Ok(())
    }

    async fn ack(
        &self,
        state: &mut State,
        route: &mut dyn CatalogReadRoute,
        read: &GenerationRead,
        target: &Generation,
        deadline: Instant,
    ) -> Result<AckOutcome, Failure> {
        let id = target.id.as_str();
        remaining(deadline).map_err(|error| Failure::new(Some(id), error.code))?;
        let reply = timeout_at(
            deadline,
            route.call(
                "catalog.ack_activation",
                json!({
                    "target": "install", "generation": id,
                }),
            ),
        )
        .await
        .map_err(|_| Failure::new(Some(id), DEADLINE))?;
        match reply {
            Ok(reply) if ack_matches(&reply, id) => Ok(AckOutcome::Confirmed),
            Err(CallError::Refused(code, _)) => {
                // `caller_forbidden` means this module is not a required consumer of the
                // generation. That is expected only when the generation holds no ability;
                // remember those ids so they are not acknowledged again. A refusal for a
                // generation that carries abilities breaks the contract, so it is not
                // remembered and fails again on every change-driven trigger.
                let expected_refusal = code == "caller_forbidden" && target.abilities.is_empty();
                if expected_refusal {
                    state.unrequired_acks.insert(id.into());
                }
                if code == BLOCKED {
                    state.blocked = Some(Blocked {
                        generation_id: id.into(),
                        revision: read.revision,
                        marker: state.marker.clone(),
                    });
                }
                // A definite refusal has no grant or copy effects. In contrast, a lost or
                // malformed answer cannot tell us whether the ack reached Entorhinal.
                state.refused_pending = true;
                self.discard(state).inspect_err(|_| {
                    if !expected_refusal {
                        Failure::new(Some(id), &code).record();
                    }
                })?;
                if expected_refusal {
                    Ok(AckOutcome::NotRequired)
                } else {
                    let mut failure = Failure::new(Some(id), code);
                    failure.retry_ack =
                        matches!(failure.code.as_str(), "invalid_transition" | "plan_stale");
                    Err(failure)
                }
            }
            _ => Err(Failure::new(Some(id), UNAVAILABLE)),
        }
    }

    async fn commit_staged(
        self: &Arc<Self>,
        state: &mut State,
        read: &GenerationRead,
        previous: &AppliedSnapshot,
        deadline: Instant,
    ) -> Result<Arc<AppliedSnapshot>, Failure> {
        let mut pending = state.pending.take().expect("only staged targets commit");
        let next = &mut pending.target;
        next.revision = read.revision;
        for (name, entry) in &mut next.packages {
            if let Some(old) = previous
                .packages
                .get(name)
                .filter(|old| old.incarnation == entry.incarnation)
            {
                entry.revoked |= old.revoked && old.copy.pin.version == entry.copy.pin.version;
            }
        }
        read.mark_revoked(next);
        read.mark_unlocked(next);
        self.commit(pending, deadline).await
    }

    fn staged_effects(&self) -> MutexGuard<'_, Option<Effects>> {
        self.staged_effects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn publish(&self, snapshot: AppliedSnapshot) -> Result<Arc<AppliedSnapshot>, Failure> {
        let _commit = self.lock_commit();
        self.publish_locked(snapshot)
    }

    fn publish_locked(&self, snapshot: AppliedSnapshot) -> Result<Arc<AppliedSnapshot>, Failure> {
        self.persist_applied(&snapshot)?;
        Ok(self.publish_memory(snapshot))
    }

    fn persist_applied(&self, snapshot: &AppliedSnapshot) -> Result<(), Failure> {
        self.records
            .write_applied(snapshot)
            .map_err(|_| Failure::new(snapshot.generation_id.as_deref(), UNAVAILABLE))
    }

    // The commit lock prevents a selection from pairing the old copy with a new stamp.
    fn publish_memory(&self, snapshot: AppliedSnapshot) -> Arc<AppliedSnapshot> {
        let previous = self.applied.get();
        self.grants.invalidate_catalog(|name| {
            previous
                .packages
                .get(name)
                .zip(snapshot.packages.get(name))
                .is_some_and(|(old, new)| {
                    ((!old.revoked && new.revoked) || (!old.unlocked && new.unlocked))
                        && !selection::builtin(name)
                })
        });
        let snapshot = Arc::new(snapshot);
        self.applied.publish(Arc::clone(&snapshot));
        snapshot
    }
}

#[cfg_attr(not(test), derive(Default))]
struct LoadFixtures {
    #[cfg(test)]
    events: Arc<crate::event_publish::Publisher>,
}

#[cfg(test)]
impl Default for LoadFixtures {
    fn default() -> Self {
        Self {
            events: Arc::new(crate::event_publish::Publisher::in_memory(Arc::default())),
        }
    }
}

fn call_code(error: CallError) -> String {
    match error {
        CallError::Refused(code, _) => code,
        CallError::Transport => UNAVAILABLE.into(),
    }
}

#[cfg(test)]
pub(crate) mod tests;
