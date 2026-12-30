//! Durable withdrawal of the rows served by `permissions.list`.

use std::{
    future::Future,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        Mutex, PoisonError,
    },
    time::Duration,
};

use cerebellum_core::clock::SystemClock;
use serde::{Deserialize, Serialize};
use tokio::{sync::watch, time::Instant};

use crate::{
    agent_grants::AgentGrants,
    computer_grants::ComputerGrants,
    email_rules,
    fleet_permissions::{sentence_of, EverywhereRequest, Problem, RemovalRecord},
    health_sentences::Sentence,
    mail_handoffs::{Drain, Registry, Settlement},
    permission_revoke::{revoke, RevokeOutcome, StoreError},
};

mod mark;
mod transport;
pub use mark::FORMAT as UNREAD_FORMAT;
#[cfg(not(test))]
pub use transport::run_bus;
#[cfg(any(test, permission_fixtures))]
pub mod mail_test_feed;
#[cfg(any(test, permission_fixtures))]
#[cfg_attr(
    not(test),
    allow(dead_code, unused_imports, reason = "only the tests here use the rest")
)]
pub mod tests;

pub const CAPABILITY: &str = "grant-revoke/v1";
/// The reader also understands a removal on all of the person's computers.
pub const EVERYWHERE_CAPABILITY: &str = "grant-revoke-fleet/v1";
const STARTUP_WAIT: Duration = Duration::from_secs(2);
const INITIAL_BACKOFF: Duration = Duration::from_millis(200);
const MAX_BACKOFF: Duration = Duration::from_secs(10);
const BUS_DEADLINE: Duration = Duration::from_secs(5);
const STARTUP_READ_WINDOW: Duration = Duration::from_millis(250);
const HEALTH_WAIT: Duration = Duration::from_secs(60);

/// A reason to repeat the authorization check, never authority to act.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BrowserWait {
    Ready,
    Removals,
    SharedRow,
}

tokio::task_local! {
    /// The answer just received by an in-call consent handler. It was saved while
    /// the queue was read. If the queue is unread again since, that call may still
    /// proceed under its answer, but a later call cannot reuse the saved row.
    pub static IN_CALL_ANSWER: String;
    /// Set around the first browser dispatch. It must release its exclusive
    /// access to the browser session before waiting for either startup check.
    pub static BROWSER_GRANT_GATED: std::cell::Cell<BrowserWait>;
}

/// A consent-card answer that grants a permission waits until the removal queue is empty
/// and no delivered removal remains unfinished.
/// Ability access is withdrawn separately from Settings, not via permissions.revoke.
pub struct FirstDrain {
    state: watch::Sender<DrainState>,
    /// The last removal that couldn't be finished. It comes again and again, and the
    /// drain doesn't end before it.
    held_by: Mutex<Option<Unfinished>>,
    marks: Mutex<mark::Marks>,
    queue_unavailable: AtomicBool,
}

/// See [`FirstDrain::unread`].
pub struct Unread(watch::Receiver<DrainState>);

impl Unread {
    /// Whether the queue of removals wasn't read to its end at any moment since. Then a
    /// store that refused to write a permission meant "not yet".
    pub fn was_unread(&self) -> bool {
        self.0.has_changed().unwrap_or(true) || *self.0.borrow() != DrainState::Ready
    }
}

struct Unfinished {
    revoke_id: String,
    why: Why,
}

enum Why {
    /// The permission is removed, but Mail still has an email that it let go.
    EmailOutstanding,
    /// What happened to a removal of a shared permission.
    Shared(Problem),
    NotSaved,
}

#[cfg(any(
    mail_command_worker,
    all(any(test, permission_fixtures), any_app_commands_reviewed)
))]
pub struct ReadyForMail<'a> {
    _state: watch::Ref<'a, DrainState>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DrainState {
    Ready,
    Draining(Instant),
    Unapplied(Instant),
}

impl Default for FirstDrain {
    fn default() -> Self {
        Self {
            state: watch::channel(DrainState::Ready).0,
            held_by: Mutex::default(),
            marks: Mutex::default(),
            queue_unavailable: AtomicBool::default(),
        }
    }
}

impl FirstDrain {
    pub fn production() -> Self {
        Self::with_marks(mark::Marks::production())
    }

