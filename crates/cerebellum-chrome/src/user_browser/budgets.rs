//! Bridge allowances and plan counts for calls to the user browser.

// These count baseline top-level debugger attachments, not CDP commands.
// Child captures and retries spend this same fixed action allowance; attaching
// another session never supplies a fresh allowance. A top-level snapshot uses:
// initial document + post-consent document + AX/DOM + optional HTML + confirm = 5.
pub const USER_SNAPSHOT_PLANS: u64 = 2 + 2 + 1;
// Screenshot: two document reads, image capture, a document recheck, and a
// top-document read for sign-in prompts.
pub const USER_SCREENSHOT_PLANS: u64 = 2 + 1 + 1 + 1;
// Input first gives the page focus (document + focus) and may try once more if
// the page then replaced the element. Those plans spend this allowance as well.
// Click: document + classify + quad + verify(document, DOM) + position(hit,
// DOM) + input + landed document = 9. Press and release share one attachment.
pub const USER_CLICK_PLANS: u64 = 1 + 1 + 1 + 2 + 2 + 1 + 1;
// Point input replaces the quad with separate viewport and hit-test plans.
pub const USER_CLICK_POINT_PLANS: u64 = USER_CLICK_PLANS - 1 + 2;
// Type: document + classify + three steps each with verify(document, DOM) and
// dispatch + focus check + another verify before insert + landed document = 15.
pub const USER_TYPE_PLANS: u64 = 1 + 1 + 3 * (2 + 1) + 1 + 2 + 1;
// Navigation: initial/rechecked document + navigate + optional page read
// (AX/DOM, confirm). Navigation cannot request dom_full. Commit polling is
// variable-length and shares one phase cap.
pub const USER_NAVIGATE_PLANS: u64 = 2 + 1 + 2;
// Scroll: document, root element and viewport, scroll, and a top-document read
// for sign-in prompts. Scrolling to a snapshot ref does not read the root element.
pub const USER_SCROLL_PLANS: u64 = 1 + 1 + 1 + 1;
pub const USER_NAVIGATION_READ_MS: u64 =
    crate::user_browser::NAVIGATION_READ_DEADLINE.as_millis() as u64;
// Reserve one queue wait, two acknowledgement caps per planned attachment,
// and one shared reply-transfer allowance. Socket writes and all reply waits
// spend this same action allowance; these are not promises that every stage
// of every plan can simultaneously use its independent transport maximum.
pub const USER_PLAN_ALLOWANCE_MS: u64 = crate::user_browser_bridge::ATTACH_DEADLINE.as_millis()
    as u64
    + crate::user_browser_bridge::DISPATCH_DEADLINE.as_millis() as u64;
pub const USER_QUEUE_MS: u64 = crate::user_browser_bridge::QUEUE_DEADLINE.as_millis() as u64;
pub const USER_REPLY_MS: u64 = crate::user_browser_bridge::REPLY_DEADLINE.as_millis() as u64;
pub const USER_CONSENT_MS: u64 = crate::user_browser::CONSENT_DEADLINE.as_millis() as u64;

use cerebellum_core::budgets::{budget, lookup, ActionBudget, GRANT_LOOKUP_MS, PREFLIGHT_MS};
use cerebellum_permissions::fleet_permissions::budgets::STORE_MS;

// Tab requests use one bridge turn. The user's multi-plan actions below have
// shared phase allowances instead: a slow plan spends the time left in the
// action, rather than renewing every transport timeout for every plan.
pub const BRIDGE_TURN_MS: u64 = crate::user_browser_bridge::QUEUE_DEADLINE.as_millis() as u64
    + crate::user_browser_bridge::REPLY_DEADLINE.as_millis() as u64;
budget!(
    BROWSER_OPEN_TAB,
    "open_tab",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("bridge_turn", BRIDGE_TURN_MS, 1),
    ]
);
budget!(
    BROWSER_CLAIM_TAB,
    "claim_tab",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("bridge_turn", BRIDGE_TURN_MS, 1),
    ]
);
budget!(
    BROWSER_RELEASE_TAB,
    "release_tab",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("bridge_turn", BRIDGE_TURN_MS, 2),
        ("store", STORE_MS, 1),
    ]
);

