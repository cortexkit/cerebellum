//! Non-durable time evidence for temporary permissions.
//!
//! The leases kept here belong to websites, and to an app or the whole computer
//! as well. Those also end at their row's wall expiry, whichever comes first.
//!
//! A temporary website permission lasts 30 minutes from the moment this
//! computer accepted the person's answer, measured only on the suspend-
//! inclusive elapsed clock. Wall time never shortens, extends, or ends it:
//! the wall clock can be set forward or back at any time, and an answer's wall
//! stamp only orders answers and shows the person a time.

use super::publication::HeldPublications;
use super::{AgentGrant, AgentGrantStoreError, AgentGrants};
use crate::cingulate_client::answer_time::{
    in_the_same_run, thirty_minutes_left, Moment, THIRTY_MINUTES_MS,
};
use crate::fleet_permissions::{SignedPermission, SignedRow};
#[cfg(not(any(test, permission_fixtures)))]
use cerebellum_core::clock::MonotonicClock;
use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};

const NANOS_PER_MS: u64 = 1_000_000;

pub(crate) struct WebsiteTime {
    pub(crate) wall_ms: u64,
    uptime_ns: u64,
    epoch: Option<Arc<()>>,
    /// How many removals of permissions the store knew then.
    pub(crate) removals_known: u64,
}

impl WebsiteTime {
    pub(super) fn continuous(&self) -> bool {
        self.epoch.is_some()
    }

    /// This reading, to be saved with a card.
    pub(crate) fn moment(&self) -> Moment {
        Moment {
            uptime_ms: self
                .epoch
                .is_some()
                .then_some(self.uptime_ns / NANOS_PER_MS),
            wall_ms: self.wall_ms,
        }
    }

    /// The elapsed-clock end, in nanoseconds, of a 30-minute website
    /// permission whose answer `settled` is applying, with `self` read just
    /// before the card was requested. `None` unless the answer's acceptance
    /// reading is verified for this request.
    ///
    /// `received_uptime_ns` is the elapsed reading taken when the reply
    /// carrying the answer arrived, before any settlement or ordering lock.
    /// `answered_uptime_ms` is the elapsed reading, in whole milliseconds
    /// rounded down, at which this computer accepted the answer. The answer is
    /// verified when both readings exist, the elapsed clock ran without a
    /// discontinuity from the request to settlement, the arrival lies between
    /// the request and settlement, and the acceptance is positive and lies
    /// between the request and the arrival at its own millisecond precision.
    /// A coarse clock may report the same tick at either end, so equality is
    /// allowed there. The end may already have passed.
    pub(crate) fn verified_answer_end_ns(
        &self,
        settled: &Self,
        received_uptime_ns: Option<u64>,
        answered_uptime_ms: Option<u64>,
    ) -> Option<u64> {
        if !Arc::ptr_eq(self.epoch.as_ref()?, settled.epoch.as_ref()?) {
            return None;
        }
        let received_ns = received_uptime_ns?;
        let answered_ms = answered_uptime_ms?;
        if received_ns < self.uptime_ns
            || received_ns > settled.uptime_ns
            || answered_ms == 0
            || answered_ms < self.uptime_ns / NANOS_PER_MS
            || answered_ms > received_ns / NANOS_PER_MS
        {
            return None;
        }
        answered_ms
            .checked_add(THIRTY_MINUTES_MS)?
            .checked_mul(NANOS_PER_MS)
    }

    /// The deadline of a 30-minute website permission, if its verified
    /// elapsed window (see [`Self::verified_answer_end_ns`]) is still open at
    /// settlement. Nothing else can stand in for the acceptance reading: the
    /// answer's wall time, the delivery time and the raise time can't.
    ///
    /// The row's wall labels use local settlement time, not the answer stamp.
    /// Round the time left down so a wall-only reader cannot round the lease up.
    /// The elapsed deadline alone decides whether the permission is live here.
    pub(crate) fn deadline(
        &self,
        settled: &Self,
        received_uptime_ns: Option<u64>,
        answer_stamp_ms: u64,
        answered_uptime_ms: Option<u64>,
    ) -> Option<WebsiteDeadline> {
        let uptime_ns =
            self.verified_answer_end_ns(settled, received_uptime_ns, answered_uptime_ms)?;
        answer_stamp_ms.checked_add(THIRTY_MINUTES_MS)?;
        let left_ms = uptime_ns.checked_sub(settled.uptime_ns)? / NANOS_PER_MS;
        if left_ms == 0 {
            return None;
        }
        Some(WebsiteDeadline {
            granted_at_ms: settled.wall_ms,
            answer_stamp_ms,
            wall_ms: settled.wall_ms.checked_add(left_ms)?,
            uptime_ns,
            epoch: Arc::clone(settled.epoch.as_ref()?),
            stands_for: None,
        })
    }

