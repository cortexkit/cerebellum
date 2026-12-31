//! Common action-budget accounting used by individual planes.

pub const TARGET_CHECK_MS: u64 = 2_000;
pub const CODE_IDENTITY_MS: u64 = 2_000;
pub const GRANT_LOOKUP_MS: u64 = 1_000;
pub const PREFLIGHT_MS: u64 = TARGET_CHECK_MS + CODE_IDENTITY_MS + GRANT_LOOKUP_MS;

/// Work allowance when a desktop handler has no managed call budget. The
/// module checks that this matches the greatest managed work allowance.
pub const UNMANAGED_ACTION_WORK_MS: u64 = 286_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Phase {
    pub name: &'static str,
    pub cap_ms: u64,
    pub count: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActionBudget {
    pub action: &'static str,
    pub work_ms: u64,
    pub phases: &'static [Phase],
}

#[macro_export]
macro_rules! budget {
    ($id:ident, $action:expr, [$(($phase:literal, $cap:expr, $count:expr)),+ $(,)?]) => {
        pub const $id: ActionBudget = ActionBudget {
            action: $action,
            work_ms: 0 $(+ $cap * $count)+,
            phases: &[$($crate::budgets::Phase { name: $phase, cap_ms: $cap, count: $count }),+],
        };
    };
}
pub use crate::budget;

pub fn lookup(actions: &'static [ActionBudget], action: &str) -> Option<&'static ActionBudget> {
    actions.iter().find(|entry| entry.action == action)
}
use std::time::{Duration, Instant};

pub const BOUNDARY_SLACK_MS: u64 = 5_000;

/// An absolute phase deadline, retained across all iterations of a loop.
/// Reusing this value cannot grant a fresh phase allowance to a later command.
pub struct PhaseDeadline {
    phase_end: Instant,
    call_end: Instant,
}

impl PhaseDeadline {
    pub fn new(start: Instant, phase_cap_ms: u64, call_end: Instant) -> Self {
        Self {
            phase_end: start + Duration::from_millis(phase_cap_ms),
            call_end,
        }
    }

    pub fn step_deadline(&self, now: Instant, step_cap_ms: u64) -> Instant {
        (now + Duration::from_millis(step_cap_ms))
            .min(self.phase_end)
            .min(self.call_end)
    }
}
