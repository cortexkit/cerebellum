//! Durable withdrawal of the rows served by `permissions.list`.

use std::{
    future::Future,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Mutex, PoisonError,
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::{sync::watch, time::Instant};

use crate::{
    email_rules,
    fleet_permissions::{sentence_of, EverywhereRequest, Problem, RemovalRecord, NOT_SAVED},
    health_sentences::Sentence,
    mail_handoffs::{Drain, Settlement},
    permissions, Planes,
};

mod transport;
#[cfg(not(test))]
pub(crate) use transport::start;
#[cfg(all(test, app_commands_reviewed))]
pub(crate) mod mail_test_feed;
#[cfg(test)]
pub(crate) mod tests;

pub(crate) const CAPABILITY: &str = "grant-revoke/v1";
/// The reader also understands a removal on all of the person's computers.
pub(crate) const EVERYWHERE_CAPABILITY: &str = "grant-revoke-fleet/v1";
const STARTUP_WAIT: Duration = Duration::from_secs(2);
const INITIAL_BACKOFF: Duration = Duration::from_millis(200);
const MAX_BACKOFF: Duration = Duration::from_secs(10);
const BUS_DEADLINE: Duration = Duration::from_secs(5);
const STARTUP_READ_WINDOW: Duration = Duration::from_millis(250);

tokio::task_local! {
    /// The answer just received by an in-call consent handler. That call may
    /// proceed under its answer, but a later call cannot reuse the saved row.
    pub(crate) static IN_CALL_ANSWER: String;
    /// Set around the first browser dispatch. It must release its exclusive
    /// access to the browser session before waiting for a revoke drain.
    pub(crate) static BROWSER_GRANT_GATED: std::cell::Cell<bool>;
}

/// Only permissions.list grants given by a person's answer to a consent card
/// wait for the durable reader to finish its startup drain.
/// Ability access is withdrawn separately from Settings, not via permissions.revoke.
pub(crate) struct FirstDrain {
    state: watch::Sender<DrainState>,
    /// The last removal that couldn't be finished. It comes again and again, and the
    /// drain doesn't end before it.
    held_by: Mutex<Option<Unfinished>>,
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
}

#[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
pub(crate) struct ReadyForMail<'a> {
    _state: watch::Ref<'a, DrainState>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DrainState {
    Ready,
    Draining,
    Unapplied,
}

impl Default for FirstDrain {
    fn default() -> Self {
        Self {
            state: watch::channel(DrainState::Ready).0,
            held_by: Mutex::default(),
        }
    }
}

impl FirstDrain {
    pub(crate) fn ready(&self) -> bool {
        *self.state.borrow() == DrainState::Ready
    }