    /// The deadline of a 30-minute yes for an app or the whole computer, which
    /// is being applied at this reading and becomes `row`. It counts from the
    /// person's answer, also when that is applied late. `None` when the time has
    /// passed, or when the elapsed clock can't be read or doesn't say when the
    /// answer was given.
    pub(super) fn answer_deadline(&self, row: &AgentGrant) -> Option<WebsiteDeadline> {
        let uptime_ms = self.uptime_ns / NANOS_PER_MS;
        let left_ms = thirty_minutes_left(uptime_ms)?;
        Some(WebsiteDeadline {
            granted_at_ms: row.granted_at_ms,
            answer_stamp_ms: row.granted_at_ms,
            wall_ms: row.expires_at_ms?,
            uptime_ns: uptime_ms.checked_add(left_ms)?.checked_mul(NANOS_PER_MS)?,
            epoch: self.epoch.clone()?,
            stands_for: None,
        })
    }

    /// A test lease that ends `wall_ms - self.wall_ms` elapsed milliseconds
    /// after this reading, labelled with that wall expiry.
    #[cfg(test)]
    pub(super) fn fixture_deadline(&self, wall_ms: u64) -> Option<WebsiteDeadline> {
        Some(WebsiteDeadline {
            granted_at_ms: self.wall_ms,
            answer_stamp_ms: self.wall_ms,
            wall_ms,
            uptime_ns: self.uptime_ns.checked_add(
                wall_ms
                    .checked_sub(self.wall_ms)?
                    .checked_mul(NANOS_PER_MS)?,
            )?,
            epoch: self.epoch.clone()?,
            stands_for: None,
        })
    }

    /// This reading as an answer record would report it, for an answer
    /// accepted at the moment it was taken.
    #[cfg(any(test, permission_fixtures))]
    pub(crate) fn accepted_ms(&self) -> Option<u64> {
        Some(self.uptime_ns / NANOS_PER_MS)
    }

    /// This reading as the consent desk records it, for a reply that arrived
    /// at the moment it was taken.
    #[cfg(any(test, permission_fixtures))]
    pub(crate) fn arrival_ns(&self) -> Option<u64> {
        Some(self.uptime_ns)
    }
}

#[derive(Clone)]
pub(crate) struct WebsiteDeadline {
    pub(crate) granted_at_ms: u64,
    pub(super) answer_stamp_ms: u64,
    pub(super) wall_ms: u64,
    uptime_ns: u64,
    epoch: Arc<()>,
    /// The signed permission in whose place the rows of this answer count.
    stands_for: Option<Arc<SignedPermission>>,
}

impl WebsiteDeadline {
    pub(crate) fn standing_for(mut self, permission: Option<&Arc<SignedPermission>>) -> Self {
        self.stands_for = permission.cloned();
        self
    }

    /// The wall expiry the permission's row shows when it is written. Only a
    /// label: the elapsed deadline decides whether the permission is live.
    pub(crate) fn wall_ms(&self) -> u64 {
        self.wall_ms
    }

    /// Live until the elapsed clock reaches the deadline (the end itself is
    /// excluded), and only while that clock has run without a discontinuity
    /// since the answer was verified. Wall time plays no part.
    pub(super) fn live_at(&self, time: &WebsiteTime) -> bool {
        time.epoch
            .as_ref()
            .is_some_and(|epoch| Arc::ptr_eq(epoch, &self.epoch))
            && time.uptime_ns < self.uptime_ns
    }
}

#[derive(Default)]
pub(super) struct WebsiteLeases {
    epoch: Arc<()>,
    last_uptime_ns: Option<u64>,
    rows: HashMap<String, (AgentGrant, Arc<WebsiteDeadline>)>,
    // Replacing an Always grant can leave the stored row byte-for-byte identical.
    // A call checking the page holds a token for that grant. Dropping this weak
    // reference on each rewrite lets the call detect even an identical replacement.
    permanent: HashMap<String, Weak<()>>,
    /// The rows that count in the place of a signed permission. One is kept as long as its
    /// row is, also after the lease: whoever removes the row a moment too late means the
    /// signed permission as well.
    stand_ins: HashMap<String, (AgentGrant, SignedRow)>,
}