    fn with_marks(marks: mark::Marks) -> Self {
        let state = if marks.blocking() {
            DrainState::Unapplied(Instant::now())
        } else {
            DrainState::Ready
        };
        Self {
            state: watch::channel(state).0,
            marks: Mutex::new(marks),
            held_by: Mutex::default(),
            queue_unavailable: AtomicBool::default(),
        }
    }

    pub fn ready(&self) -> bool {
        *self.state.borrow() == DrainState::Ready
    }

    pub(crate) fn while_checking_ready<T>(&self, check: impl FnOnce(bool) -> T) -> T {
        let state = self.state.borrow();
        check(*state == DrainState::Ready)
    }

    #[cfg(any(
        mail_command_worker,
        all(any(test, permission_fixtures), any_app_commands_reviewed)
    ))]
    pub fn hold_ready_for_mail(&self) -> Option<ReadyForMail<'_>> {
        let state = self.state.borrow();
        (*state == DrainState::Ready).then_some(ReadyForMail { _state: state })
    }

    pub fn begin(&self) {
        self.state.send_if_modified(|state| {
            if *state != DrainState::Ready {
                return false;
            }
            *state = DrainState::Draining(Instant::now());
            true
        });
    }

    pub async fn wait(&self) {
        let mut state = self.state.subscribe();
        let _ = tokio::time::timeout(
            STARTUP_WAIT,
            state.wait_for(|state| !matches!(state, DrainState::Draining(_))),
        )
        .await;
    }

    /// Note the present state before a permission is written, for [`Unread::was_unread`].
    pub fn unread(&self) -> Unread {
        Unread(self.state.subscribe())
    }

    /// Resolves when no removal waits any more, however long that takes.
    pub async fn until_ready(&self) {
        let mut state = self.state.subscribe();
        let _ = state.wait_for(|state| *state == DrainState::Ready).await;
    }

    pub fn draining(&self) -> bool {
        matches!(*self.state.borrow(), DrainState::Draining(_))
    }

    fn finish(&self) {
        self.state.send_replace(DrainState::Ready);
        *self.held_by() = None;
    }

    fn marks(&self) -> std::sync::MutexGuard<'_, mark::Marks> {
        self.marks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn check_queue(&self, now: u64) -> bool {
        self.draining()
            || self
                .marks()
                .time_until_check(now)
                .is_some_and(|wait| wait.is_zero())
    }

    async fn wait_until_mark_check(&self, now: u64) {
        let delay = self.marks().time_until_check(now);
        if let Some(delay) = delay {
            // Recheck the wall clock in case it changed while the reader waited.
            tokio::time::sleep(delay.min(Duration::from_secs(60 * 60))).await;
        } else {
            std::future::pending::<()>().await;
        }
    }

    fn remove_mark(&self, id: &str) -> BusResult<()> {
        let mut marks = self.marks();
        marks.clear_applied(id).map_err(|_| ())?;
        if !marks.blocking() {
            self.state.send_if_modified(|state| {
                let DrainState::Unapplied(since) = *state else {
                    return false;
                };
                // Matching redelivery clears the mark, but other removals may
                // still be waiting in the same queue.
                *state = DrainState::Draining(since);
                true
            });
        }
        Ok(())
    }

    fn finish_reading(&self, now: u64) -> BusResult<bool> {
        let mut marks = self.marks();
        marks.clear_after_reading(now).map_err(|_| ())?;
        if marks.blocking() || self.held_by().is_some() {
            return Ok(false);
        }
        self.finish();
        Ok(true)
    }

    fn held_by(&self) -> std::sync::MutexGuard<'_, Option<Unfinished>> {
        self.held_by.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn unfinished(&self, revoke_id: &str, why: Why) {
        // A delivered removal still needs to take effect. A reader disconnect on its own
        // doesn't tell us about any removal and doesn't close admission again.
        self.begin();
        *self.held_by() = Some(Unfinished {
            revoke_id: revoke_id.to_owned(),
            why,
        });
    }

    /// This removal has worked. What is known about another one stays.
    fn finished(&self, revoke_id: &str) {
        self.held_by()
            .take_if(|unfinished| unfinished.revoke_id == revoke_id);
    }

    /// What health says, to operators and to the person, while no permission from a card is
    /// used, because a removal that has to come first isn't finished.
    pub fn health_message(&self) -> Option<(String, Sentence)> {
        let fallback = self
            .blocked_for_long()
            .map(|sentence| (sentence.text().to_owned(), sentence));
        if matches!(*self.state.borrow(), DrainState::Unapplied(_)) {
            return fallback;
        }
        let held_by = self.held_by();
        let Some(unfinished) = held_by.as_ref() else {
            return fallback;
        };
        Some(match &unfinished.why {
            Why::EmailOutstanding => ("What you allowed on cards doesn't count yet, because Apple Mail is still being handed an email under a permission that you have revoked since. This ends by itself once Mail has answered. If it lasts longer than a few minutes, quit Mail and open it again.".to_owned(), Sentence::EmailStillHandedOver),
            Why::Shared(why) => (format!(
                "What you allowed on cards doesn't count yet, because a permission shared between your computers has to be revoked first, and that isn't finished. {}",
                why.message()
            ), sentence_of(why)),
            Why::NotSaved => return fallback,
        })
    }

    /// Every start has the same state for a moment, and nobody notices that.
    fn blocked_for_long(&self) -> Option<Sentence> {
        let state = *self.state.borrow();
        let since = match state {
            DrainState::Ready => return None,
            DrainState::Draining(since) | DrainState::Unapplied(since) => since,
        };
        if since.elapsed() <= HEALTH_WAIT {
            return None;
        }
        Some(if matches!(state, DrainState::Unapplied(_)) {
            Sentence::RemovalNewer
        } else if self.queue_unavailable.load(Relaxed) {
            Sentence::RemovalsUnreachable
        } else if self.held_by().is_some() {
            Sentence::RemovalNotSaved
        } else {
            Sentence::RemovalsStillChecked
        })
    }

    fn unapplied(&self, id: Option<String>, now: u64) -> BusResult<()> {
        self.state.send_if_modified(|state| {
            let since = match *state {
                DrainState::Unapplied(_) => return false,
                DrainState::Draining(since) => since,
                DrainState::Ready => Instant::now(),
            };
            *state = DrainState::Unapplied(since);
            true
        });
        self.marks().note(id, now).map_err(|_| ())
    }
}

