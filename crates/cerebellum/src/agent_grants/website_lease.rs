//! Non-durable time evidence for temporary website permissions.

use super::{AgentGrant, AgentGrants};
use crate::cingulate_client::answer_time::THIRTY_MINUTES_MS;
#[cfg(not(test))]
use cerebellum_core::clock::MonotonicClock;
use std::{
    collections::HashMap,
    sync::{Arc, Weak},
    time::Duration,
};

const NANOS_PER_MS: u64 = 1_000_000;

pub(crate) struct WebsiteTime {
    pub(crate) wall_ms: u64,
    uptime_ns: u64,
    epoch: Option<Arc<()>>,
}

impl WebsiteTime {
    pub(super) fn continuous(&self) -> bool {
        self.epoch.is_some()
    }

    /// The end of a 30-minute website permission whose answer `settled` is
    /// applying, with `self` read just before the card was requested.
    ///
    /// `start_ms` is the answer's wall time and `answered_uptime_ms` is the
    /// suspend-inclusive uptime, in whole milliseconds rounded down, at which
    /// this computer accepted the answer. Both wall projections still bound
    /// the end, and the elapsed reading bounds it as well, so a wall clock
    /// that ran fast when the answer was stamped can't lengthen the window.
    /// The saved wall expiry is never later than the settlement's wall time
    /// plus the elapsed time left. Without a usable elapsed reading nothing
    /// may be granted: the answer time, delivery time and raise time can't
    /// stand in for it.
    pub(crate) fn deadline(
        &self,
        settled: &Self,
        start_ms: u64,
        answered_uptime_ms: Option<u64>,
    ) -> Option<WebsiteDeadline> {
        let epoch = self.epoch.as_ref()?;
        if !Arc::ptr_eq(epoch, settled.epoch.as_ref()?) || start_ms > settled.wall_ms {
            return None;
        }
        let wall_end_ms = start_ms.checked_add(THIRTY_MINUTES_MS)?;
        let answered_end_ns = self.answered_end_ns(settled, answered_uptime_ms?)?;
        let uptime_ns = self
            .project(wall_end_ms)?
            .min(settled.project(wall_end_ms)?)
            .min(answered_end_ns);
        if uptime_ns <= settled.uptime_ns {
            return None;
        }
        let left_ms = (uptime_ns - settled.uptime_ns) / NANOS_PER_MS;
        let wall_ms = wall_end_ms.min(settled.wall_ms.checked_add(left_ms)?);
        Some(WebsiteDeadline {
            wall_ms,
            uptime_ns,
            epoch: Arc::clone(epoch),
        })
    }

    /// The uptime, in nanoseconds, 30 minutes after an answer accepted at
    /// `answered_ms`. The reading must be positive and must lie between the
    /// readings taken before the request (`self`) and at settlement, compared
    /// at its own millisecond precision. A coarse clock may report the same
    /// millisecond at either end, so equality is allowed there.
    fn answered_end_ns(&self, settled: &Self, answered_ms: u64) -> Option<u64> {
        if answered_ms == 0
            || answered_ms < self.uptime_ns / NANOS_PER_MS
            || answered_ms > settled.uptime_ns / NANOS_PER_MS
        {
            return None;
        }
        answered_ms
            .checked_add(THIRTY_MINUTES_MS)?
            .checked_mul(NANOS_PER_MS)
    }

    fn project(&self, wall_end_ms: u64) -> Option<u64> {
        let remaining = Duration::from_millis(wall_end_ms.checked_sub(self.wall_ms)?);
        self.uptime_ns
            .checked_add(remaining.as_nanos().try_into().ok()?)
    }

    #[cfg(test)]
    pub(super) fn fixture_deadline(&self, wall_ms: u64) -> Option<WebsiteDeadline> {
        Some(WebsiteDeadline {
            wall_ms,
            uptime_ns: self.project(wall_ms)?,
            epoch: self.epoch.clone()?,
        })
    }

    /// This reading as an answer record would report it, for an answer
    /// accepted at the moment it was taken.
    #[cfg(test)]
    pub(crate) fn accepted_ms(&self) -> Option<u64> {
        Some(self.uptime_ns / NANOS_PER_MS)
    }
}

#[derive(Clone)]
pub(crate) struct WebsiteDeadline {
    pub(super) wall_ms: u64,
    uptime_ns: u64,
    epoch: Arc<()>,
}

impl WebsiteDeadline {
    /// The wall time at which the permission's row expires.
    pub(crate) fn wall_ms(&self) -> u64 {
        self.wall_ms
    }

