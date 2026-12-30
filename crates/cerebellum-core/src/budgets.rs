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
