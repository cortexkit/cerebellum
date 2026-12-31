//! Fixed receive-to-terminal budgets shared by handlers, health and the catalog.
//! Delivery means a written and flushed terminal frame, or connection failure.

use crate::management;

use crate::ability::budgets::ABILITY_GRANT_CONFIRM_MS;
pub use crate::ability::budgets::{
    MANAGEMENT_ABILITY_ACCESS_AUTOMATIONS, MANAGEMENT_ABILITY_ACCESS_CHOICES,
    MANAGEMENT_ABILITY_ACCESS_GET, MANAGEMENT_ABILITY_ACCESS_GRANT,
    MANAGEMENT_ABILITY_ACCESS_GUIDES, MANAGEMENT_ABILITY_ACCESS_LIST,
    MANAGEMENT_ABILITY_ACCESS_REVOKE,
};
pub use crate::browser::budgets::{
    ATTACHMENT_MS, AX_CHILDREN_PHASE_MS, BROWSER_CLICK, BROWSER_CLICK_POINT, BROWSER_CLOSE,
    BROWSER_DETECT_MS, BROWSER_LAUNCH, BROWSER_LAUNCH_MS, BROWSER_NAVIGATE, BROWSER_NAVIGATE_ONLY,
    BROWSER_SCREENSHOT, BROWSER_SCROLL, BROWSER_SNAPSHOT, BROWSER_STATUS, BROWSER_TYPE,
    CDP_RELEASE_MS, CDP_STEP_MS, CLICK_CANDIDATES_PHASE_MS, COMMITTED_DOCUMENT_MS,
    DIALOG_DISMISS_PHASE_MS, EXIT_OBSERVATION_MS, FRAME_DISCOVERY_PHASE_MS, FRAME_POINT_PHASE_MS,
    FRAME_SNAPSHOT_PHASE_MS, HANDOFF_CLOSE_MS, HANDOFF_OPEN_EVIDENCE_MS, HANDOFF_PRESENT_MS,
    IMPORT_DISCOVERY_PHASE_MS, IMPORT_TRANSFER_MS, LOGIN_VERIFY_MS, MAX_BLOCKING_WORKERS_BROWSER,
    NAVIGATION_SETTLE_MS, TEARDOWN_MS, TERMINATION_GRACE_MS, VAULT_DEPOSIT_MS,
};
pub use crate::computer_capability::budgets::{
    computer, AX_MENU_PHASE_MS, AX_STEP_MS, AX_TREE_PHASE_MS, CAPTURE_IMAGE_MS, COMPUTER_ACTIONS,
    COMPUTER_KEYS, COMPUTER_LIST_APPS, COMPUTER_OBSERVE_MS, COMPUTER_OPEN_APP,
    COMPUTER_PRESS_ELEMENT, COMPUTER_PRESS_POINT, COMPUTER_READ_STATE, COMPUTER_SETTLE_MS,
    COMPUTER_TAKEOVER_CLICK, COMPUTER_TAKEOVER_DRAG, COMPUTER_TAKEOVER_MOVE,
    COMPUTER_TAKEOVER_SCROLL, COMPUTER_TYPE, COMPUTER_WAIT, COMPUTER_WRITE_TEXT, CURSOR_ARRIVAL_MS,
    DRAG_OBSERVE_MS, ENABLE_POLL_MS, FRONTING_BRACKET_MS, FRONTING_LOCK_WAIT_MS, FRONTING_READ_MS,
    FRONT_WAIT_MS, INVENTORY_MS, KEYS_OBSERVE_MS, LATE_ACTIVATION_WATCH_MS,
    MAX_BLOCKING_WORKERS_COMPUTER, MAX_ELEMENT_PRESSES, MOVE_OBSERVE_MS, OPEN_APP_LAUNCH_MS,
    PICTURE_READ_LIFETIME_MS, RESOLUTION_LIMIT_MS, RESTORE_AX_MS,
    RESTORE_PREPARATION_RESERVE_MAX_MS, RESTORE_PREPARATION_RESERVE_MS,
    RESTORE_PREPARATION_SLACK_MS, SCROLL_OBSERVE_MS, SHELL_RETRY_PHASE_MS, SYNTHETIC_POST_PHASE_MS,
    SYNTHETIC_RELEASE_MS, TYPE_CHARACTER_INTERVAL_MS, TYPE_MAX_CHARACTERS, TYPE_POST_PHASE_MS,
    WAIT_MS,
};
pub use crate::fleet_permissions::budgets::{
    EXCLUSION_COMMAND_MS, RECORD_COMPACT_MS, RECORD_SYNC_MS, RECORD_WRITE_MS, SHARED_CALL_MS,
    SHARED_COMPUTERS_MS, SHARED_STORE_MS, SHARED_TAP_SETTING_MS, STORE_MS,
};
pub use crate::user_browser::budgets::{
    user_browser, user_browser_call, user_consent_count, BRIDGE_TURN_MS, BROWSER_CLAIM_TAB,
    BROWSER_OPEN_TAB, BROWSER_RELEASE_TAB, USER_BROWSER_ACTIONS, USER_CLAIM_TAB, USER_CLICK,
    USER_CLICK_PLANS, USER_CLICK_POINT, USER_CLICK_POINT_PLANS, USER_CLOSE, USER_CONSENT_MS,
    USER_NAVIGATE, USER_NAVIGATE_PLANS, USER_NAVIGATION_READ_MS, USER_OPEN_GRANT, USER_OPEN_TAB,
    USER_PLAN_ALLOWANCE_MS, USER_PRESENT, USER_QUEUE_MS, USER_REPLY_MS, USER_RESUME,
    USER_REVOKE_ACCESS, USER_SCREENSHOT, USER_SCREENSHOT_PLANS, USER_SCROLL, USER_SCROLL_PLANS,
    USER_SNAPSHOT, USER_SNAPSHOT_PLANS, USER_STATUS, USER_TYPE, USER_TYPE_PLANS, USER_UNSUPPORTED,
};

pub const CONSENT_PARK_LIMIT_MS: u64 = 120_000;
pub const HANDOFF_DURATION_MS: u64 = 600_000;
pub const COMPUTER_MAX_PARK_MS: u64 = CONSENT_PARK_LIMIT_MS;
pub const BROWSER_MAX_PARK_MS: u64 = 3 * USER_CONSENT_MS;

pub(crate) use cerebellum_core::budgets::{budget, lookup};
pub use cerebellum_core::budgets::{
    ActionBudget, Phase, PhaseDeadline, BOUNDARY_SLACK_MS, CODE_IDENTITY_MS, GRANT_LOOKUP_MS,
    PREFLIGHT_MS, TARGET_CHECK_MS,
};

// Admission includes waiting for a record worker and its begin write under one deadline.
pub const CALL_RECORD_BEGIN_MS: u64 = RECORD_WRITE_MS + RECORD_COMPACT_MS + RECORD_SYNC_MS;
pub const CALL_RECORD_SETTLE_MS: u64 = RECORD_WRITE_MS + RECORD_COMPACT_MS + RECORD_SYNC_MS;
pub const RELEASE_BUDGET_MS: u64 = max(SYNTHETIC_RELEASE_MS, CDP_RELEASE_MS);
pub const IN_FLIGHT_MARGIN_MS: u64 = 5_000;
pub const MAX_CALL_RECORD_WORKERS: usize = 2;

pub const EGRESS_BUFFER: usize = 64;
// The floor is a contract for the local peer, not an assumed delivery rate.
// A slower peer or a backlog outside the channel fails at the reply deadline.
pub const EGRESS_MIN_BYTES_PER_S: u64 = 64 * 1024 * 1024;
pub const MAX_WIRE_FRAME_BYTES: u64 =
    4 + subc_protocol::HEADER_LEN as u64 + subc_protocol::MAX_FRAME_BODY_LEN as u64;