impl WebsiteLeases {
    /// Read the elapsed clock (and, for labels only, the wall clock), and drop
    /// every lease that has ended. A zero reading or one earlier than the last
    /// is a discontinuity of the elapsed clock: it ends every lease and every
    /// observation awaiting an answer. Wall readings are never compared, so
    /// setting the wall clock forward or back changes nothing here.
    pub(super) fn sample(&mut self, store: &AgentGrants) -> WebsiteTime {
        let Some(clock) = store.lease_clock.as_deref() else {
            return WebsiteTime {
                wall_ms: store.now_ms(),
                uptime_ns: 0,
                epoch: None,
                removals_known: 0,
            };
        };
        // Pair wall time with an elapsed reading taken no earlier than it, so
        // time between the two reads can only shorten the wall expiry label.
        let wall_ms = store.now_ms();
        let uptime_ns = clock.suspend_inclusive_now().as_nanos();
        let valid = uptime_ns != 0;
        let continuous = self.last_uptime_ns.is_none_or(|last| uptime_ns >= last);
        self.last_uptime_ns = valid.then_some(uptime_ns);
        if !valid || !continuous {
            // Neither an issued lease nor an observation awaiting an answer can
            // cross a discontinuity. A later request can start with new evidence.
            self.epoch = Arc::new(());
        }
        let time = WebsiteTime {
            wall_ms,
            uptime_ns,
            epoch: (valid && continuous).then(|| Arc::clone(&self.epoch)),
            removals_known: 0,
        };
        self.rows.retain(|_, (_, deadline)| deadline.live_at(&time));
        time
    }

    pub(super) fn refresh(&mut self, store: &AgentGrants) {
        if !self.rows.is_empty() {
            self.sample(store);
        }
    }

    pub(super) fn issuance(&self, row: &AgentGrant) -> Option<&Arc<WebsiteDeadline>> {
        let (issued, deadline) = self.rows.get(&row.id)?;
        (issued == row).then_some(deadline)
    }

    pub(super) fn stand_ins(&self) -> Vec<(AgentGrant, SignedRow)> {
        self.stand_ins.values().cloned().collect()
    }

    /// Whether exactly this row counts in the place of a signed permission.
    pub(super) fn is_stand_in(&self, row: &AgentGrant) -> bool {
        self.stand_ins
            .get(&row.id)
            .is_some_and(|(written, _)| written == row)
    }

    pub(super) fn end_stand_in(&mut self, id: &str) {
        self.stand_ins.remove(id);
        self.rows.remove(id);
    }

    pub(super) fn permanent_witness(&mut self, row: &AgentGrant) -> Arc<()> {
        self.permanent
            .retain(|_, witness| witness.strong_count() != 0);
        if let Some(witness) = self.permanent.get(&row.id).and_then(Weak::upgrade) {
            return witness;
        }
        let witness = Arc::new(());
        self.permanent
            .insert(row.id.clone(), Arc::downgrade(&witness));
        witness
    }

    pub(super) fn matches_permanent_witness(&self, row: &AgentGrant, witness: &Arc<()>) -> bool {
        self.permanent
            .get(&row.id)
            .is_some_and(|current| current.as_ptr() == Arc::as_ptr(witness))
    }

    /// Issuing a lease changes which grants are in force, so it needs the count
    /// that only a grant writer holds.
    pub(super) fn publish(
        &mut self,
        _writer: &HeldPublications<'_>,
        rows: &[AgentGrant],
        written: &[String],
        deadline: Option<&WebsiteDeadline>,
        machine: Option<&str>,
    ) {
        self.permanent.retain(|id, witness| {
            witness.strong_count() != 0
                && !written.contains(id)
                && rows.iter().any(|row| row.id == *id)
        });
        self.rows
            .retain(|id, (issued, _)| !written.contains(id) && rows.contains(issued));
        self.stand_ins
            .retain(|id, (row, _)| !written.contains(id) && rows.contains(row));
        if let Some(deadline) = deadline {
            for row in rows.iter().filter(|row| {
                row.expires_at_ms.is_some()
                    && written.contains(&row.id)
                    && machine == Some(row.machine_uuid.as_str())
            }) {
                let signed = deadline.stands_for.as_ref();
                if let Some(signed) = signed.and_then(|signed| signed.row_for(&row.subject)) {
                    self.stand_ins.insert(row.id.clone(), (row.clone(), signed));
                }
                self.rows
                    .insert(row.id.clone(), (row.clone(), Arc::new(deadline.clone())));
            }
        }
    }