#[derive(Deserialize)]
struct Revoke {
    revoke_id: String,
    module: String,
    grant_id: String,
    requested_at_ms: u64,
    /// Only the exact string "device" says the person passed the device
    /// check. Any other value, including `"Device"` or `true`, counts as absent
    /// and still applies the revoke, so it keeps a "Don't allow" rule rather
    /// than failing to decode.
    #[serde(default, deserialize_with = "device_check")]
    check: email_rules::DenialCheck,
    /// The person removed a shared permission on all of their computers.
    /// Without it a removal counts on this computer only.
    #[serde(default)]
    fleet: Option<Everywhere>,
}

/// The exact permission that the person reviewed. A scope that this version
/// doesn't know makes the whole event unreadable.
#[derive(Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
enum Everywhere {
    AllComputers { grant_id: String, row_key: String },
}

fn device_check<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<email_rules::DenialCheck, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(if value == "device" {
        email_rules::DenialCheck::Device
    } else {
        email_rules::DenialCheck::Absent
    })
}

impl Revoke {
    fn decode(body: &[u8]) -> Option<Self> {
        let event: Self = serde_json::from_slice(body).ok()?;
        (event.module == "cerebellum" && !event.revoke_id.is_empty() && !event.grant_id.is_empty())
            .then_some(event)
    }
}

#[derive(Debug, Serialize)]
struct Confirmation {
    revoke_id: String,
    grant_id: String,
    outcome: RevokeOutcome,
    applied_at_ms: u64,
    /// The signed removal that goes to the other computers. Approvals looks it up, so
    /// it's only ever one that was really written. Without it, for example because this
    /// computer is in no group and doesn't have the permission, Approvals says that the
    /// removal elsewhere isn't confirmed, and a later request can still bring one. An
    /// error instead would close the request for good.
    #[serde(skip_serializing_if = "Option::is_none")]
    fleet_revoke: Option<RemovalRecord>,
}

type BusResult<T> = Result<T, ()>;
type BusFuture<'a, T> = Pin<Box<dyn Future<Output = BusResult<T>> + Send + 'a>>;
type OpenReader<'a> = Pin<Box<dyn Future<Output = Result<Box<dyn Reader>, Failure>> + Send + 'a>>;