pub const EGRESS_FLUSH_MS: u64 = 1_000;
pub const EGRESS_SEND_MS: u64 = (2 * EGRESS_BUFFER as u64 * MAX_WIRE_FRAME_BYTES * 1_000)
    .div_ceil(EGRESS_MIN_BYTES_PER_S)
    + 2 * EGRESS_FLUSH_MS;

// A private-content mark is recorded in memory before a content reply is sent;
// writing it to disk may delay that reply by at most this phase, which fits
// inside the existing boundary slack. A write that misses the deadline does not
// hold the reply: the store instead answers every privacy query as marked until
// a later write succeeds. Covers both the wait for the single writer permit
// and the atomic write, including a file sync and, on Unix, a directory sync.
pub const PRIVATE_CONTENT_WRITE: Phase = Phase {
    name: "private_content_write",
    cap_ms: 500,
    count: 1,
};

pub const BROWSER_ACTIONS: [ActionBudget; 13] = [
    BROWSER_LAUNCH,
    BROWSER_OPEN_TAB,
    BROWSER_CLAIM_TAB,
    BROWSER_RELEASE_TAB,
    BROWSER_STATUS,
    BROWSER_CLOSE,
    BROWSER_NAVIGATE,
    BROWSER_SNAPSHOT,
    BROWSER_SCREENSHOT,
    BROWSER_SCROLL,
    BROWSER_CLICK,
    BROWSER_TYPE,
    BROWSER_CLICK_POINT,
];

pub fn browser(action: &str) -> Option<&'static ActionBudget> {
    if action == "press_key" {
        Some(&BROWSER_CLICK)
    } else {
        lookup(&BROWSER_ACTIONS, action)
    }
}

pub(crate) const fn max_user_action_ms() -> u64 {
    let mut result = 0;
    let mut i = 0;
    while i < USER_BROWSER_ACTIONS.len() {
        let action = USER_BROWSER_ACTIONS[i];
        result = max(
            result,
            action.work_ms + user_consent_count(action.action) * USER_CONSENT_MS,
        );
        i += 1;
    }
    result
}

#[test]
fn release_tab_funds_the_probe_and_dispatch_without_consent() {
    let args = serde_json::json!({"tab":"tab-1"});
    for budget in [
        browser("release_tab").unwrap(),
        user_browser_call("release_tab", &args).unwrap(),
    ] {
        assert_eq!(budget.action, "release_tab");
        assert_eq!(
            budget
                .phases
                .iter()
                .map(|phase| (phase.name, phase.count))
                .collect::<Vec<_>>(),
            [("preflight", 1), ("bridge_turn", 2), ("store", 1)]
        );
    }
    assert_eq!(user_consent_count("release_tab"), 0);
}

budget!(
    MANAGEMENT_WOULD_ASK,
    management::WOULD_ASK,
    [("grants", GRANT_LOOKUP_MS, 1)]
);
budget!(
    MANAGEMENT_OPEN_TARGET,
    management::OPEN_TARGET,
    [
        ("resolution", RESOLUTION_LIMIT_MS, 1),
        ("preflight", PREFLIGHT_MS, 1),
        ("revalidate", CODE_IDENTITY_MS, 1),
    ]
);
budget!(
    MANAGEMENT_OPEN_GRANT,
    management::OPEN_GRANT,
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("shared_computers", SHARED_COMPUTERS_MS, 1),
        ("store", STORE_MS, 1),
    ]
);
budget!(
    MANAGEMENT_PRESENT,
    management::PRESENT,
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("browser", HANDOFF_PRESENT_MS, 1),
        ("sign_in_record", STORE_MS, 1),
        // A scope can end just before the keyed hold is saved. The store
        // then saves both the pending hold and its ending.
        ("held_call", STORE_MS, 2),
        ("sign_in_cleanup", STORE_MS, 1),
    ]
);
budget!(
    MANAGEMENT_RESUME,
    management::RESUME,
    [
        ("metadata", GRANT_LOOKUP_MS, 1),
        ("browser", HANDOFF_CLOSE_MS, 1),
        ("sign_in_record", STORE_MS, 1),
        ("held_call", STORE_MS, 1),
    ]
);
budget!(
    MANAGEMENT_IMPORT_LOGIN,
    management::IMPORT_LOGIN,
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("discovery", IMPORT_DISCOVERY_PHASE_MS, 1),
        ("attachment", CDP_STEP_MS, 3),
        ("idle_URL", CDP_STEP_MS, 1),
        ("idle_close", TEARDOWN_MS, 1),
        ("transfer", IMPORT_TRANSFER_MS, 1),
        ("relaunch", BROWSER_LAUNCH_MS, 1),
        ("restore_navigation", BROWSER_NAVIGATE_ONLY.work_ms, 1),
        ("sign_in_record", STORE_MS, 1),
    ]
);
budget!(
    MANAGEMENT_CAPTURE_LOGIN,
    management::CAPTURE_LOGIN,
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("exclusion", EXCLUSION_COMMAND_MS, 3),
        ("launch", BROWSER_LAUNCH_MS, 1),
        ("login_navigation", BROWSER_NAVIGATE_ONLY.work_ms, 1),
        ("bring_to_front", CDP_STEP_MS, 1),
        ("Target.activateTarget", CDP_STEP_MS, 1),
        ("opening_cookies", CDP_STEP_MS, 1),
        ("verify", LOGIN_VERIFY_MS, 1),
        ("cookie_header", CDP_STEP_MS, 1),
        ("cleanup", TEARDOWN_MS, 1),
        ("deposit", VAULT_DEPOSIT_MS, 1),
        ("held_call", STORE_MS, 1),
    ]
);
budget!(
    MANAGEMENT_REBIND_PROFILE_ROOT,
    management::REBIND_PROFILE_ROOT,
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("preview", STORE_MS, 1),
        ("commit", STORE_MS, 1),
    ]
);
budget!(
    MANAGEMENT_CLEAR_LAUNCH_RECOVERY,
    management::CLEAR_LAUNCH_RECOVERY,
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("preview", STORE_MS, 1),
        ("launch_record", STORE_MS, 1),
    ]
);
budget!(
    MANAGEMENT_REVOKE_ACCESS,
    management::REVOKE_ACCESS,
    [("store", STORE_MS, 1), ("shared_store", SHARED_STORE_MS, 1),]
);
budget!(
    MANAGEMENT_PERMISSIONS_LIST,
    crate::permissions::LIST,
    [("store", STORE_MS, 1), ("labels", RESOLUTION_LIMIT_MS, 1)]
);
// One row is in one of the two files, and the shared one takes longer.
budget!(
    MANAGEMENT_PERMISSIONS_REVOKE,
    crate::permissions::REVOKE,
    [("store", SHARED_STORE_MS, 1)]
);
// It changes nothing, but it can be the first look at the records after a start.
budget!(
    MANAGEMENT_PERMISSIONS_RECORD,
    crate::permissions::RECORD,
    [("store", SHARED_STORE_MS, 1)]
);
budget!(
    MANAGEMENT_SHARED_RECORD_DELIVER,
    crate::fleet_permissions::operations::DELIVER,
    [
        ("tap_setting", SHARED_TAP_SETTING_MS, 1),
        ("store", SHARED_STORE_MS, 1)
    ]
);
budget!(
    MANAGEMENT_SHARED_RECORDS_HELD,
    crate::fleet_permissions::operations::HELD,
    [("store", SHARED_STORE_MS, 1)]
);
budget!(
    MANAGEMENT_FLEET_RECOVERY_INVENTORY,
    crate::fleet_permissions::operations::RECOVERY_INVENTORY,
    [("store", SHARED_STORE_MS, 1)]
);
budget!(
    MANAGEMENT_SHARED_RECORDS_CAUGHT_UP,
    crate::fleet_permissions::operations::CAUGHT_UP,
    [("store", SHARED_STORE_MS, 1)]
);
// An in-memory lookup and a non-blocking pipe write; nothing is stored.
budget!(
    MANAGEMENT_PRIVATE_CONTENT_QUERY,
    crate::private_content::QUERY,
    [("lookup", GRANT_LOOKUP_MS, 1)]
);
budget!(
    MANAGEMENT_SESSION_TURN_ENDED,
    management::SESSION_TURN_ENDED,
    [("lookup", GRANT_LOOKUP_MS, 1)]
);
budget!(
    MANAGEMENT_DISPLAY_READ,
    cortexkit_role_tool_display::DISPLAY_READ,
    [("catalog", 3_000, 1), ("lookup", GRANT_LOOKUP_MS, 1)]
);