    pub(super) fn permits_write(
        &mut self,
        store: &AgentGrants,
        deadline: &WebsiteDeadline,
    ) -> bool {
        deadline.live_at(&self.sample(store))
    }
}

impl AgentGrants {
    pub(crate) fn observe_website_time(&self) -> WebsiteTime {
        let mut state = self.state.lock();
        let removals_known = state.removals.known();
        WebsiteTime {
            removals_known,
            ..state.websites.sample(self)
        }
    }

    /// The time at which an earlier run of the module raised a card. An answer for 30
    /// minutes can only be measured against it if the computer wasn't started again
    /// since. Otherwise the reading of the elapsed clock is left out.
    pub(crate) fn website_time_at(&self, raised: Moment) -> WebsiteTime {
        let now = self.moment();
        let mut state = self.state.lock();
        let epoch = state.websites.sample(self).epoch;
        WebsiteTime {
            wall_ms: raised.wall_ms,
            uptime_ns: raised.uptime_ms.unwrap_or(0).saturating_mul(NANOS_PER_MS),
            epoch: epoch.filter(|_| in_the_same_run(raised, now)),
            removals_known: 0,
        }
    }

    /// The elapsed clock this store's temporary website permissions run on,
    /// so a test desk can read it when an answer arrives. Sharing the clock
    /// gives the desk no access to the grants. Outside tests the planes hand
    /// their own lease clock to the desk directly.
    #[cfg(any(test, permission_fixtures))]
    pub(crate) fn website_clock(&self) -> Option<Arc<super::WebsiteClock>> {
        self.lease_clock.clone()
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn uses_lease_clock(&self, expected: &Arc<cerebellum_core::clock::SystemClock>) -> bool {
        self.lease_clock.as_ref().is_some_and(|clock| {
            Arc::as_ptr(clock).cast::<()>() == Arc::as_ptr(expected).cast::<()>()
        })
    }

    /// One of this computer's temporary website rows. Its lifetime is its
    /// in-memory issuance alone: wall time never selects, keeps, or ends it.
    pub(super) fn temporary_here(&self, row: &AgentGrant) -> bool {
        row.temporary_website() && self.machine_uuid.as_deref() == Some(row.machine_uuid.as_str())
    }

    /// One of this computer's temporary rows of any kind, which count only with
    /// an issuance in memory.
    pub(super) fn leased_here(&self, row: &AgentGrant) -> bool {
        row.expires_at_ms.is_some()
            && self.machine_uuid.as_deref() == Some(row.machine_uuid.as_str())
    }

    /// Whether `row` is current at wall time `now_ms`, its agent still exists and,
    /// for a row from a setting, that setting still stands. The caller must check
    /// an issuance as well. This computer's temporary website rows ignore the wall
    /// expiry; every other row keeps it.
    pub(super) fn usable_row(&self, row: &AgentGrant, now_ms: u64) -> bool {
        if self.has_ended(row.holder.agent_id()) || !self.setting_allows(row) {
            return false;
        }
        if self.temporary_here(row) {
            return true;
        }
        row.is_usable(now_ms, self.machine_uuid.as_deref())
    }

    /// Elapsed milliseconds left before `deadline`, rounded up so a wake
    /// scheduled from it never comes before the end. Takes no store lock.
    pub(super) fn website_remaining_ms(&self, deadline: &WebsiteDeadline) -> u64 {
        let Some(clock) = self.lease_clock.as_deref() else {
            return 0;
        };
        deadline
            .uptime_ns
            .saturating_sub(clock.suspend_inclusive_now().as_nanos())
            .div_ceil(NANOS_PER_MS)
    }

    /// Whether `deadline` still lies ahead. Takes no store lock, so a launch can
    /// ask at its last step. A clock that can't be read proves nothing.
    #[cfg(any(windows, test, permission_fixtures))]
    pub(super) fn lies_ahead(&self, deadline: &WebsiteDeadline) -> bool {
        self.elapsed_now()
            .is_some_and(|now| now.as_nanos() < deadline.uptime_ns)
    }

    /// The live rows as the person sees them. A temporary website row shows
    /// its expiry as the current wall time plus the elapsed time it has left,
    /// rounded down, so the label follows the wall clock without ever
    /// promising more time than the permission has. Any other temporary row
    /// shows whichever of its two ends comes first. The stored rows, and the
    /// rows every check compares, are unchanged.
    pub fn shown_rows(
        &self,
        agent_id: Option<&str>,
        now_ms: u64,
    ) -> Result<Vec<AgentGrant>, AgentGrantStoreError> {
        let rows = self.live_grants(now_ms, |row| {
            agent_id.is_none_or(|agent| agent == row.holder.agent_id())
        })?;
        let uptime_ns = self
            .lease_clock
            .as_deref()
            .map(|clock| clock.suspend_inclusive_now().as_nanos());
        Ok(rows
            .into_iter()
            .map(|(mut row, issuance)| {
                if let (Some(deadline), Some(uptime_ns)) = (issuance, uptime_ns) {
                    let left_ms = deadline.uptime_ns.saturating_sub(uptime_ns) / NANOS_PER_MS;
                    let end = now_ms.saturating_add(left_ms);
                    row.expires_at_ms = match row.expires_at_ms {
                        Some(expires) if !row.temporary_website() => Some(end.min(expires)),
                        _ => Some(end),
                    };
                }
                row
            })
            .collect())
    }

    /// The suspend-inclusive uptime this store reads, in whole milliseconds
    /// rounded down, as an answer accepted on this computer now reports it.
    /// Reading it takes no website sample.
    #[cfg(any(test, permission_fixtures))]
    pub fn accepted_uptime_ms(&self) -> Option<u64> {
        let clock = self.lease_clock.as_deref()?;
        Some(clock.suspend_inclusive_now().as_nanos() / NANOS_PER_MS)
    }

    /// The elapsed reading, in nanoseconds, that the consent desk records
    /// for a reply arriving now. Reading it takes no website sample.
    #[cfg(any(test, permission_fixtures))]
    pub fn arrival_uptime_ns(&self) -> Option<u64> {
        Some(
            self.lease_clock
                .as_deref()?
                .suspend_inclusive_now()
                .as_nanos(),
        )
    }
}

#[cfg(any(test, permission_fixtures))]
pub struct TestWebsiteClock(std::sync::atomic::AtomicU64);

#[cfg(any(test, permission_fixtures))]
impl TestWebsiteClock {
    /// Starts one millisecond after boot: an answer accepted at once can then
    /// report a positive uptime in whole milliseconds.
    pub fn new() -> Arc<Self> {
        Arc::new(Self(std::sync::atomic::AtomicU64::new(NANOS_PER_MS)))
    }