enum Failure {
    Connection,
    Reader,
    Application,
}

#[derive(Debug, PartialEq, Eq)]
enum ReadError {
    Transport,
    Application,
}

impl From<()> for ReadError {
    fn from((): ()) -> Self {
        Self::Transport
    }
}

trait Transport: Send + Sync {
    fn open(&self, deadline: Instant) -> OpenReader<'_>;
}

trait Reader: Send {
    fn failure(&self) -> Failure {
        Failure::Reader
    }
    fn empty(&mut self) -> BusFuture<'_, bool>;
    fn next(&mut self) -> BusFuture<'_, Box<dyn Delivery>>;
    fn confirm<'a>(&'a mut self, confirmation: &'a Confirmation) -> BusFuture<'a, ()>;
}

trait Delivery: Send + Sync {
    /// Only a valid revoke on the exact subject can be applied.
    fn revoke(&self) -> Option<Revoke>;
    fn unread_id(&self) -> Option<String> {
        None
    }
    fn ack(&self) -> BusFuture<'_, ()>;
    fn term(&self) -> BusFuture<'_, ()>;
}

#[derive(Default)]
struct Gauges {
    drained: AtomicU64,
    confirmed: AtomicU64,
    failures: AtomicU64,
    invalid: AtomicU64,
}

static GAUGES: Gauges = Gauges {
    drained: AtomicU64::new(0),
    confirmed: AtomicU64::new(0),
    failures: AtomicU64::new(0),
    invalid: AtomicU64::new(0),
};

pub fn insert_health(metrics: &mut serde_json::Map<String, serde_json::Value>) {
    for (name, count) in [
        ("grantRevokesFirstDrainCompleted", &GAUGES.drained),
        ("grantRevokesConfirmed", &GAUGES.confirmed),
        ("grantRevokesFailed", &GAUGES.failures),
        ("grantRevokesInvalid", &GAUGES.invalid),
    ] {
        metrics.insert(name.into(), count.load(Relaxed).into());
    }
}

async fn bounded<T>(future: impl Future<Output = BusResult<T>>) -> BusResult<T> {
    tokio::time::timeout(BUS_DEADLINE, future)
        .await
        .map_err(|_| ())?
}

/// The reader borrows these once, even across reconnects. The module updates
/// each store in place. If it ever swaps a store, the reader must follow it.
#[derive(Clone, Copy)]
pub struct Stores<'a> {
    pub agents: &'a AgentGrants,
    pub abilities: Option<&'a crate::ability_grants::AbilityGrants>,
    pub mail: &'a email_rules::Store,
    pub computers: &'a ComputerGrants,
    pub lease_clock: &'a SystemClock,
}

