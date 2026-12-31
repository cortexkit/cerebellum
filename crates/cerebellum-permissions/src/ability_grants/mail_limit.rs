//! Local evidence for enforcing the registry's Apple Mail limits.

mod admission;
mod delivery;
pub mod disk;
mod disk_files;
mod drain;
mod limits_file;
mod list_mark;
mod offline;
mod registry;
pub mod replies;
pub use list_mark::MailListMark;

#[cfg(test)]
mod tests;

pub(in crate::ability_grants) use disk::Disk;
pub use registry::{
    AckCheck, CheckedAccess, ConfirmationWork, SentAck, Update, WatchLease, WatchStamp,
};
#[cfg(any(test, permission_fixtures, mail_source_reviewed))]
pub use registry::{AssignedAnswer, AssignedMail, AssignedRefusal, AssignmentRoute};

use std::{collections::BTreeMap, future::Future, num::NonZeroU64, pin::Pin, sync::Arc};

use cerebellum_ability::tokens::Token;
use tokio::{sync::Notify, time::Instant};

use super::{AbilityGrants, GuardRefusal, Reach, StoreError};
pub use crate::ability_catalog::reader::CHECK_READ_BUDGET;
pub use admission::{hold_cutoff, SettingsMailProof, REPLY_RESERVE};
pub(super) use admission::{left, ReadProof};
use delivery::DeliveryDecision;
pub use delivery::{ReleaseStep, ReplayHold, SafeReply};
#[cfg(any(mail_command_worker, test, permission_fixtures))]
pub use drain::CommandReservation;
pub use drain::Flight;
use drain::{CommandSettlement, Drain};
use replies::{Inventory, Residence};

const APPLE_MAIL: &str = "com.apple.mail";

pub fn broad(reach: &Reach) -> bool {
    reach
        .stores
        .iter()
        .any(|store| store == Token::Mail.as_str())
        || reach
            .app_commands
            .iter()
            .any(|command| command.app == APPLE_MAIL)
        || reach.apps.iter().any(|app| {
            app.macos
                .as_ref()
                .is_some_and(|mac| mac.bundle_id.eq_ignore_ascii_case(APPLE_MAIL))
        })
}

/// A fresh answer belongs to one owner and to the observations of one call.
/// Only this module can turn checked observations into a permit.
#[derive(Clone)]
pub struct Permit {
    owner: String,
    residence_revision: u64,
    restriction_revision: u64,
    retirement: u64,
    decision_generation: u64,
    generation: Arc<Drain>,
    disk: Option<disk::Proof>,
    watch: Option<WatchStamp>,
    offline: bool,
}

impl Permit {
    fn allows_closed_at(&self, stamp: WatchStamp) -> bool {
        self.offline && self.watch == Some(stamp)
    }
}

pub struct AdmittedCall {
    recorded: RecordedMail,
    current: std::sync::Mutex<Permit>,
    review_refresh: tokio::sync::Mutex<()>,
    _in_flight: Flight,
    pub(super) changed: Arc<Notify>,
    pub(super) cutoff: Instant,
}

/// A kept reply records the original owner, counters and call identity, but
/// does not keep the admission's in-flight hold.
#[derive(Clone)]
pub struct RecordedMail(Arc<CallFacts>);

struct CallFacts {
    permit: Permit,
    watch: Option<tokio::sync::watch::Receiver<WatchStamp>>,
    reply_watch: std::sync::Mutex<delivery::ReplyWatch>,
    decision: DeliveryDecision,
    command: std::sync::Mutex<CommandSettlement>,
}

impl RecordedMail {
    #[cfg(all(any(test, permission_fixtures), app_commands_reviewed, mail_reviewed))]
    pub fn command_write_for_test(&self) -> Option<bool> {
        self.0.command.lock().unwrap().write_seen_for_test()
    }

    pub fn command_record_finished(&self, written: bool) {
        let release = self.0.command.lock().unwrap().record_finished(written);
        if let Some(release) = release {
            release();
        }
    }