budget!(
    MANAGEMENT_DETECT_BROWSER,
    management::DETECT_BROWSER,
    [("detect", BROWSER_DETECT_MS, 1)]
);

budget!(
    MANAGEMENT_RESTORE_HERE,
    management::RESTORE_HERE,
    [("store", STORE_MS, 1)]
);

#[cfg(mail_source_reviewed)]
budget!(
    MANAGEMENT_MAIL_ADDRESSES,
    mail::ADDRESSES,
    [("mail", mail::PAGE_MS, 1)]
);
#[cfg(mail_source_reviewed)]
budget!(
    MANAGEMENT_MAIL_STATE,
    mail::STATE,
    [("mail", mail::PAGE_MS, 1)]
);
#[cfg(mail_source_reviewed)]
budget!(
    MANAGEMENT_MAIL_WATCH,
    mail::WATCH,
    [("mail", mail::PAGE_MS, 1)]
);
#[cfg(mail_source_reviewed)]
budget!(MANAGEMENT_MAIL_GAP, mail::GAP, [("mail", mail::PAGE_MS, 1)]);
#[cfg(mail_source_reviewed)]
budget!(
    MANAGEMENT_MAIL_BATCH,
    mail::BATCH,
    [("mail", mail::BATCH_MS, 1)]
);

pub const MANAGEMENT_ACTIONS: [ActionBudget; management::OPERATIONS.len()] = [
    MANAGEMENT_DISPLAY_READ,
    MANAGEMENT_ABILITY_ACCESS_CHOICES,
    MANAGEMENT_ABILITY_ACCESS_GRANT,
    MANAGEMENT_ABILITY_ACCESS_REVOKE,
    MANAGEMENT_ABILITY_ACCESS_GET,
    MANAGEMENT_ABILITY_ACCESS_LIST,
    MANAGEMENT_ABILITY_ACCESS_GUIDES,
    MANAGEMENT_ABILITY_ACCESS_AUTOMATIONS,
    MANAGEMENT_WOULD_ASK,
    MANAGEMENT_OPEN_TARGET,
    MANAGEMENT_OPEN_GRANT,
    MANAGEMENT_IMPORT_LOGIN,
    MANAGEMENT_PRESENT,
    MANAGEMENT_RESUME,
    MANAGEMENT_REBIND_PROFILE_ROOT,
    MANAGEMENT_CAPTURE_LOGIN,
    MANAGEMENT_CLEAR_LAUNCH_RECOVERY,
    MANAGEMENT_DETECT_BROWSER,
    MANAGEMENT_RESTORE_HERE,
    MANAGEMENT_REVOKE_ACCESS,
    MANAGEMENT_PERMISSIONS_LIST,
    MANAGEMENT_PERMISSIONS_REVOKE,
    MANAGEMENT_PERMISSIONS_RECORD,
    MANAGEMENT_SHARED_RECORD_DELIVER,
    MANAGEMENT_SHARED_RECORDS_HELD,
    MANAGEMENT_FLEET_RECOVERY_INVENTORY,
    MANAGEMENT_SHARED_RECORDS_CAUGHT_UP,
    MANAGEMENT_PRIVATE_CONTENT_QUERY,
    MANAGEMENT_SESSION_TURN_ENDED,
    #[cfg(mail_source_reviewed)]
    MANAGEMENT_MAIL_ADDRESSES,
    #[cfg(mail_source_reviewed)]
    MANAGEMENT_MAIL_STATE,
    #[cfg(mail_source_reviewed)]
    MANAGEMENT_MAIL_WATCH,
    #[cfg(mail_source_reviewed)]
    MANAGEMENT_MAIL_GAP,
    #[cfg(mail_source_reviewed)]
    MANAGEMENT_MAIL_BATCH,
];
const FLAT_MANAGEMENT_ACTIONS: [ActionBudget; 6] = [
    MANAGEMENT_OPEN_GRANT,
    MANAGEMENT_PRESENT,
    MANAGEMENT_RESUME,
    MANAGEMENT_IMPORT_LOGIN,
    MANAGEMENT_CAPTURE_LOGIN,
    MANAGEMENT_REVOKE_ACCESS,
];

pub const fn max(a: u64, b: u64) -> u64 {
    if a > b {
        a
    } else {
        b
    }
}

const fn max_work(actions: &[ActionBudget]) -> u64 {
    let mut result = 0;
    let mut i = 0;
    while i < actions.len() {
        result = max(result, actions[i].work_ms);
        i += 1;
    }
    result
}

pub fn management(method: &str) -> Option<&'static ActionBudget> {
    lookup(&MANAGEMENT_ACTIONS, method)
}

pub const COMPUTER_MAX_WORK_MS: u64 = max_work(&COMPUTER_ACTIONS);
pub const BROWSER_MAX_WORK_MS: u64 = max(
    max(max_work(&BROWSER_ACTIONS), max_work(&USER_BROWSER_ACTIONS)),
    max_work(&FLAT_MANAGEMENT_ACTIONS),
);
// Keep work and consent from the same action together when finding the reply
// maximum. The action with the longest work need not ask the most questions.
pub const BROWSER_MAX_ACTION_MS: u64 = max(
    max(
        max_work(&BROWSER_ACTIONS),
        max_work(&FLAT_MANAGEMENT_ACTIONS),
    ) + CONSENT_PARK_LIMIT_MS,
    max_user_action_ms(),
);
pub const COMPUTER_QUEUE_WAIT_LIMIT_MS: u64 = CONSENT_PARK_LIMIT_MS
    + COMPUTER_MAX_WORK_MS
    + RELEASE_BUDGET_MS
    + BOUNDARY_SLACK_MS
    + RESOLUTION_LIMIT_MS;
// Keep the conversation queue's existing own-browser wait ceiling independent
// of extension transport allowances. A queued call can safely refuse before
// dispatch even when a preceding extension call is still running; increasing
// this wait with every action allowance would only delay that safe refusal.
pub const BROWSER_QUEUE_WAIT_LIMIT_MS: u64 = CONSENT_PARK_LIMIT_MS
    + max(
        max_work(&BROWSER_ACTIONS),
        max_work(&FLAT_MANAGEMENT_ACTIONS),
    )
    + RELEASE_BUDGET_MS
    + BOUNDARY_SLACK_MS;
pub const TERMINAL_SUFFIX_MS: u64 = RELEASE_BUDGET_MS + CALL_RECORD_SETTLE_MS + EGRESS_SEND_MS;

const fn reply_max_ms(queue_ms: u64, park_ms: u64, work_ms: u64) -> u64 {
    CALL_RECORD_BEGIN_MS + queue_ms + park_ms + work_ms + TERMINAL_SUFFIX_MS
}