    pub fn set_ms(&self, ms: u64) {
        self.0
            .store(ms * 1_000_000, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn suspend_ms(&self, ms: u64) {
        self.0
            .fetch_add(ms * 1_000_000, std::sync::atomic::Ordering::SeqCst);
    }

    /// Let `ms` pass while the computer is awake. The suspend-inclusive clock
    /// counts it exactly as it counts a suspend.
    pub fn advance_ms(&self, ms: u64) {
        self.suspend_ms(ms);
    }

    /// Let a fraction of a millisecond pass, so readings are not whole
    /// milliseconds apart.
    pub fn advance_ns(&self, ns: u64) {
        self.0.fetch_add(ns, std::sync::atomic::Ordering::SeqCst);
    }

    /// The reading in whole milliseconds, rounded down, as an answer record
    /// reports the moment this computer accepted it.
    pub fn now_ms(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::SeqCst) / NANOS_PER_MS
    }
}

#[cfg(any(test, permission_fixtures))]
impl cerebellum_core::clock::MonotonicClock for TestWebsiteClock {
    fn now(&self) -> cerebellum_core::clock::MonoInstant {
        cerebellum_core::clock::MonoInstant::from_nanos(1)
    }

    fn suspend_inclusive_now(&self) -> cerebellum_core::clock::MonoInstant {
        cerebellum_core::clock::MonoInstant::from_nanos(
            self.0.load(std::sync::atomic::Ordering::SeqCst),
        )
    }
}
