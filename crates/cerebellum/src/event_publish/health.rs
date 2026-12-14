use std::{
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use cortexkit_bus_client::ConnectionState;
use tokio::{sync::watch, time::Instant};

use super::BUS_UNREACHABLE_AFTER;

/// Owned by one open connection. Health checks do not extend that connection's lifetime.
pub(crate) struct ConnectionHealth(Arc<Mutex<State>>);

impl ConnectionHealth {
    pub(crate) fn new(receiver: watch::Receiver<ConnectionState>) -> Self {
        Self(Arc::new(Mutex::new(State {
            receiver,
            degraded_at: None,
        })))
    }

    pub(crate) fn unreachable_at(&self, now: Instant, unix_now_ms: u64) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unreachable_at(now, unix_now_ms)
    }
}

#[derive(Default)]
pub(super) struct LiveConnections(Mutex<Vec<Weak<Mutex<State>>>>);

impl LiveConnections {
    pub(super) fn track(&self, connection: &ConnectionHealth) {
        let mut entries = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        entries.retain(|entry| entry.strong_count() != 0);
        entries.push(Arc::downgrade(&connection.0));
    }

    pub(super) fn unreachable_at(&self, now: Instant, unix_now_ms: u64) -> bool {
        let mut entries = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut unreachable = false;
        entries.retain(|entry| {
            let Some(state) = entry.upgrade() else {
                return false;
            };
            // Sample every live connection even if one of them is already degraded.
            unreachable |= ConnectionHealth(state).unreachable_at(now, unix_now_ms);
            true
        });
        unreachable
    }
}

struct State {
    receiver: watch::Receiver<ConnectionState>,
    degraded_at: Option<Instant>,
}

impl State {
    fn unreachable_at(&mut self, now: Instant, unix_now_ms: u64) -> bool {
        // A closed watch can still contain a stale Reconnecting value.
        if self.receiver.has_changed().is_err() {
            return false;
        }
        let state = self.receiver.borrow_and_update();
        let ConnectionState::Reconnecting { since_unix_ms } = *state else {
            self.degraded_at = None;
            return false;
        };
        if state.has_changed() {
            self.degraded_at = None;
        }
        // Count the time before the first health probe, then use a monotonic
        // deadline so wall clock adjustments don't move an observed threshold.
        let deadline = self.degraded_at.get_or_insert_with(|| {
            let elapsed = Duration::from_millis(unix_now_ms.saturating_sub(since_unix_ms));
            now + BUS_UNREACHABLE_AFTER.saturating_sub(elapsed)
        });
        now >= *deadline
    }
}