// Both tool sums are admission + queue + park + work + release + settle + egress.
// Admission counts the shared worker-wait and begin-write deadline only once.
// computer_use: 6,000 + 264,300 + 120,000 + 131,300 + 6,000 + 6,000
// + 130,001 = 663,601 ms. open_app's 120,000-ms launch ceiling dominates
// work and queue; its 131,300 ms of work includes up to 1,000 ms to wait for
// another call to release control of focus and 300 ms to bring the app forward.
// Egress covers the current writer batch, the queued channel buffer at
// EGRESS_MIN_BYTES_PER_S, and two flushes.
pub const COMPUTER_REPLY_MAX_MS: u64 = reply_max_ms(
    COMPUTER_QUEUE_WAIT_LIMIT_MS,
    COMPUTER_MAX_PARK_MS,
    COMPUTER_MAX_WORK_MS,
);
// browser_use: 6,000 + 423,000 + 360,000 + 208,000 + 6,000 + 6,000
// + 130,001 = 1,139,001 ms. User click_point dominates: its 360,000-ms park
// covers three permission questions. Sign-in does not hold a call open:
// its initial reply does not wait for the person to finish logging in; that
// eventual sign-in result is delivered after the original call has returned.
// EGRESS_SEND_MS reserves time to write both the current reply batch and the
// channel's queued replies at EGRESS_MIN_BYTES_PER_S, including two flushes.
pub const BROWSER_REPLY_MAX_MS: u64 =
    reply_max_ms(BROWSER_QUEUE_WAIT_LIMIT_MS, 0, BROWSER_MAX_ACTION_MS);
pub const COMPUTER_ENVELOPE_MS: u64 = COMPUTER_REPLY_MAX_MS - TERMINAL_SUFFIX_MS;
pub const BROWSER_ENVELOPE_MS: u64 = BROWSER_REPLY_MAX_MS - TERMINAL_SUFFIX_MS;
pub const MAX_ACTION_WORK_MS: u64 = max(
    max(COMPUTER_MAX_WORK_MS, BROWSER_MAX_WORK_MS),
    max_work(&MANAGEMENT_ACTIONS),
);
const _: () = assert!(MAX_ACTION_WORK_MS == cerebellum_core::budgets::UNMANAGED_ACTION_WORK_MS);
// The in-flight gauge excludes queue waits and parks on the person. Reserve
// active work and bounded release, then a scheduling margin; reply delivery
// allowances must not delay detecting an action whose work has stopped.
pub const IN_FLIGHT_AGE_STALE_MS: u64 =
    MAX_ACTION_WORK_MS + RELEASE_BUDGET_MS + IN_FLIGHT_MARGIN_MS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManagementLimits {
    pub method: &'static str,
    pub work_ms: u64,
    pub queue_wait_ms: u64,
    pub park_ms: u64,
    pub envelope_ms: u64,
    pub reply_max_ms: u64,
}

const fn management_limits(
    budget: ActionBudget,
    queue_wait_ms: u64,
    park_ms: u64,
) -> ManagementLimits {
    let reply_max_ms = reply_max_ms(queue_wait_ms, park_ms, budget.work_ms);
    ManagementLimits {
        method: budget.action,
        work_ms: budget.work_ms,
        queue_wait_ms,
        park_ms,
        envelope_ms: reply_max_ms - TERMINAL_SUFFIX_MS,
        reply_max_ms,
    }
}

// Browser methods wait behind earlier browser calls in the conversation;
// abilities wait for their shared platform runner or helper instead.
// Park allowances cover waiting for the person to
// answer consent or complete sign-in. OPEN_GRANT, REBIND_PROFILE_ROOT and
// CLEAR_LAUNCH_RECOVERY ask on spawned tasks after the Management reply,
// so those replies need no park allowance.
pub const MANAGEMENT_LIMITS: [ManagementLimits; crate::management::OPERATIONS.len()] = [
    management_limits(MANAGEMENT_DISPLAY_READ, 0, 0),
    management_limits(
        MANAGEMENT_ABILITY_ACCESS_CHOICES,
        10_000,
        CONSENT_PARK_LIMIT_MS,
    ),
    management_limits(MANAGEMENT_ABILITY_ACCESS_GRANT, 0, ABILITY_GRANT_CONFIRM_MS),
    management_limits(MANAGEMENT_ABILITY_ACCESS_REVOKE, 0, 0),
    management_limits(MANAGEMENT_ABILITY_ACCESS_GET, 0, 0),
    management_limits(MANAGEMENT_ABILITY_ACCESS_LIST, 0, 0),
    management_limits(MANAGEMENT_ABILITY_ACCESS_GUIDES, 0, 0),
    management_limits(MANAGEMENT_ABILITY_ACCESS_AUTOMATIONS, 0, 0),
    management_limits(MANAGEMENT_WOULD_ASK, 0, 0),
    management_limits(MANAGEMENT_OPEN_TARGET, 0, CONSENT_PARK_LIMIT_MS),
    management_limits(MANAGEMENT_OPEN_GRANT, BROWSER_QUEUE_WAIT_LIMIT_MS, 0),
    management_limits(
        MANAGEMENT_IMPORT_LOGIN,
        BROWSER_QUEUE_WAIT_LIMIT_MS,
        CONSENT_PARK_LIMIT_MS,
    ),
    management_limits(MANAGEMENT_PRESENT, BROWSER_QUEUE_WAIT_LIMIT_MS, 0),
    management_limits(MANAGEMENT_RESUME, BROWSER_QUEUE_WAIT_LIMIT_MS, 0),
    management_limits(
        MANAGEMENT_REBIND_PROFILE_ROOT,
        BROWSER_QUEUE_WAIT_LIMIT_MS,
        0,
    ),
    management_limits(
        MANAGEMENT_CAPTURE_LOGIN,
        BROWSER_QUEUE_WAIT_LIMIT_MS,
        BROWSER_MAX_PARK_MS,
    ),
    management_limits(
        MANAGEMENT_CLEAR_LAUNCH_RECOVERY,
        BROWSER_QUEUE_WAIT_LIMIT_MS,
        0,
    ),
    management_limits(MANAGEMENT_DETECT_BROWSER, 0, 0),
    management_limits(MANAGEMENT_RESTORE_HERE, 0, 0),
    management_limits(MANAGEMENT_REVOKE_ACCESS, BROWSER_QUEUE_WAIT_LIMIT_MS, 0),
    management_limits(MANAGEMENT_PERMISSIONS_LIST, 0, 0),
    management_limits(MANAGEMENT_PERMISSIONS_REVOKE, 0, 0),
    management_limits(MANAGEMENT_PERMISSIONS_RECORD, 0, 0),
    management_limits(MANAGEMENT_SHARED_RECORD_DELIVER, 0, 0),
    management_limits(MANAGEMENT_SHARED_RECORDS_HELD, 0, 0),
    management_limits(MANAGEMENT_FLEET_RECOVERY_INVENTORY, 0, 0),
    management_limits(MANAGEMENT_SHARED_RECORDS_CAUGHT_UP, 0, 0),
    management_limits(MANAGEMENT_PRIVATE_CONTENT_QUERY, 0, 0),
    management_limits(MANAGEMENT_SESSION_TURN_ENDED, 0, 0),
    #[cfg(mail_source_reviewed)]
    mail_limits(mail::ADDRESSES, mail::PAGE_MS),
    #[cfg(mail_source_reviewed)]
    mail_limits(mail::STATE, mail::PAGE_MS),
    #[cfg(mail_source_reviewed)]
    mail_limits(mail::WATCH, mail::PAGE_MS),
    #[cfg(mail_source_reviewed)]
    mail_limits(mail::GAP, mail::PAGE_MS),
    #[cfg(mail_source_reviewed)]
    mail_limits(mail::BATCH, mail::BATCH_MS),
];

#[cfg(mail_source_reviewed)]
use crate::management_dispatch::mail_source as mail;