    pub(crate) fn command_worker_returned(&self, keyed: bool, release: drain::ReleaseAdmission) {
        let release = self
            .0
            .command
            .lock()
            .unwrap()
            .worker_returned(keyed, release);
        if let Some(release) = release {
            release();
        }
    }

    #[cfg(any(
        mail_command_worker,
        all(any(test, permission_fixtures), mail_reviewed)
    ))]
    pub fn command_native_returned(&self, reservation: CommandReservation) {
        self.0.command.lock().unwrap().native_returned(reservation);
    }
}

impl std::fmt::Debug for RecordedMail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordedMail").finish_non_exhaustive()
    }
}

impl AdmittedCall {
    pub(super) fn permit(&self) -> &Permit {
        &self.recorded.0.permit
    }

    pub fn recorded(&self) -> RecordedMail {
        self.recorded.clone()
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn in_flight_for_test(&self) -> usize {
        self.permit().generation.in_flight_for_test()
    }

    #[cfg(test)]
    pub(crate) fn latch_reply(&self, reply: SafeReply) -> SafeReply {
        self.recorded.choose_reply(reply)
    }

    #[cfg(test)]
    pub(crate) fn safe_reply(&self) -> Option<SafeReply> {
        self.recorded.safe_reply()
    }
}

pub type FreshAnswer<'a> = Pin<Box<dyn Future<Output = Result<Permit, GuardRefusal>> + Send + 'a>>;

/// The reader supplies the answer; callers never use a kept permit as a fresh one.
pub trait FreshAnswers: Send + Sync {
    fn answer<'a>(
        &'a self,
        store: &'a AbilityGrants,
        owner: &'a str,
        cutoff: Instant,
    ) -> FreshAnswer<'a>;

    #[cfg(any(test, permission_fixtures, mail_source_reviewed))]
    fn assigned<'a>(
        &'a self,
        _store: &'a AbilityGrants,
        _owner: &'a str,
        _cutoff: Instant,
    ) -> AssignedAnswer<'a> {
        Box::pin(async { Err(AssignedRefusal::Unknown { retryable: true }) })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Applied {
    revision: NonZeroU64,
    restricted: bool,
}

#[derive(Default)]
struct Owner {
    applied: Option<Applied>,
    highest: u64,
    residence_revision: u64,
    residence: Option<Residence>,
    // Lives only in this process: a restart has no observed residence, not a received "unknown".
    last_residence: Option<Residence>,
    residence_barrier: u64,
    #[cfg(any(test, permission_fixtures, mail_source_reviewed))]
    access_position: u64,
    elsewhere: bool,
    restriction_mark: u64,
    retirement: u64,
    decision_generation: u64,
    generation: Arc<Drain>,
    earlier: Vec<Arc<Drain>>,
    staged: Option<NonZeroU64>,
    confirmed: Option<(u64, Applied)>,
    signals: Vec<std::sync::Weak<Notify>>,
    offers: Vec<std::sync::Weak<super::turn_on::MailOfferEnd>>,
    #[cfg(any(test, permission_fixtures))]
    fixture: bool,
}

impl Owner {
    fn limited(&self) -> bool {
        self.applied.is_some_and(|decision| decision.restricted)
    }

    fn retire(&mut self) {
        self.retirement = self
            .retirement
            .checked_add(1)
            .expect("Mail retirement mark exhausted");
        for offer in self.offers.drain(..).filter_map(|offer| offer.upgrade()) {
            offer.retire();
        }
        self.signal();
    }

    fn restriction_changed(&mut self) {
        self.restriction_mark = self
            .restriction_mark
            .checked_add(1)
            .expect("Mail restriction mark exhausted");
        self.retire();
    }

    fn signal(&mut self) {
        self.signals.retain(|signal| {
            signal.upgrade().is_some_and(|signal| {
                signal.notify_waiters();
                true
            })
        });
    }