    pub(super) fn live_at(&self, time: &WebsiteTime) -> bool {
        time.epoch
            .as_ref()
            .is_some_and(|epoch| Arc::ptr_eq(epoch, &self.epoch))
            && time.wall_ms < self.wall_ms
            && time.uptime_ns < self.uptime_ns
    }
}

#[derive(Default)]
pub(super) struct WebsiteLeases {
    epoch: Arc<()>,
    last: Option<(u64, u64)>,
    rows: HashMap<String, (AgentGrant, Arc<WebsiteDeadline>)>,
    // Replacing an Always grant can leave the stored row byte-for-byte identical.
    // A call checking the page holds a token for that grant. Dropping this weak
    // reference on each rewrite lets the call detect even an identical replacement.
    permanent: HashMap<String, Weak<()>>,
}

impl WebsiteLeases {
    pub(super) fn sample(&mut self, store: &AgentGrants) -> WebsiteTime {
        let Some(clock) = store.lease_clock.as_deref() else {
            return WebsiteTime {
                wall_ms: store.now_ms(),
                uptime_ns: 0,
                epoch: None,
            };
        };
        let uptime_ns = clock.suspend_inclusive_now().as_nanos();
        let wall_ms = store.now_ms();
        let valid = wall_ms != 0 && uptime_ns != 0;
        let continuous = self
            .last
            .is_none_or(|(wall, uptime)| wall_ms >= wall && uptime_ns >= uptime);
        self.last = valid.then_some((wall_ms, uptime_ns));
        if !valid || !continuous {
            // Neither an issued lease nor an observation awaiting an answer can
            // cross a discontinuity. A later request can start with new evidence.
            self.epoch = Arc::new(());
        }
        let time = WebsiteTime {
            wall_ms,
            uptime_ns,
            epoch: (valid && continuous).then(|| Arc::clone(&self.epoch)),
        };
        self.rows.retain(|_, (_, deadline)| deadline.live_at(&time));
        time
    }

    pub(super) fn refresh(&mut self, store: &AgentGrants, wall_ms: u64) {
        if !self.rows.is_empty() {
            self.sample(store);
            self.expire_wall(wall_ms);
        }
    }

    pub(super) fn expire_wall(&mut self, wall_ms: u64) {
        self.rows
            .retain(|_, (_, deadline)| wall_ms < deadline.wall_ms);
    }

    pub(super) fn issuance(&self, row: &AgentGrant) -> Option<&Arc<WebsiteDeadline>> {
        let (issued, deadline) = self.rows.get(&row.id)?;
        (issued == row).then_some(deadline)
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

    pub(super) fn publish(
        &mut self,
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
        if let Some(deadline) = deadline {
            for row in rows.iter().filter(|row| {
                row.temporary_website()
                    && written.contains(&row.id)
                    && machine == Some(row.machine_uuid.as_str())
            }) {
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
        super::lock(&self.state).websites.sample(self)
    }

    /// The suspend-inclusive uptime this store reads, in whole milliseconds
    /// rounded down, as an answer accepted on this computer now reports it.
    /// Reading it takes no website sample.
    #[cfg(test)]
    pub(crate) fn accepted_uptime_ms(&self) -> Option<u64> {
        let clock = self.lease_clock.as_deref()?;
        Some(clock.suspend_inclusive_now().as_nanos() / NANOS_PER_MS)
    }
}

#[cfg(test)]
pub(crate) struct TestWebsiteClock(std::sync::atomic::AtomicU64);

#[cfg(test)]
impl TestWebsiteClock {
    /// Starts one millisecond after boot: an answer accepted at once can then
    /// report a positive uptime in whole milliseconds.
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self(std::sync::atomic::AtomicU64::new(NANOS_PER_MS)))
    }

    pub(crate) fn set_ms(&self, ms: u64) {
        self.0
            .store(ms * 1_000_000, std::sync::atomic::Ordering::SeqCst);
    }

    pub(crate) fn suspend_ms(&self, ms: u64) {
        self.0
            .fetch_add(ms * 1_000_000, std::sync::atomic::Ordering::SeqCst);
    }

    /// Let `ms` pass while the computer is awake. The suspend-inclusive clock
    /// counts it exactly as it counts a suspend.
    pub(crate) fn advance_ms(&self, ms: u64) {
        self.suspend_ms(ms);
    }

    /// Let a fraction of a millisecond pass, so readings are not whole
    /// milliseconds apart.
    pub(crate) fn advance_ns(&self, ns: u64) {
        self.0.fetch_add(ns, std::sync::atomic::Ordering::SeqCst);
    }

    /// The reading in whole milliseconds, rounded down, as an answer record
    /// reports the moment this computer accepted it.
    pub(crate) fn now_ms(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::SeqCst) / NANOS_PER_MS
    }
}

#[cfg(test)]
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