// Mail reserves space on the actual writer within its own receive-to-reply
// bound. It never parks for consent or enters the generic call-record path.
#[cfg(mail_source_reviewed)]
const fn mail_limits(method: &'static str, ms: u64) -> ManagementLimits {
    ManagementLimits {
        method,
        work_ms: ms,
        queue_wait_ms: 0,
        park_ms: 0,
        envelope_ms: ms,
        reply_max_ms: ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::management_dispatch::ability_access;
    use std::time::{Duration, Instant};

    #[test]
    fn paced_text_limit_reserves_posting_overhead_within_45_seconds() {
        assert_eq!(TYPE_MAX_CHARACTERS, 2_000);
        let longest_pacing = (TYPE_MAX_CHARACTERS as u64 - 1) * TYPE_CHARACTER_INTERVAL_MS;
        assert!(longest_pacing + SYNTHETIC_POST_PHASE_MS <= TYPE_POST_PHASE_MS);
        const {
            assert!(TYPE_POST_PHASE_MS <= 45_000);
            assert!(
                TYPE_POST_PHASE_MS
                    + CURSOR_ARRIVAL_MS
                    + AX_STEP_MS
                    + COMPUTER_SETTLE_MS
                    + COMPUTER_OBSERVE_MS
                    + RELEASE_BUDGET_MS
                    < 60_000
            );
        }
        assert_eq!(COMPUTER_REPLY_MAX_MS, 663_601);
    }

    #[test]
    fn every_budget_is_the_const_sum_of_its_phases() {
        for entry in COMPUTER_ACTIONS
            .iter()
            .chain(&BROWSER_ACTIONS)
            .chain(&MANAGEMENT_ACTIONS)
            .chain([&BROWSER_NAVIGATE_ONLY])
        {
            assert!(!entry.phases.is_empty(), "{}", entry.action);
            assert!(entry
                .phases
                .iter()
                .all(|phase| phase.cap_ms > 0 && phase.count > 0));
            assert_eq!(
                entry.work_ms,
                entry
                    .phases
                    .iter()
                    .map(|phase| phase.cap_ms * phase.count)
                    .sum::<u64>(),
                "{}",
                entry.action
            );
        }
    }

    #[test]
    fn the_cursor_arrival_budget_is_the_read_plus_the_longest_arrival_the_timeline_gives() {
        use cerebellum_computer::cursor::tip_arrival_ms;
        // Every distance, Reduce Motion setting and first-or-later event the
        // badge can be sent with: the longest arrival among them, after the
        // geometry read's 50 ms, is the budget.
        let mut longest = 0.0_f64;
        for distance in [0.0, 1.0, 400.0, 1_080.0, 10_000.0, f64::MAX, f64::NAN] {
            for first in [false, true] {
                for reduce_motion in [false, true] {
                    longest = longest.max(tip_arrival_ms(distance, first, reduce_motion));
                }
            }
        }
        assert_eq!(CURSOR_ARRIVAL_MS, 50 + longest as u64);
        assert_eq!(CURSOR_ARRIVAL_MS, 1_090);
        // The wait never changes the computer reply bound: open_app's launch
        // still dominates the work every computer action can take.
        assert_eq!(COMPUTER_MAX_WORK_MS, COMPUTER_OPEN_APP.work_ms);
        const { assert!(COMPUTER_PRESS_ELEMENT.work_ms < COMPUTER_MAX_WORK_MS) };
    }

    #[test]
    fn computer_phase_accounting_matches_each_path() {
        let expected = [
            (
                COMPUTER_READ_STATE,
                PREFLIGHT_MS
                    + FRONTING_LOCK_WAIT_MS
                    + FRONT_WAIT_MS
                    + 2 * AX_STEP_MS
                    + SHELL_RETRY_PHASE_MS
                    + AX_MENU_PHASE_MS
                    + FRONTING_READ_MS
                    + COMPUTER_SETTLE_MS
                    + CAPTURE_IMAGE_MS,
            ),
            (COMPUTER_WAIT, PREFLIGHT_MS + WAIT_MS + AX_STEP_MS),
            (
                COMPUTER_OPEN_APP,
                PREFLIGHT_MS
                    + INVENTORY_MS
                    + TARGET_CHECK_MS
                    + FRONTING_LOCK_WAIT_MS
                    + FRONT_WAIT_MS
                    + OPEN_APP_LAUNCH_MS
                    + AX_STEP_MS,
            ),
            (COMPUTER_LIST_APPS, AX_STEP_MS + INVENTORY_MS),
            (
                COMPUTER_PRESS_ELEMENT,
                PREFLIGHT_MS
                    + FRONTING_LOCK_WAIT_MS
                    + FRONT_WAIT_MS
                    + MAX_ELEMENT_PRESSES
                        * (2 * AX_STEP_MS
                            + CURSOR_ARRIVAL_MS
                            + ENABLE_POLL_MS
                            + COMPUTER_SETTLE_MS
                            + RESTORE_AX_MS
                            + COMPUTER_OBSERVE_MS),
            ),
            (
                COMPUTER_PRESS_POINT,
                PREFLIGHT_MS
                    + CURSOR_ARRIVAL_MS
                    + FRONTING_LOCK_WAIT_MS
                    + FRONT_WAIT_MS
                    + 3 * AX_STEP_MS
                    + ENABLE_POLL_MS
                    + COMPUTER_SETTLE_MS
                    + RESTORE_AX_MS
                    + COMPUTER_OBSERVE_MS,
            ),
            (
                COMPUTER_WRITE_TEXT,
                PREFLIGHT_MS
                    + CURSOR_ARRIVAL_MS
                    + FRONTING_LOCK_WAIT_MS
                    + FRONT_WAIT_MS
                    + 3 * AX_STEP_MS
                    + TYPE_POST_PHASE_MS
                    + COMPUTER_SETTLE_MS
                    + COMPUTER_OBSERVE_MS,
            ),
            (
                COMPUTER_TYPE,
                PREFLIGHT_MS
                    + CURSOR_ARRIVAL_MS
                    + FRONTING_LOCK_WAIT_MS
                    + FRONT_WAIT_MS
                    + 3 * AX_STEP_MS
                    + FRONTING_BRACKET_MS
                    + TYPE_POST_PHASE_MS
                    + COMPUTER_SETTLE_MS
                    + COMPUTER_OBSERVE_MS,
            ),
            (
                COMPUTER_KEYS,
                PREFLIGHT_MS
                    + CURSOR_ARRIVAL_MS
                    + FRONTING_LOCK_WAIT_MS
                    + FRONT_WAIT_MS
                    + FRONTING_BRACKET_MS
                    + AX_STEP_MS
                    + SYNTHETIC_POST_PHASE_MS
                    + COMPUTER_SETTLE_MS
                    + 1_500,
            ),
            (
                COMPUTER_TAKEOVER_MOVE,
                PREFLIGHT_MS + 3 * AX_STEP_MS + SYNTHETIC_POST_PHASE_MS + 200,
            ),
            (
                COMPUTER_TAKEOVER_CLICK,
                PREFLIGHT_MS
                    + FRONTING_LOCK_WAIT_MS
                    + 3 * AX_STEP_MS
                    + SYNTHETIC_POST_PHASE_MS
                    + 200,
            ),
            (
                COMPUTER_TAKEOVER_DRAG,
                PREFLIGHT_MS + 3 * AX_STEP_MS + SYNTHETIC_POST_PHASE_MS + 2_000,
            ),
            (
                COMPUTER_TAKEOVER_SCROLL,
                PREFLIGHT_MS + 3 * AX_STEP_MS + SYNTHETIC_POST_PHASE_MS + 500,
            ),
        ];
        assert_eq!(expected.len(), COMPUTER_ACTIONS.len());
        for (budget, total) in expected {
            assert_eq!(budget.work_ms, total, "{}", budget.action);
        }
    }

    #[test]
    fn browser_phase_accounting_includes_helpers_and_read_page() {
        let expected = [
            (BROWSER_LAUNCH, PREFLIGHT_MS + BROWSER_LAUNCH_MS + STORE_MS),
            (BROWSER_OPEN_TAB, PREFLIGHT_MS + 60_000),
            (BROWSER_CLAIM_TAB, PREFLIGHT_MS + 60_000),
            (BROWSER_RELEASE_TAB, PREFLIGHT_MS + 2 * 60_000 + STORE_MS),
            (BROWSER_STATUS, GRANT_LOOKUP_MS),
            (
                BROWSER_SCROLL,
                PREFLIGHT_MS
                    + ATTACHMENT_MS
                    + COMMITTED_DOCUMENT_MS
                    + FRAME_DISCOVERY_PHASE_MS
                    + 3 * CDP_STEP_MS
                    + 2_000,
            ),
            (BROWSER_CLOSE, PREFLIGHT_MS + TEARDOWN_MS),
            (
                BROWSER_NAVIGATE_ONLY,
                PREFLIGHT_MS
                    + ATTACHMENT_MS
                    + 3 * CDP_STEP_MS
                    + NAVIGATION_SETTLE_MS
                    + DIALOG_DISMISS_PHASE_MS,
            ),
            (
                BROWSER_NAVIGATE,
                BROWSER_NAVIGATE_ONLY.work_ms + BROWSER_SNAPSHOT.work_ms,
            ),
            (
                BROWSER_SNAPSHOT,
                PREFLIGHT_MS
                    + ATTACHMENT_MS
                    + COMMITTED_DOCUMENT_MS
                    + FRAME_DISCOVERY_PHASE_MS
                    + 8 * CDP_STEP_MS
                    + AX_CHILDREN_PHASE_MS
                    + FRAME_SNAPSHOT_PHASE_MS,
            ),
            (
                BROWSER_SCREENSHOT,
                PREFLIGHT_MS + ATTACHMENT_MS + COMMITTED_DOCUMENT_MS + 5 * CDP_STEP_MS,
            ),
            (
                BROWSER_CLICK,
                PREFLIGHT_MS
                    + ATTACHMENT_MS
                    + COMMITTED_DOCUMENT_MS
                    + FRAME_DISCOVERY_PHASE_MS
                    + 12 * CDP_STEP_MS
                    + CLICK_CANDIDATES_PHASE_MS
                    + NAVIGATION_SETTLE_MS
                    + DIALOG_DISMISS_PHASE_MS,
            ),
            (
                BROWSER_TYPE,
                PREFLIGHT_MS + ATTACHMENT_MS + 21 * CDP_STEP_MS + 2 * FRAME_DISCOVERY_PHASE_MS,
            ),
            (
                BROWSER_CLICK_POINT,
                PREFLIGHT_MS
                    + ATTACHMENT_MS
                    + COMMITTED_DOCUMENT_MS
                    + 13 * CDP_STEP_MS
                    + 2 * FRAME_POINT_PHASE_MS
                    + NAVIGATION_SETTLE_MS
                    + DIALOG_DISMISS_PHASE_MS,
            ),
        ];
        assert_eq!(expected.len(), BROWSER_ACTIONS.len() + 1);
        for (budget, total) in expected {
            assert_eq!(budget.work_ms, total, "{}", budget.action);
        }
        assert_eq!(
            BROWSER_CLICK
                .phases
                .iter()
                .find(|phase| phase.name == "label_candidates")
                .unwrap()
                .cap_ms,
            CLICK_CANDIDATES_PHASE_MS
        );
    }

    #[test]
    fn management_phase_accounting_matches_each_path() {
        let expected = [
            (MANAGEMENT_WOULD_ASK, GRANT_LOOKUP_MS),
            (
                MANAGEMENT_OPEN_TARGET,
                RESOLUTION_LIMIT_MS + PREFLIGHT_MS + CODE_IDENTITY_MS,
            ),
            (
                MANAGEMENT_OPEN_GRANT,
                PREFLIGHT_MS + SHARED_COMPUTERS_MS + STORE_MS,
            ),
            (
                MANAGEMENT_PRESENT,
                PREFLIGHT_MS + HANDOFF_PRESENT_MS + 4 * STORE_MS,
            ),
            (
                MANAGEMENT_RESUME,
                GRANT_LOOKUP_MS + HANDOFF_CLOSE_MS + 2 * STORE_MS,
            ),
            (
                MANAGEMENT_IMPORT_LOGIN,
                PREFLIGHT_MS
                    + IMPORT_DISCOVERY_PHASE_MS
                    + ATTACHMENT_MS
                    + CDP_STEP_MS
                    + TEARDOWN_MS
                    + IMPORT_TRANSFER_MS
                    + BROWSER_LAUNCH_MS
                    + BROWSER_NAVIGATE_ONLY.work_ms
                    + STORE_MS,
            ),
            (
                MANAGEMENT_CAPTURE_LOGIN,
                PREFLIGHT_MS
                    + 3 * EXCLUSION_COMMAND_MS
                    + BROWSER_LAUNCH_MS
                    + BROWSER_NAVIGATE_ONLY.work_ms
                    + 4 * CDP_STEP_MS
                    + LOGIN_VERIFY_MS
                    + TEARDOWN_MS
                    + VAULT_DEPOSIT_MS
                    + STORE_MS,
            ),
            (MANAGEMENT_REBIND_PROFILE_ROOT, PREFLIGHT_MS + 2 * STORE_MS),
            (
                MANAGEMENT_CLEAR_LAUNCH_RECOVERY,
                PREFLIGHT_MS + 2 * STORE_MS,
            ),
            (MANAGEMENT_REVOKE_ACCESS, STORE_MS + SHARED_STORE_MS),
            (MANAGEMENT_DETECT_BROWSER, 10_000),
            (MANAGEMENT_RESTORE_HERE, STORE_MS),
            (MANAGEMENT_PERMISSIONS_LIST, STORE_MS + RESOLUTION_LIMIT_MS),
            (MANAGEMENT_PERMISSIONS_REVOKE, SHARED_STORE_MS),
            (MANAGEMENT_PERMISSIONS_RECORD, SHARED_STORE_MS),
            (
                MANAGEMENT_SHARED_RECORD_DELIVER,
                SHARED_TAP_SETTING_MS + SHARED_STORE_MS,
            ),
            (MANAGEMENT_SHARED_RECORDS_HELD, SHARED_STORE_MS),
            (MANAGEMENT_FLEET_RECOVERY_INVENTORY, SHARED_STORE_MS),
            (MANAGEMENT_SHARED_RECORDS_CAUGHT_UP, SHARED_STORE_MS),
            (MANAGEMENT_PRIVATE_CONTENT_QUERY, GRANT_LOOKUP_MS),
            (MANAGEMENT_DISPLAY_READ, 3_000 + GRANT_LOOKUP_MS),
            (MANAGEMENT_SESSION_TURN_ENDED, GRANT_LOOKUP_MS),
            (MANAGEMENT_ABILITY_ACCESS_CHOICES, 10_000 + STORE_MS),
            (
                MANAGEMENT_ABILITY_ACCESS_GRANT,
                10_000 - CALL_RECORD_BEGIN_MS,
            ),
            (MANAGEMENT_ABILITY_ACCESS_REVOKE, 2 * STORE_MS),
            (MANAGEMENT_ABILITY_ACCESS_GET, STORE_MS),
            (MANAGEMENT_ABILITY_ACCESS_LIST, STORE_MS),
            (MANAGEMENT_ABILITY_ACCESS_GUIDES, STORE_MS),
            (MANAGEMENT_ABILITY_ACCESS_AUTOMATIONS, STORE_MS),
            #[cfg(mail_source_reviewed)]
            (MANAGEMENT_MAIL_ADDRESSES, 10_000),
            #[cfg(mail_source_reviewed)]
            (MANAGEMENT_MAIL_STATE, 10_000),
            #[cfg(mail_source_reviewed)]
            (MANAGEMENT_MAIL_WATCH, 10_000),
            #[cfg(mail_source_reviewed)]
            (MANAGEMENT_MAIL_GAP, 10_000),
            #[cfg(mail_source_reviewed)]
            (MANAGEMENT_MAIL_BATCH, 20_000),
        ];
        assert_eq!(expected.len(), MANAGEMENT_ACTIONS.len());
        for (budget, total) in expected {
            assert_eq!(budget.work_ms, total, "{}", budget.action);
        }
        assert_eq!(
            MANAGEMENT_ACTIONS.map(|budget| budget.action),
            management::OPERATIONS
        );
        let [detect] = MANAGEMENT_ACTIONS
            .iter()
            .filter(|budget| budget.action == "browser.detect")
            .collect::<Vec<_>>()[..]
        else {
            panic!("expected one browser.detect budget")
        };
        assert_eq!(detect.phases.len(), 1);
        assert_eq!(detect.phases[0].cap_ms, 10_000);
        assert_eq!(detect.phases[0].count, 1);
        assert!(FLAT_MANAGEMENT_ACTIONS
            .iter()
            .all(|budget| budget.action != "browser.detect"));
    }

    #[test]
    fn needs_front_shortcut_replies_fit_the_advertised_deadline() {
        for budget in [COMPUTER_TYPE, COMPUTER_KEYS] {
            let fronting = budget
                .phases
                .iter()
                .find(|phase| phase.name == "fronting")
                .unwrap();
            assert_eq!(fronting.cap_ms, FRONTING_BRACKET_MS);
            assert_eq!(fronting.count, 1);
            let reply_ms = reply_max_ms(
                COMPUTER_QUEUE_WAIT_LIMIT_MS,
                COMPUTER_MAX_PARK_MS,
                budget.work_ms,
            );
            assert!(reply_ms <= COMPUTER_REPLY_MAX_MS, "{}", budget.action);
        }
    }

    #[test]
    fn derived_tool_limits_equal_their_formulas() {
        assert_eq!(
            COMPUTER_MAX_WORK_MS,
            COMPUTER_ACTIONS
                .iter()
                .map(|entry| entry.work_ms)
                .max()
                .unwrap()
        );
        assert_eq!(
            BROWSER_MAX_WORK_MS,
            BROWSER_ACTIONS
                .iter()
                .chain(&USER_BROWSER_ACTIONS)
                .chain(&FLAT_MANAGEMENT_ACTIONS)
                .map(|entry| entry.work_ms)
                .max()
                .unwrap()
        );
        assert_eq!(
            COMPUTER_QUEUE_WAIT_LIMIT_MS,
            CONSENT_PARK_LIMIT_MS
                + COMPUTER_MAX_WORK_MS
                + RELEASE_BUDGET_MS
                + BOUNDARY_SLACK_MS
                + RESOLUTION_LIMIT_MS
        );
        assert_eq!(
            BROWSER_QUEUE_WAIT_LIMIT_MS,
            CONSENT_PARK_LIMIT_MS
                + max(
                    max_work(&BROWSER_ACTIONS),
                    max_work(&FLAT_MANAGEMENT_ACTIONS)
                )
                + RELEASE_BUDGET_MS
                + BOUNDARY_SLACK_MS
        );
        assert_eq!(COMPUTER_MAX_PARK_MS, CONSENT_PARK_LIMIT_MS);
        assert_eq!(BROWSER_MAX_PARK_MS, 3 * USER_CONSENT_MS);
        let key_work = user_browser("press_key").unwrap().work_ms;
        let key_consent = user_consent_count("press_key") * USER_CONSENT_MS;
        assert_eq!(key_work, 166_000);
        assert_eq!(key_consent, 3 * USER_CONSENT_MS);
        assert!(key_work + key_consent <= BROWSER_MAX_ACTION_MS);
        for (reply, queue, park, work, envelope) in [
            (
                COMPUTER_REPLY_MAX_MS,
                COMPUTER_QUEUE_WAIT_LIMIT_MS,
                COMPUTER_MAX_PARK_MS,
                COMPUTER_MAX_WORK_MS,
                COMPUTER_ENVELOPE_MS,
            ),
            (
                BROWSER_REPLY_MAX_MS,
                BROWSER_QUEUE_WAIT_LIMIT_MS,
                0,
                BROWSER_MAX_ACTION_MS,
                BROWSER_ENVELOPE_MS,
            ),
        ] {
            assert_eq!(
                reply,
                CALL_RECORD_BEGIN_MS
                    + queue
                    + park
                    + work
                    + RELEASE_BUDGET_MS
                    + CALL_RECORD_SETTLE_MS
                    + EGRESS_SEND_MS
            );
            assert_eq!(envelope, CALL_RECORD_BEGIN_MS + queue + park + work);
        }
        assert_eq!(COMPUTER_MAX_WORK_MS, 131_300);
        assert_eq!(COMPUTER_QUEUE_WAIT_LIMIT_MS, 264_300);
        assert_eq!(COMPUTER_REPLY_MAX_MS, 663_601);
        assert_eq!(COMPUTER_ENVELOPE_MS, 521_600);
        assert_eq!(BROWSER_REPLY_MAX_MS, 1_091_001);
    }

    #[test]
    fn in_flight_age_stale_ms_uses_only_work_release_and_margin() {
        let longest_work = COMPUTER_ACTIONS
            .iter()
            .chain(&BROWSER_ACTIONS)
            .chain(&MANAGEMENT_ACTIONS)
            .map(|budget| budget.work_ms)
            .max()
            .unwrap();
        assert_eq!(MAX_ACTION_WORK_MS, longest_work);
        assert_eq!(
            IN_FLIGHT_AGE_STALE_MS,
            longest_work + RELEASE_BUDGET_MS + IN_FLIGHT_MARGIN_MS
        );
        assert_eq!(IN_FLIGHT_AGE_STALE_MS, 297_000);
    }

    #[test]
    fn longest_work_and_release_remain_healthy_until_the_margin_expires() {
        use cerebellum_core::clock::{FakeClock, MonotonicClock};
        use cerebellum_core::health::{health_check_with_clock, HealthState};
        use subc_protocol::session::HealthStatus;

        let state = HealthState::with_config(crate::HealthConfig {
            dispatch_heartbeat_stale_ms: 100,
            queue_age_stale_ms: 30_000,
            in_flight_age_stale_ms: IN_FLIGHT_AGE_STALE_MS,
        });
        let mut clock = FakeClock::new();
        state.stamp_oldest_in_flight(Some(clock.now()));
        let longest_work = COMPUTER_ACTIONS
            .iter()
            .chain(&BROWSER_ACTIONS)
            .chain(&MANAGEMENT_ACTIONS)
            .map(|budget| budget.work_ms)
            .max()
            .unwrap();
        let active_ms = longest_work + RELEASE_BUDGET_MS;
        let stale_after_ms = active_ms + IN_FLIGHT_MARGIN_MS;
        let mut previous_age_ms = 0;
        for (age_ms, expected) in [
            (active_ms, HealthStatus::Ok),
            (stale_after_ms, HealthStatus::Ok),
            (stale_after_ms + 1, HealthStatus::Degraded),
        ] {
            clock.advance(Duration::from_millis(age_ms - previous_age_ms));
            state.stamp_heartbeat_with_clock(&clock);
            let report = health_check_with_clock(&state, &clock);
            assert_eq!(report.status, expected, "in-flight age {age_ms} ms");
            assert_eq!(
                report.ages.oldest_in_flight_age,
                Some(Duration::from_millis(age_ms))
            );
            previous_age_ms = age_ms;
        }
    }

    #[test]
    fn management_parks_and_envelopes_are_exhaustive() {
        let expected = [
            (management::WOULD_ASK, 0, 0),
            (management::OPEN_TARGET, 0, CONSENT_PARK_LIMIT_MS),
            (management::OPEN_GRANT, BROWSER_QUEUE_WAIT_LIMIT_MS, 0),
            (
                management::IMPORT_LOGIN,
                BROWSER_QUEUE_WAIT_LIMIT_MS,
                CONSENT_PARK_LIMIT_MS,
            ),
            (management::PRESENT, BROWSER_QUEUE_WAIT_LIMIT_MS, 0),
            (management::RESUME, BROWSER_QUEUE_WAIT_LIMIT_MS, 0),
            (
                management::REBIND_PROFILE_ROOT,
                BROWSER_QUEUE_WAIT_LIMIT_MS,
                0,
            ),
            (
                management::CAPTURE_LOGIN,
                BROWSER_QUEUE_WAIT_LIMIT_MS,
                BROWSER_MAX_PARK_MS,
            ),
            (
                management::CLEAR_LAUNCH_RECOVERY,
                BROWSER_QUEUE_WAIT_LIMIT_MS,
                0,
            ),
            (management::REVOKE_ACCESS, BROWSER_QUEUE_WAIT_LIMIT_MS, 0),
            (management::DETECT_BROWSER, 0, 0),
            (management::RESTORE_HERE, 0, 0),
            (crate::permissions::LIST, 0, 0),
            (crate::permissions::REVOKE, 0, 0),
            (crate::permissions::RECORD, 0, 0),
            (crate::fleet_permissions::operations::DELIVER, 0, 0),
            (crate::fleet_permissions::operations::HELD, 0, 0),
            (
                crate::fleet_permissions::operations::RECOVERY_INVENTORY,
                0,
                0,
            ),
            (crate::fleet_permissions::operations::CAUGHT_UP, 0, 0),
            (crate::private_content::QUERY, 0, 0),
            (cortexkit_role_tool_display::DISPLAY_READ, 0, 0),
            (management::SESSION_TURN_ENDED, 0, 0),
            (ability_access::CHOICES, 10_000, CONSENT_PARK_LIMIT_MS),
            (ability_access::GRANT, 0, 290_000),
            (ability_access::REVOKE, 0, 0),
            (ability_access::GET, 0, 0),
            (ability_access::LIST, 0, 0),
            (ability_access::GUIDES, 0, 0),
            (ability_access::AUTOMATIONS, 0, 0),
        ];
        assert_eq!(
            MANAGEMENT_LIMITS.map(|limits| limits.method),
            management::OPERATIONS
        );
        assert_eq!(
            MANAGEMENT_LIMITS
                .iter()
                .filter(|limits| limits.method == "browser.detect")
                .count(),
            1
        );
        assert_eq!(
            expected.len() + 5 * cfg!(mail_source_reviewed) as usize,
            MANAGEMENT_LIMITS.len()
        );
        for (method, queue, park) in expected {
            let limits = management::call_limits(method).unwrap();
            assert_eq!(limits.queue_wait_ms, queue, "{method}");
            assert_eq!(limits.park_ms, park, "{method}");
            assert_eq!(limits.work_ms, management(method).unwrap().work_ms);
            assert_eq!(
                limits.reply_max_ms,
                CALL_RECORD_BEGIN_MS
                    + queue
                    + park
                    + limits.work_ms
                    + RELEASE_BUDGET_MS
                    + CALL_RECORD_SETTLE_MS
                    + EGRESS_SEND_MS,
                "{method}"
            );
            assert_eq!(
                limits.envelope_ms,
                CALL_RECORD_BEGIN_MS + queue + park + limits.work_ms,
                "{method}"
            );
        }
        for method in management::OPERATIONS {
            assert_eq!(
                MANAGEMENT_LIMITS
                    .iter()
                    .filter(|entry| entry.method == method)
                    .count(),
                1,
                "{method}"
            );
        }
        assert!(management::call_limits("unknown").is_none());
    }

    #[test]
    fn mail_source_budgets_are_available_only_with_the_source() {
        for (method, ms) in [
            ("mail.source_addresses", 10_000),
            ("mail.source_state", 10_000),
            ("mail.source_state_watch", 10_000),
            ("mail.gap_seen", 10_000),
            ("mail.next_batch", 20_000),
        ] {
            assert_eq!(
                crate::management::call_limits(method).map(|limits| limits.reply_max_ms),
                cfg!(mail_source_reviewed).then_some(ms)
            );
        }
    }

    #[test]
    fn sizing_constants_cover_their_phases() {
        assert_eq!(
            CALL_RECORD_BEGIN_MS,
            RECORD_WRITE_MS + RECORD_COMPACT_MS + RECORD_SYNC_MS
        );
        assert_eq!(
            CALL_RECORD_SETTLE_MS,
            RECORD_WRITE_MS + RECORD_COMPACT_MS + RECORD_SYNC_MS
        );
        assert_eq!(RELEASE_BUDGET_MS, (6 * AX_STEP_MS).max(CDP_STEP_MS));
        let bytes = 2
            * EGRESS_BUFFER as u64
            * (4 + subc_protocol::HEADER_LEN as u64 + subc_protocol::MAX_FRAME_BODY_LEN as u64);
        let scaled = bytes * 1_000;
        let write_ms = scaled / EGRESS_MIN_BYTES_PER_S
            + u64::from(!scaled.is_multiple_of(EGRESS_MIN_BYTES_PER_S));
        assert_eq!(EGRESS_SEND_MS, write_ms + 2 * EGRESS_FLUSH_MS);
        assert_eq!(EGRESS_BUFFER, crate::EGRESS_BUFFER);
        assert_eq!(BOUNDARY_SLACK_MS, 5_000);
        // The private-content write is spent from the boundary slack, so it
        // must leave most of that slack for the reply itself.
        const {
            assert!(
                PRIVATE_CONTENT_WRITE.cap_ms * PRIVATE_CONTENT_WRITE.count
                    <= BOUNDARY_SLACK_MS / 10
            )
        };
        for workers in [
            MAX_BLOCKING_WORKERS_COMPUTER,
            MAX_BLOCKING_WORKERS_BROWSER,
            MAX_CALL_RECORD_WORKERS,
        ] {
            assert!(workers >= 2);
        }
        assert_eq!(
            CONSENT_PARK_LIMIT_MS,
            crate::computer_grants::CONSENT_PARK_LIMIT.as_millis() as u64
        );
        assert_eq!(
            HANDOFF_DURATION_MS,
            crate::browser_session::HANDOFF_DURATION_MS
        );
        assert_eq!(WAIT_MS, crate::computer_capability::MAX_WAIT_TIMEOUT_MS);
    }

    #[test]
    fn repeated_commands_cannot_renew_a_phase_deadline() {
        for cap in [
            FRAME_DISCOVERY_PHASE_MS,
            FRAME_SNAPSHOT_PHASE_MS,
            AX_CHILDREN_PHASE_MS,
            DIALOG_DISMISS_PHASE_MS,
            CLICK_CANDIDATES_PHASE_MS,
            FRAME_POINT_PHASE_MS,
        ] {
            let start = Instant::now();
            let phase = PhaseDeadline::new(start, cap, start + Duration::from_millis(2 * cap));
            let mut now = start;
            let mut commands = 0;
            // Each fake command would consume a full step if allowed.
            // PhaseDeadline::step_deadline stops it at the shared phase end,
            // rather than relying on the number of iterations to bound work.
            for _ in 0..100 {
                let deadline = phase.step_deadline(now, CDP_STEP_MS);
                if deadline <= now {
                    break;
                }
                now = deadline;
                commands += 1;
            }
            assert_eq!(now.duration_since(start).as_millis() as u64, cap);
            assert_eq!(commands, cap.div_ceil(CDP_STEP_MS));
        }
        let start = Instant::now();
        let phase = PhaseDeadline::new(start, 10_000, start + Duration::from_millis(1_000));
        assert_eq!(
            phase.step_deadline(start, CDP_STEP_MS),
            start + Duration::from_millis(1_000)
        );
    }

    #[test]
    // Keep the failure in this test's report rather than turning an oversized
    // declaration into a compile error with no test name.
    #[allow(clippy::assertions_on_constants)]
    fn browser_reply_leaves_room_for_the_caller_deadline() {
        assert!(BROWSER_REPLY_MAX_MS < 30 * 60 * 1_000,
            "Prefrontal's caller deadline is about 31 minutes; browser reply.max_ms must stay below 30 minutes");
    }
}