    fn apply(&mut self, decision: Applied) {
        if self.applied == Some(decision) {
            return;
        }
        self.earlier.push(std::mem::take(&mut self.generation));
        self.earlier.retain(|drain| !drain.clear());
        self.decision_generation = self
            .decision_generation
            .checked_add(1)
            .expect("Mail decision generation exhausted");
        self.applied = Some(decision);
        self.confirmed = None;
        self.staged = None;
    }
}

/// Access to this state requires the grant store's process lock. Dropping an
/// operation's hold does not: it can finish even during a grant-file write.
pub(super) struct Limits {
    owners: BTreeMap<String, Owner>,
    records: RecordOpen,
    disk: disk::View,
    observations: u64,
    watch: Option<tokio::sync::watch::Receiver<WatchStamp>>,
    seen_watch: WatchStamp,
    service_identified: bool,
    #[cfg(any(test, permission_fixtures, mail_source_reviewed))]
    service_machine: Option<Arc<str>>,
    inventory: Option<Arc<Inventory>>,
    lifts: BTreeMap<String, disk::Lift>,
    registry_work: Option<Arc<Notify>>,
    registry_write: Option<Arc<Notify>>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            owners: BTreeMap::new(),
            records: RecordOpen::Pending,
            disk: disk::View::default(),
            observations: 0,
            watch: None,
            seen_watch: WatchStamp::INITIAL,
            service_identified: false,
            #[cfg(any(test, permission_fixtures, mail_source_reviewed))]
            service_machine: None,
            inventory: None,
            lifts: BTreeMap::new(),
            registry_work: None,
            registry_write: None,
        }
    }
}

#[derive(Default, PartialEq, Eq)]
enum RecordOpen {
    #[default]
    Pending,
    Open,
    Failed,
}

impl Limits {
    pub(super) fn watch_receiver(&self) -> Option<tokio::sync::watch::Receiver<WatchStamp>> {
        self.watch.clone()
    }

    pub(super) fn watch_offer(&mut self, owner: &str, offer: &Arc<super::turn_on::MailOfferEnd>) {
        let state = self.owners.get_mut(owner).expect("checked Mail owner");
        state.offers.retain(|offer| offer.strong_count() > 0);
        state.offers.push(Arc::downgrade(offer));
    }

    pub(super) fn refusal(&self, owner: &str) -> GuardRefusal {
        if self.owners.get(owner).is_some_and(Owner::limited) {
            GuardRefusal::MailLimited
        } else {
            GuardRefusal::MailLimitUnknown {
                retryable: self.disk.fault().is_none()
                    && (self.watch.is_none() || self.service_identified)
                    && !self.owners.get(owner).is_some_and(|state| state.elsewhere),
            }
        }
    }

    /// Common final Mail check. No file or registry access belongs here.
    pub(super) fn check(&self, owner: &str, permit: &Permit) -> Result<(), GuardRefusal> {
        let watch = self.watch.as_ref().map(|watch| watch.borrow());
        self.check_at(owner, permit, watch.as_deref().copied())
    }

    fn check_at(
        &self,
        owner: &str,
        permit: &Permit,
        watch: Option<WatchStamp>,
    ) -> Result<(), GuardRefusal> {
        self.check_observation(owner, permit)?;
        if permit.watch == watch
            && watch.is_none_or(|stamp| stamp.open || permit.allows_closed_at(stamp))
            && self.disk.proof(owner) == permit.disk
            && (permit.disk.is_some() || self.fixture(owner))
        {
            Ok(())
        } else {
            Err(self.refusal(owner))
        }
    }

    fn fixture(&self, _owner: &str) -> bool {
        #[cfg(any(test, permission_fixtures))]
        if self.owners.get(_owner).is_some_and(|owner| owner.fixture) {
            return self.disk.unchecked();
        }
        false
    }

    fn check_observation(&self, owner: &str, permit: &Permit) -> Result<(), GuardRefusal> {
        if permit.owner == owner
            && self.owners.get(owner).is_some_and(|state| {
                !state.limited()
                    && state.staged.is_none()
                    && permit.watch.map(|stamp| stamp.hard_end)
                        == self.watch.as_ref().map(|_| self.seen_watch.hard_end)
                    && permit.retirement == state.retirement
                    && permit.residence_revision == state.residence_revision
                    && permit.restriction_revision == state.highest
                    && permit.restriction_revision
                        == state.applied.map_or(0, |row| row.revision.get())
                    && permit.decision_generation == state.decision_generation
                    && Arc::ptr_eq(&permit.generation, &state.generation)
            })
        {
            Ok(())
        } else {
            Err(self.refusal(owner))
        }
    }

