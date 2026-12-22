//! Apple Event Manager primitives for the typed app adapters.

// Only Photoshop needs to read Automation state; Mail sends as before.
#[allow(dead_code, reason = "The Photoshop adapter does not have commands yet")]
pub(crate) mod automation;
mod identity;
pub(crate) mod native;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(crate) use identity::{ProcessError, RunningProcess};

/// Whether [`open_events_for_module`] has an effect in this build. It is false
/// when the build also contains tests, because Cargo then gives every target,
/// the module's own binary included, the `test-support` feature.
pub const MODULE_CAN_SEND: bool = cfg!(not(any(test, feature = "test-support")));

// A test process that never opens the switch cannot send Apple Events or ask
// Apple Event Manager to check Automation permission.
static EVENTS_OPEN: AtomicBool = AtomicBool::new(false);

/// Open Apple Events for the module's production entry. Every process starts closed.
pub fn open_events_for_module() {
    if MODULE_CAN_SEND {
        open_events();
    }
}

/// Open Apple Events for an attended desk check, which is an example and so is
/// built with the test features. Its caller has checked that the person approved the run.
#[cfg(feature = "desk-probe")]
pub fn open_events_for_attended_check() {
    open_events();
}

fn open_events() {
    EVENTS_OPEN.store(true, Ordering::Release);
}

fn events_open() -> bool {
    EVENTS_OPEN.load(Ordering::Acquire)
}

/// Event time available to an adapter operation. The caller supplies its
/// absolute cutoff and the remaining budget *after* reserving any cleanup time.
/// Only time spent in the event send and reply wait is charged.
pub struct EventWindow {
    deadline: Instant,
    budget: Duration,
    spent: Duration,
}

impl EventWindow {
    pub fn new(deadline: Instant, remaining: Duration) -> Self {
        Self {
            deadline,
            budget: remaining,
            spent: Duration::ZERO,
        }
    }

    pub fn remaining(&self) -> Duration {
        self.budget.saturating_sub(self.spent)
    }

    pub fn spent(&self) -> Duration {
        self.spent
    }

    pub(crate) fn capped(&self, budget: Duration) -> Self {
        Self::new(self.deadline, self.remaining().min(budget))
    }

    pub(crate) fn charge(&mut self, time: Duration) {
        self.spent += time;
    }

    pub(crate) fn available_at(&self, now: Instant) -> Duration {
        self.remaining()
            .min(self.deadline.saturating_duration_since(now))
    }
}