    pub(crate) fn while_checking_ready<T>(&self, check: impl FnOnce(bool) -> T) -> T {
        let state = self.state.borrow();
        check(*state == DrainState::Ready)
    }

    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    pub(crate) fn hold_ready_for_mail(&self) -> Option<ReadyForMail<'_>> {
        let state = self.state.borrow();
        (*state == DrainState::Ready).then_some(ReadyForMail { _state: state })
    }

    pub(crate) fn begin(&self) {
        self.state.send_if_modified(|state| {
            if *state != DrainState::Ready {
                return false;
            }
            *state = DrainState::Draining;
            true
        });
    }

    pub(crate) async fn wait(&self) {
        let mut state = self.state.subscribe();
        let _ = tokio::time::timeout(
            STARTUP_WAIT,
            state.wait_for(|state| *state != DrainState::Draining),
        )
        .await;
    }

    pub(crate) fn draining(&self) -> bool {
        *self.state.borrow() == DrainState::Draining
    }

    fn finish(&self) {
        self.state.send_replace(DrainState::Ready);
        *self.held_by() = None;
    }

    fn held_by(&self) -> std::sync::MutexGuard<'_, Option<Unfinished>> {
        self.held_by.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn unfinished(&self, revoke_id: &str, why: Why) {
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
    /// used, because a removal that has to come first isn't finished. After that, only that
    /// a removal of a shared permission couldn't be saved.
    pub(crate) fn health_message(&self) -> Option<(String, Sentence)> {
        let held_by = self.held_by();
        let unfinished = held_by.as_ref()?;
        if !self.draining() {
            return matches!(unfinished.why, Why::Shared(Problem::NotSaved))
                .then(|| (NOT_SAVED.to_owned(), Sentence::ChangeNotSaved));
        }
        Some(match &unfinished.why {
            Why::EmailOutstanding => ("What you allowed on cards doesn't count yet, because Apple Mail is still being handed an email under a permission that you have removed since. This ends by itself once Mail has answered. If it lasts longer than a few minutes, quit Mail and open it again.".to_owned(), Sentence::EmailStillHandedOver),
            Why::Shared(why) => (format!(
                "What you allowed on cards doesn't count yet, because a removal of a permission shared between your computers comes first and isn't finished. {}",
                why.message()
            ), sentence_of(why)),
        })
    }

    fn unapplied(&self) {
        self.state.send_replace(DrainState::Unapplied);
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
    outcome: permissions::RevokeOutcome,
    applied_at_ms: u64,
    /// What a removal on all computers means for the others.
    #[serde(flatten)]
    for_the_others: Option<ForTheOthers>,
}

/// Every confirmation that a permission is removed on all computers has one of these two
/// members. Without either, Approvals takes the answer for one of an older version that
/// doesn't know such removals.
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum ForTheOthers {
    /// The signed removal that goes to the other computers. Approvals looks it up, so it's
    /// only ever one that was really written.
    FleetRevoke(RemovalRecord),
    /// No removal goes to them.
    FleetError { code: &'static str },
}

/// No removal names the permission, and none can ever be written here, for example because
/// this computer is in no group and doesn't have the permission. Approvals uses the same word.
const NO_REMOVAL_RECORD: ForTheOthers = ForTheOthers::FleetError {
    code: "no_removal_record",
};

type BusResult<T> = Result<T, ()>;
type BusFuture<'a, T> = Pin<Box<dyn Future<Output = BusResult<T>> + Send + 'a>>;
type OpenReader<'a> = Pin<Box<dyn Future<Output = Result<Box<dyn Reader>, Failure>> + Send + 'a>>;

enum Failure {
    Connection,
    Reader,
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

pub(crate) fn insert_health(metrics: &mut serde_json::Map<String, serde_json::Value>) {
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

async fn run(transport: impl Transport, planes: Planes, gauges: &Gauges) {
    let mut backoff = INITIAL_BACKOFF;
    let mut reader = None;
    loop {
        let step = async {
            if reader.is_none() {
                reader = Some(transport.open(Instant::now() + BUS_DEADLINE).await?);
            }
            let reader = reader.as_mut().expect("opened").as_mut();
            read_one(reader, &planes, gauges)
                .await
                .map_err(|()| reader.failure())
        };
        match step.await {
            Ok(()) => backoff = INITIAL_BACKOFF,
            Err(error) => {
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

async fn read_one(reader: &mut dyn Reader, planes: &Planes, gauges: &Gauges) -> BusResult<()> {
    let store = planes.management.agent_grants();
    let handoffs = &planes.management.email_rules.handoffs;
    // An empty server count is stronger than a local read timeout: a revoke
    // awaiting redelivery is still outstanding even when none arrives now.
    if store.revoke_drain.draining() && bounded(reader.empty()).await? {
        // Starting the revoke drain closes admission for covered Send calls.
        // Reopen admission only after the already-admitted sends have settled.
        // If one hasn't, keep admission closed and check again after the backoff.
        settled(handoffs.covered()).await?;
        store.revoke_drain.finish();
        gauges.drained.fetch_add(1, Relaxed);
    }
    if let Some(done) = store.unconfirmed_removal() {
        // As for a request that is answered at once: nobody hears that the permission is
        // gone while Mail still has an email that it let go.
        if !store.withdrawn_sends_ended().await {
            return Err(());
        }
        bounded(reader.confirm(&Confirmation {
            revoke_id: done.revoke_id.clone(),
            grant_id: done.row_id,
            outcome: permissions::RevokeOutcome::Revoked,
            applied_at_ms: store.now_ms(),
            for_the_others: Some(ForTheOthers::FleetRevoke(done.record)),
        }))
        .await?;
        store.removal_confirmed(&done.revoke_id);
        gauges.confirmed.fetch_add(1, Relaxed);
        return Ok(());
    }
    let delivery = if store.revoke_drain.draining() {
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
        }
    };
    let Some(event) = delivery.revoke() else {
        gauges.invalid.fetch_add(1, Relaxed);
        store.revoke_drain.unapplied();
        // A malformed delivery cannot identify which agent lost access. Leave it
        // to be delivered again while any covered send is still outstanding.
        settled(handoffs.covered()).await?;
        // Terminate to make progress on valid records, but don't reopen the
        // gate: the malformed record could have revoked a remembered grant.
        return bounded(delivery.term()).await;
    };
    let (outcome, for_the_others) = match &event.fleet {
        Some(Everywhere::AllComputers { grant_id, row_key }) => {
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
                    store.revoke_drain.finished(&event.revoke_id);
                    return bounded(delivery.ack()).await;
                }
                Ok((true, Some(record))) => (
                    permissions::RevokeOutcome::Revoked,
                    Some(ForTheOthers::FleetRevoke(record)),
                ),
                Ok((false, record)) => (
                    permissions::RevokeOutcome::NotFound,
                    Some(record.map_or(NO_REMOVAL_RECORD, ForTheOthers::FleetRevoke)),
                ),
                // Nothing was removed, so there is nothing to say about the others.
                Err(Problem::LiftRequired) => (permissions::RevokeOutcome::CheckRequired, None),
                Err(problem) => {
                    let why = match problem {
                        Problem::SendOutstanding => Why::EmailOutstanding,
                        problem => Why::Shared(problem),
                    };
                    store.revoke_drain.unfinished(&event.revoke_id, why);
                    return Err(());
                }
            }
        }
        None => {
            let revoked = permissions::revoke(
                planes,
                &event.grant_id,
                Some(event.requested_at_ms),
                event.check,
            );
            match revoked.await {
                Ok((outcome, _)) => (outcome, None),
                // The "Don't allow" stays until a device of the person lifts it. The
                // request would come again for ever if it weren't answered.
                Err(permissions::StoreError::Shared(Problem::LiftRequired)) => {
                    (permissions::RevokeOutcome::CheckRequired, None)
                }
                Err(permissions::StoreError::Shared(problem)) => {
                    let why = Why::Shared(problem);
                    store.revoke_drain.unfinished(&event.revoke_id, why);
                    return Err(());
                }
                Err(permissions::StoreError::HandoffOutstanding) => {
                    let why = Why::EmailOutstanding;
                    store.revoke_drain.unfinished(&event.revoke_id, why);
                    return Err(());
                }
                Err(_) => return Err(()),
            }
        }
    };
    store.revoke_drain.finished(&event.revoke_id);
    let confirmation = Confirmation {
        revoke_id: event.revoke_id,
        grant_id: event.grant_id,
        outcome,
        applied_at_ms: store.now_ms(),
        for_the_others,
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
