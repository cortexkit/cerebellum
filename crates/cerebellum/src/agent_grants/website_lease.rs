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

pub(crate) struct WebsiteTime {
    pub(crate) wall_ms: u64,
    uptime_ns: u64,
    epoch: Option<Arc<()>>,
}

impl WebsiteTime {
    pub(super) fn continuous(&self) -> bool {
        self.epoch.is_some()
    }

    pub(crate) fn deadline(&self, settled: &Self, start_ms: u64) -> Option<WebsiteDeadline> {
        let epoch = self.epoch.as_ref()?;
        if !Arc::ptr_eq(epoch, settled.epoch.as_ref()?) || start_ms > settled.wall_ms {
            return None;
        }
        let wall_ms = start_ms.checked_add(THIRTY_MINUTES_MS)?;
        let uptime_ns = self.project(wall_ms)?.min(settled.project(wall_ms)?);
        (uptime_ns > settled.uptime_ns).then(|| WebsiteDeadline {
            wall_ms,
            uptime_ns,
            epoch: Arc::clone(epoch),
        })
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
}

#[derive(Clone)]
pub(crate) struct WebsiteDeadline {
    pub(super) wall_ms: u64,
    uptime_ns: u64,
    epoch: Arc<()>,
}

impl WebsiteDeadline {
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
}

#[cfg(test)]
pub(crate) struct TestWebsiteClock(std::sync::atomic::AtomicU64);

#[cfg(test)]
impl TestWebsiteClock {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self(std::sync::atomic::AtomicU64::new(1)))
    }

    pub(crate) fn set_ms(&self, ms: u64) {
        self.0
            .store(ms * 1_000_000, std::sync::atomic::Ordering::SeqCst);
    }

    pub(crate) fn suspend_ms(&self, ms: u64) {
        self.0
            .fetch_add(ms * 1_000_000, std::sync::atomic::Ordering::SeqCst);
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