    pub(super) fn admit(
        &mut self,
        permit: Permit,
        signal: &Arc<Notify>,
    ) -> Result<AdmittedCall, GuardRefusal> {
        self.admit_before(permit, signal, hold_cutoff(Instant::now(), None))
    }

    fn admit_before(
        &mut self,
        permit: Permit,
        signal: &Arc<Notify>,
        cutoff: Instant,
    ) -> Result<AdmittedCall, GuardRefusal> {
        let watch = self.watch.as_ref().map(|watch| watch.borrow());
        self.check_at(&permit.owner, &permit, watch.as_deref().copied())?;
        let state = self
            .owners
            .get_mut(&permit.owner)
            .expect("checked Mail owner");
        state.signals.retain(|signal| signal.strong_count() != 0);
        state.signals.push(Arc::downgrade(signal));
        Ok(AdmittedCall {
            _in_flight: state.generation.hold(),
            current: std::sync::Mutex::new(permit.clone()),
            review_refresh: tokio::sync::Mutex::new(()),
            recorded: RecordedMail(Arc::new(CallFacts {
                reply_watch: std::sync::Mutex::new(delivery::ReplyWatch::new(permit.watch)),
                permit,
                watch: self.watch.clone(),
                decision: DeliveryDecision::default(),
                command: Default::default(),
            })),
            changed: Arc::clone(signal),
            cutoff,
        })
    }

    pub(super) fn hold(&self, owner: &str, permit: &Permit) -> Result<Flight, GuardRefusal> {
        // A watch change must order against reservation, not just against a
        // check that returned before the flight was counted.
        let watch = self.watch.as_ref().map(|watch| watch.borrow());
        self.check_at(owner, permit, watch.as_deref().copied())?;
        Ok(permit.generation.hold())
    }

    #[cfg(any(mail_command_worker, test, permission_fixtures))]
    fn reserve_command(
        &self,
        owner: &str,
        permit: &Permit,
    ) -> Result<CommandReservation, GuardRefusal> {
        self.hold(owner, permit).map(CommandReservation::new)
    }

    /// An observed Mail limit can end work even if its revision is too old to
    /// replace the applied decision.
    fn observe_limit(&mut self, owner: &str, revision: NonZeroU64) {
        let state = self.owners.entry(owner.into()).or_default();
        let before = (state.highest, state.applied);
        state.restriction_changed();
        state.highest = state.highest.max(revision.get());
        if state
            .applied
            .is_none_or(|applied| revision >= applied.revision)
        {
            state.staged = None;
            state.apply(Applied {
                revision,
                restricted: true,
            });
        }
        if before != (state.highest, state.applied) {
            if let Some(work) = &self.registry_work {
                work.notify_one();
            }
            if let Some(write) = &self.registry_write {
                write.notify_one();
            }
        }
    }

    fn records_opened(&mut self, opened: bool) {
        if self.records == RecordOpen::Pending {
            self.records = if opened {
                RecordOpen::Open
            } else {
                RecordOpen::Failed
            };
            if let Some(work) = &self.registry_work {
                work.notify_one();
            }
        }
    }

    /// Check only whether local work has finished. Confirmation also needs a
    /// durable row, agreeing current registry answers and an authenticated
    /// connection to the registry.
    fn drained(&self, owner: &str, decision: Applied) -> bool {
        self.records == RecordOpen::Open
            && self.owners.get(owner).is_some_and(|state| {
                state.applied == Some(decision)
                    && state.highest == decision.revision.get()
                    && state.earlier.iter().all(|drain| drain.clear())
                    && (!decision.restricted || state.generation.clear())
            })
    }
}

