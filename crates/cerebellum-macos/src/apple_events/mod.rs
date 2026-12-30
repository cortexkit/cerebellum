//! Apple Event Manager primitives for the typed app adapters.

// Only Photoshop needs to read Automation state; Mail sends as before.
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

/// Open Apple Events for an attended desk program: the Mail draft check, the
/// probe that measures the inbox and replies, or the Photoshop check. They are
/// Cargo examples and so are built with the test features. Their callers have
/// checked that the person approved the run, and the measuring probe also that
/// it runs in a virtual machine.
#[cfg(feature = "desk-probe")]
pub fn open_events_for_attended_check() {
    open_events();
}

#[cfg(feature = "desk-probe")]
static WITHOUT_QUESTION: AtomicBool = AtomicBool::new(false);

/// While this is on, an event that would make macOS ask the person fails with
/// macOS's number for that instead (`errAEEventWouldRequireUserConsent`). Only
/// an attended check needs it, to see that number.
#[cfg(feature = "desk-probe")]
pub fn send_without_question_for_attended_check(on: bool) {
    WITHOUT_QUESTION.store(on, Ordering::Release);
}

/// Whether a request to Photoshop may make macOS ask the person. Only the
/// attended check ever turns that off.
#[cfg(feature = "desk-probe")]
pub(crate) fn may_ask() -> bool {
    !WITHOUT_QUESTION.load(Ordering::Acquire)
}

#[cfg(not(feature = "desk-probe"))]
pub(crate) const fn may_ask() -> bool {
    true
}

fn open_events() {
    EVENTS_OPEN.store(true, Ordering::Release);
}

fn events_open() -> bool {
    EVENTS_OPEN.load(Ordering::Acquire)
}

/// Event time available to an adapter operation. The caller supplies its
/// absolute cutoff and the remaining budget *after* reserving any time that a
/// later event needs.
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