async fn run(transport: impl Transport, stores: Stores<'_>, gauges: &Gauges) {
    let drain = &stores.agents.revoke_drain;
    let mut backoff = INITIAL_BACKOFF;
    let mut reader = None;
    loop {
        let step = async {
            if reader.is_none() {
                reader = Some(transport.open(Instant::now() + BUS_DEADLINE).await?);
            }
            let reader = reader.as_mut().expect("opened").as_mut();
            read_one(reader, stores, gauges)
                .await
                .map_err(|error| match error {
                    ReadError::Transport => reader.failure(),
                    ReadError::Application => Failure::Application,
                })
        };
        match step.await {
            Ok(()) => backoff = INITIAL_BACKOFF,
            Err(Failure::Application) => {
                // This delivery stays unacknowledged. The pull consumer allows
                // more than one outstanding delivery, so the same reader can
                // receive later removals before this one comes again.
                gauges.failures.fetch_add(1, Relaxed);
                tokio::time::sleep(INITIAL_BACKOFF).await;
            }
            Err(error) => {
                drain.queue_unavailable.store(true, Relaxed);
                if matches!(error, Failure::Reader) {
                    gauges.failures.fetch_add(1, Relaxed);
                }
                reader = None;
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
    }
}

/// Ending the read with an error keeps the event unacknowledged, so the server
/// delivers it again.
async fn settled(drain: Drain) -> BusResult<()> {
    match drain.wait().await {
        Settlement::Settled => Ok(()),
        Settlement::Unsettled => Err(()),
    }
}

async fn read_queue(
    reader: &mut dyn Reader,
    drain: &FirstDrain,
    handoffs: &Registry,
    now_ms: impl Fn() -> u64,
    gauges: &Gauges,
) -> Result<(), ReadError> {
    // An empty server count is stronger than a local read timeout: a revoke
    // awaiting redelivery is still outstanding even when none arrives now.
    let empty = if drain.check_queue(now_ms()) {
        let empty = bounded(reader.empty()).await?;
        drain.queue_unavailable.store(false, Relaxed);
        empty
    } else {
        false
    };
    if empty {
        // Starting the revoke drain closes admission for covered Send calls.
        // Reopen admission only after the already-admitted sends have settled.
        // If one hasn't, keep admission closed and check again after the backoff.
        settled(handoffs.covered())
            .await
            .map_err(|_| ReadError::Application)?;
        if drain
            .finish_reading(now_ms())
            .map_err(|_| ReadError::Application)?
        {
            gauges.drained.fetch_add(1, Relaxed);
        }
    }
    Ok(())
}

async fn read_one(
    reader: &mut dyn Reader,
    stores: Stores<'_>,
    gauges: &Gauges,
) -> Result<(), ReadError> {
    let store = stores.agents;
    let handoffs = &stores.mail.handoffs;
    read_queue(
        reader,
        &store.revoke_drain,
        handoffs,
        || store.now_ms(),
        gauges,
    )
    .await?;
    if let Some(done) = store.unconfirmed_removal() {
        // As for a request that is answered at once: nobody hears that the permission is
        // gone while Mail still has an email that it let go.
        if !store.withdrawn_sends_ended().await {
            return Err(ReadError::Application);
        }
        bounded(reader.confirm(&Confirmation {
            revoke_id: done.revoke_id.clone(),
            grant_id: done.row_id,
            outcome: RevokeOutcome::Revoked,
            applied_at_ms: store.now_ms(),
            fleet_revoke: Some(done.record),
        }))
        .await?;
        store.removal_confirmed(&done.revoke_id);
        gauges.confirmed.fetch_add(1, Relaxed);
        return Ok(());
    }
    let now = store.now_ms();
    let delivery = if store.revoke_drain.check_queue(now) {
        // EventReader::next waits across empty pulls. Poll the server counts
        // again if the last acknowledgement has settled but no event follows it.
        let Ok(delivery) = tokio::time::timeout(STARTUP_READ_WINDOW, reader.next()).await else {
            return Ok(());
        };
        delivery?
    } else {
        tokio::select! {
            delivery = reader.next() => delivery?,
            () = store.removal_carried_out() => return Ok(()),
            () = store.revoke_drain.wait_until_mark_check(now) => return Ok(()),
        }
    };
    let Some(event) = delivery.revoke() else {
        gauges.invalid.fetch_add(1, Relaxed);
        let unread_id = delivery.unread_id();
        let can_redeliver = unread_id.is_some();
        store
            .revoke_drain
            .unapplied(unread_id, store.now_ms())
            .map_err(|_| ReadError::Application)?;
        // A malformed delivery cannot identify which agent lost access. Leave it
        // to be delivered again while any covered send is still outstanding.
        settled(handoffs.covered())
            .await
            .map_err(|_| ReadError::Application)?;
        // A later build can apply an identified removal when it comes again.
        // The pull consumer can deliver others without waiting for this ack.
        if can_redeliver {
            return Ok(());
        }
        // An event with no readable identifier cannot be matched to a removal.
        return bounded(delivery.term()).await.map_err(Into::into);
    };
    let (outcome, fleet_revoke) = match &event.fleet {
        Some(Everywhere::AllComputers { grant_id, row_key }) => {
            let asked_ms = event.requested_at_ms;
            let older =
                store.remove_answers_older_than_shared(&event.grant_id, Some(row_key), asked_ms);
            if older.is_err() {
                store
                    .revoke_drain
                    .unfinished(&event.revoke_id, Why::NotSaved);
                return Err(ReadError::Application);
            }
            // A repeated event gets the record of the first one.
            let request = EverywhereRequest {
                revoke_id: &event.revoke_id,
                grant_id,
                row_key,
                row_id: &event.grant_id,
            };
            match store.remove_shared_everywhere(request).await {
                // The other computers hear of it only when this one is back in their group.
                // The file has the request now, so it needn't come again and holds up no other
                // one. Its confirmation is sent from the file, see above. Until then the
                // person reads that the removal is pending.
                Ok((true, None)) => {
                    store
                        .revoke_drain
                        .remove_mark(&event.revoke_id)
                        .map_err(|_| ReadError::Application)?;
                    store.revoke_drain.finished(&event.revoke_id);
                    return bounded(delivery.ack()).await.map_err(Into::into);
                }
                Ok((true, record)) => (RevokeOutcome::Revoked, record),
                Ok((false, record)) => (RevokeOutcome::NotFound, record),
                // Nothing was removed, so there is nothing to say about the others.
                Err(Problem::LiftRequired) => (RevokeOutcome::CheckRequired, None),
                Err(problem) => {
                    let why = match problem {
                        Problem::SendOutstanding => Why::EmailOutstanding,
                        problem => Why::Shared(problem),
                    };
                    store.revoke_drain.unfinished(&event.revoke_id, why);
                    return Err(ReadError::Application);
                }
            }
        }
        None => {
            #[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
            let standing = crate::ability_grants::standing_rules::is_rule_id(&event.grant_id);
            #[cfg(not(any(test, permission_fixtures, organizer_changes_reviewed)))]
            let standing = false;
            let revoked = if standing {
                #[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
                {
                    use crate::ability_grants::{
                        organizer::WithdrawalSettlement, standing_rules::Removal,
                    };
                    match stores
                        .abilities
                        .ok_or(StoreError::StandingRules)
                        .and_then(|store| {
                            store
                                .remove_standing_rule(&event.grant_id, || true)
                                .map_err(|_| StoreError::StandingRules)
                        }) {
                        Ok((removal, drain)) => {
                            if drain.wait().await == WithdrawalSettlement::Unsettled {
                                Err(StoreError::ChangeOutstanding)
                            } else {
                                Ok((
                                    match removal {
                                        Removal::NotFound => RevokeOutcome::NotFound,
                                        Removal::Removed
                                        | Removal::AllRemoved
                                        | Removal::RemovedEarlier => RevokeOutcome::Revoked,
                                    },
                                    false,
                                ))
                            }
                        }
                        Err(error) => Err(error),
                    }
                }
                #[cfg(not(any(test, permission_fixtures, organizer_changes_reviewed)))]
                unreachable!("organizer changes are not compiled in")
            } else {
                revoke(
                    store,
                    stores.mail,
                    stores.computers,
                    stores.lease_clock,
                    &event.grant_id,
                    Some(event.requested_at_ms),
                    event.check,
                )
                .await
            };
            match revoked {
                Ok((outcome, _)) => (outcome, None),
                // The "Don't allow" stays until a device of the person lifts it. The
                // request would come again for ever if it weren't answered.
                Err(StoreError::Shared(Problem::LiftRequired)) => {
                    (RevokeOutcome::CheckRequired, None)
                }
                Err(StoreError::Shared(problem)) => {
                    let why = Why::Shared(problem);
                    store.revoke_drain.unfinished(&event.revoke_id, why);
                    return Err(ReadError::Application);
                }
                Err(StoreError::HandoffOutstanding) => {
                    let why = Why::EmailOutstanding;
                    store.revoke_drain.unfinished(&event.revoke_id, why);
                    return Err(ReadError::Application);
                }
                Err(_) => {
                    store
                        .revoke_drain
                        .unfinished(&event.revoke_id, Why::NotSaved);
                    return Err(ReadError::Application);
                }
            }
        }
    };
    if matches!(outcome, RevokeOutcome::Revoked | RevokeOutcome::NotFound) {
        store
            .revoke_drain
            .remove_mark(&event.revoke_id)
            .map_err(|_| ReadError::Application)?;
    }
    store.revoke_drain.finished(&event.revoke_id);
    let confirmation = Confirmation {
        revoke_id: event.revoke_id,
        grant_id: event.grant_id,
        outcome,
        applied_at_ms: store.now_ms(),
        fleet_revoke,
    };
    bounded(reader.confirm(&confirmation)).await?;
    if event.fleet.is_some() {
        // It can have been carried out just before the same request came again.
        store.removal_confirmed(&confirmation.revoke_id);
    }
    bounded(delivery.ack()).await?;
    gauges.confirmed.fetch_add(1, Relaxed);
    Ok(())
}