macro_rules! user_budget {
    ($id:ident, $action:literal, $plans:expr, $poll:expr) => {
        budget!(
            $id,
            $action,
            [
                ("bridge_queue", USER_QUEUE_MS, 1),
                ("plan_acknowledgements", USER_PLAN_ALLOWANCE_MS, $plans),
                ("reply_transfer", USER_REPLY_MS, 1),
                ("commit_poll", USER_NAVIGATION_READ_MS, $poll),
                // What the call itself has to keep: a claimed tab, or the
                // person's answer on a card.
                ("store", STORE_MS, 1),
            ]
        );
    };
}
user_budget!(USER_OPEN_TAB, "open_tab", 1, 0);
user_budget!(USER_CLAIM_TAB, "claim_tab", 1, 0);
user_budget!(USER_STATUS, "status", 1, 0);
user_budget!(USER_CLOSE, "close", 1, 0);
user_budget!(USER_PRESENT, "present", 1, 0);
budget!(USER_RESUME, "resume", [("metadata", GRANT_LOOKUP_MS, 1)]);
user_budget!(USER_SNAPSHOT, "snapshot", USER_SNAPSHOT_PLANS, 0);
user_budget!(USER_SCREENSHOT, "screenshot", USER_SCREENSHOT_PLANS, 0);
user_budget!(USER_NAVIGATE, "navigate", USER_NAVIGATE_PLANS, 1);
user_budget!(USER_SCROLL, "scroll", USER_SCROLL_PLANS, 0);
user_budget!(USER_CLICK, "click", USER_CLICK_PLANS, 0);
user_budget!(USER_CLICK_POINT, "click_point", USER_CLICK_POINT_PLANS, 0);
user_budget!(USER_TYPE, "type", USER_TYPE_PLANS, 0);
budget!(USER_OPEN_GRANT, "open_grant", [("store", STORE_MS, 2)]);
budget!(
    USER_REVOKE_ACCESS,
    "revoke_access",
    [("store", STORE_MS, 2)]
);
budget!(
    USER_UNSUPPORTED,
    "unsupported",
    [("metadata", GRANT_LOOKUP_MS, 1)]
);
pub const USER_BROWSER_ACTIONS: [ActionBudget; 16] = [
    USER_OPEN_TAB,
    USER_CLAIM_TAB,
    BROWSER_RELEASE_TAB,
    USER_STATUS,
    USER_CLOSE,
    USER_PRESENT,
    USER_RESUME,
    USER_SNAPSHOT,
    USER_SCREENSHOT,
    USER_NAVIGATE,
    USER_SCROLL,
    USER_CLICK,
    USER_CLICK_POINT,
    USER_TYPE,
    USER_OPEN_GRANT,
    USER_REVOKE_ACCESS,
];

pub fn user_browser(action: &str) -> Option<&'static ActionBudget> {
    // Keys keep all focus and revalidation stages inside the existing action
    // deadline rather than extending the published browser reply bound.
    let action = if action == "press_key" {
        "click_point"
    } else {
        action
    };
    lookup(&USER_BROWSER_ACTIONS, action).or_else(|| {
        matches!(action, "launch" | "import_login" | "capture_login").then_some(&USER_UNSUPPORTED)
    })
}

/// The budget for one user-browser call with its `arguments`. An `open_tab`
/// with a page URL also navigates the new tab, with its own site card, so it
/// runs on navigate's budget: the opening plan takes the place of navigate's
/// optional page read, which this call never makes.
pub fn user_browser_call(
    action: &str,
    arguments: &serde_json::Value,
) -> Option<&'static ActionBudget> {
    if action == "open_tab"
        && arguments
            .get("url")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|url| url != "about:blank")
    {
        return Some(&USER_NAVIGATE);
    }
    user_browser(action)
}

pub const fn user_consent_count(action: &str) -> u64 {
    // A click can ask once to inspect its page, again for a sensitive control
    // (for example a submit button), and once for a link to a different site.
    // Typing only edits a field, so it needs no link-destination approval.
    match action.as_bytes() {
        b"click" | b"click_point" | b"press_key" => 3,
        b"snapshot" | b"screenshot" | b"navigate" | b"scroll" | b"type" | b"open_grant" => 1,
        _ => 0,
    }
}