impl AbilityGrants {
    /// Ask for one matching live answer, started by this request. A cached
    /// permissive verdict is not a substitute for a fresh answer.
    pub async fn fresh_mail_answer(
        &self,
        owner: &str,
        cutoff: Instant,
    ) -> Result<Permit, GuardRefusal> {
        if let Some(reader) = self.mail_answers.get().filter(|_| Instant::now() < cutoff) {
            let answer = tokio::time::timeout_at(cutoff, reader.answer(self, owner, cutoff)).await;
            if let Some(answer) = answer.ok().filter(|_| Instant::now() < cutoff) {
                return answer;
            }
        }
        Err(self.mail_refusal(owner))
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn observe_mail_limit(&self, owner: &str, revision: NonZeroU64) -> Result<(), StoreError> {
        self.lock()?.mail.observe_limit(owner, revision);
        Ok(())
    }

    pub fn mail_call_records_opened(&self, opened: bool) -> Result<(), StoreError> {
        self.lock()?.mail.records_opened(opened);
        Ok(())
    }

    /// One synthetic owner in an isolated test store. It uses the same fresh
    /// answer interface as the reader, without requiring a machine identity.
    #[cfg(any(test, permission_fixtures))]
    pub fn enable_unrestricted_mail_fixture(&self, owner: &str) {
        let mut state = self.lock().unwrap();
        state.mail.owners.entry(owner.into()).or_default().fixture = true;
        self.mail_answers.get_or_init(|| Box::new(FixtureAnswers));
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn admit_registry_test(&self, permit: Permit) -> Result<AdmittedCall, GuardRefusal> {
        self.lock()
            .unwrap()
            .mail
            .admit(permit, &Arc::new(Notify::new()))
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn reserve_mail_registry_test(
        &self,
        permit: &Permit,
    ) -> Result<CommandReservation, GuardRefusal> {
        self.lock()
            .unwrap()
            .mail
            .reserve_command(&permit.owner, permit)
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn mail_limit_drained_for_test(&self, owner: &str, revision: NonZeroU64) -> bool {
        self.lock().unwrap().mail.drained(
            owner,
            Applied {
                revision,
                restricted: true,
            },
        )
    }
}

impl Limits {
    /// Legacy synchronous entry points cannot ask the registry. Only a named
    /// fixture can supply an answer there; production stays closed.
    pub(super) fn entry_permit(&self, owner: &str) -> Result<Permit, GuardRefusal> {
        #[cfg(any(test, permission_fixtures))]
        if let Some(state) = self.owners.get(owner).filter(|state| state.fixture) {
            let permit = Permit {
                owner: owner.to_owned(),
                residence_revision: state.residence_revision,
                restriction_revision: 0,
                retirement: state.retirement,
                decision_generation: state.decision_generation,
                generation: Arc::clone(&state.generation),
                disk: self.disk.proof(owner),
                watch: None,
                offline: false,
            };
            self.check(owner, &permit)?;
            return Ok(permit);
        }
        Err(self.refusal(owner))
    }
}

#[cfg(any(test, permission_fixtures))]
struct FixtureAnswers;

#[cfg(any(test, permission_fixtures))]
impl FreshAnswers for FixtureAnswers {
    fn answer<'a>(
        &'a self,
        store: &'a AbilityGrants,
        owner: &'a str,
        cutoff: Instant,
    ) -> FreshAnswer<'a> {
        Box::pin(async move {
            // Another call can hold the store for a moment, so wait as the real
            // reader does, but not for as long: some tests never let go of it.
            let asked = std::time::Instant::now();
            loop {
                if let Some(state) = store.grants.try_lock() {
                    if Instant::now() >= cutoff || state.ended(owner) {
                        return Err(state.mail.refusal(owner));
                    }
                    return state.mail.entry_permit(owner);
                }
                if Instant::now() >= cutoff || asked.elapsed().as_secs() >= 2 {
                    return Err(GuardRefusal::MailLimitUnknown { retryable: true });
                }
                tokio::task::yield_now().await;
            }
        })
    }
}
