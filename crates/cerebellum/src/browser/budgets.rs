//! Work phases and action budgets for the agent and user browsers.

use crate::budgets::{budget, lookup, max, ActionBudget, GRANT_LOOKUP_MS, PREFLIGHT_MS, STORE_MS};

use crate::user_browser::budgets::{
    USER_CLICK_PLANS, USER_CLICK_POINT_PLANS, USER_CONSENT_MS, USER_NAVIGATE_PLANS,
    USER_NAVIGATION_READ_MS, USER_PLAN_ALLOWANCE_MS, USER_QUEUE_MS, USER_REPLY_MS,
    USER_SCREENSHOT_PLANS, USER_SCROLL_PLANS, USER_SNAPSHOT_PLANS, USER_TYPE_PLANS,
};

// A command has its own cap as well as the enclosing phase and call caps.
// Variable traversals share one phase deadline; no iteration renews it.
pub const CDP_STEP_MS: u64 = 5_000;
pub const NAVIGATION_SETTLE_MS: u64 = 30_000;
// Origin, evidence and fronting share the present phase. The evidence gets
// less time so a missing reading cannot use up the time to show the window.
pub const HANDOFF_PRESENT_MS: u64 = NAVIGATION_SETTLE_MS;
pub const HANDOFF_OPEN_EVIDENCE_MS: u64 = 10_000;
pub const HANDOFF_CLOSE_MS: u64 = 10_000;
pub const FRAME_DISCOVERY_PHASE_MS: u64 = 30_000;
pub const FRAME_SNAPSHOT_PHASE_MS: u64 = 30_000;
pub const AX_CHILDREN_PHASE_MS: u64 = 30_000;
pub const DIALOG_DISMISS_PHASE_MS: u64 = 30_000;
pub const CLICK_CANDIDATES_PHASE_MS: u64 = 30_000;
pub const FRAME_POINT_PHASE_MS: u64 = 30_000;
pub const BROWSER_LAUNCH_MS: u64 = 30_000;
pub const BROWSER_DETECT_MS: u64 = 10_000;
pub const TERMINATION_GRACE_MS: u64 = 5_000;
pub const EXIT_OBSERVATION_MS: u64 = 5_000;
pub const TEARDOWN_MS: u64 = TERMINATION_GRACE_MS + EXIT_OBSERVATION_MS;
pub const IMPORT_DISCOVERY_PHASE_MS: u64 = 60_000;
pub const IMPORT_TRANSFER_MS: u64 = 60_000;

pub const LOGIN_VERIFY_MS: u64 = 10_000;
pub const VAULT_DEPOSIT_MS: u64 = 15_000;

pub const CDP_RELEASE_MS: u64 = CDP_STEP_MS;

// A browser call likewise holds a work and a release permit from the moment it
// acquires its conversation's lane. Each conversation drives its own session,
// so before permits existed calls in different conversations ran in parallel;
// with two per call, 8 lets four conversations' calls run at once. The closing of a session in execution
// quarantine uses a control permit kept outside this pool.
pub const MAX_BLOCKING_WORKERS_BROWSER: usize = 8;

budget!(
    BROWSER_LAUNCH,
    "launch",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("launch", BROWSER_LAUNCH_MS, 1),
        ("sign_in_record", STORE_MS, 1),
    ]
);
budget!(BROWSER_STATUS, "status", [("metadata", GRANT_LOOKUP_MS, 1)]);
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
budget!(
    BROWSER_CLOSE,
    "close",
    [("preflight", PREFLIGHT_MS, 1), ("teardown", TEARDOWN_MS, 1),]
);
// Cold attachment: deny downloads, create target, attach to target.
pub const ATTACHMENT_MS: u64 = 3 * CDP_STEP_MS;
// committed_document: Page.getNavigationHistory and Page.getFrameTree.
pub const COMMITTED_DOCUMENT_MS: u64 = 2 * CDP_STEP_MS;
budget!(
    BROWSER_SNAPSHOT,
    "snapshot",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("attachment", CDP_STEP_MS, 3),
        ("committed_document", CDP_STEP_MS, 2),
        ("prepare_frame", FRAME_DISCOVERY_PHASE_MS, 1),
        ("Accessibility.enable", CDP_STEP_MS, 1),
        // An element-directed snapshot uses getPartialAXTree instead of
        // getRootAXNode. Both root lookups share this one CDP setup allowance.
        ("Accessibility.getRootAXNode", CDP_STEP_MS, 1),
        ("AX_children", AX_CHILDREN_PHASE_MS, 1),
        ("DOM.enable", CDP_STEP_MS, 1),
        ("DOM.getFlattenedDocument", CDP_STEP_MS, 1),
        ("DOM.getDocument", CDP_STEP_MS, 1),
        ("DOM.pushNodesByBackendIdsToFrontend", CDP_STEP_MS, 1),
        ("DOM.querySelector", CDP_STEP_MS, 1),
        ("DOM.getOuterHTML", CDP_STEP_MS, 1),
        ("frame_snapshots", FRAME_SNAPSHOT_PHASE_MS, 1),
    ]
);
budget!(
    BROWSER_NAVIGATE_ONLY,
    "navigate",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("attachment", CDP_STEP_MS, 3),
        ("Page.enable", CDP_STEP_MS, 1),
        ("Network.enable", CDP_STEP_MS, 1),
        ("Page.navigate", CDP_STEP_MS, 1),
        ("settle", NAVIGATION_SETTLE_MS, 1),
        ("dialogs", DIALOG_DISMISS_PHASE_MS, 1),
    ]
);
// browser_use permits navigate with read_page=true, so its maximum includes
// both the navigation and the snapshot that reads the resulting page.
budget!(
    BROWSER_NAVIGATE,
    "navigate",
    [
        ("navigation", BROWSER_NAVIGATE_ONLY.work_ms, 1),
        ("read_page", BROWSER_SNAPSHOT.work_ms, 1),
    ]
);
budget!(
    BROWSER_SCREENSHOT,
    "screenshot",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("attachment", CDP_STEP_MS, 3),
        ("committed_document", CDP_STEP_MS, 2),
        ("Page.getLayoutMetrics", CDP_STEP_MS, 2),
        ("Runtime.evaluate", CDP_STEP_MS, 2),
        ("Page.captureScreenshot", CDP_STEP_MS, 1),
    ]
);
budget!(
    BROWSER_CLICK,
    "click",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("attachment", CDP_STEP_MS, 3),
        ("committed_document", CDP_STEP_MS, 2),
        ("prepare_frame", FRAME_DISCOVERY_PHASE_MS, 1),
        ("classification_DOM.enable", CDP_STEP_MS, 1),
        ("classification_DOM.getFlattenedDocument", CDP_STEP_MS, 1),
        ("label_candidates", CLICK_CANDIDATES_PHASE_MS, 1),
        ("Page.getLayoutMetrics", CDP_STEP_MS, 1),
        ("DOM.getNodeForLocation", CDP_STEP_MS, 1),
        ("DOM.describeNode", CDP_STEP_MS, 1),
        ("Accessibility.getPartialAXTree", CDP_STEP_MS, 1),
        ("recheck_DOM.enable", CDP_STEP_MS, 1),
        ("recheck_DOM.getFlattenedDocument", CDP_STEP_MS, 1),
        ("Page.enable", CDP_STEP_MS, 1),
        ("Network.enable", CDP_STEP_MS, 1),
        ("Input.mousePressed", CDP_STEP_MS, 1),
        ("Input.mouseReleased", CDP_STEP_MS, 1),
        ("settle", NAVIGATION_SETTLE_MS, 1),
        ("dialogs", DIALOG_DISMISS_PHASE_MS, 1),
    ]
);
// Each of the two typing observations reads the document, resolves the
// frame, reads DOM classification and obtains content quads. Replacement
// is the longer tail: select, re-observe, Backspace, verify empty, insert.
budget!(
    BROWSER_TYPE,
    "type",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("attachment", CDP_STEP_MS, 3),
        ("committed_document", CDP_STEP_MS, 4),
        ("prepare_frame", FRAME_DISCOVERY_PHASE_MS, 2),
        ("DOM.enable", CDP_STEP_MS, 2),
        ("DOM.getFlattenedDocument", CDP_STEP_MS, 2),
        ("DOM.getContentQuads", CDP_STEP_MS, 2),
        ("Emulation.setFocusEmulationEnabled", CDP_STEP_MS, 1),
        ("DOM.focus", CDP_STEP_MS, 1),
        ("Runtime.enable", CDP_STEP_MS, 1),
        ("DOM.resolveNode", CDP_STEP_MS, 2),
        ("Runtime.select", CDP_STEP_MS, 1),
        ("Runtime.focus_check", CDP_STEP_MS, 1),
        ("Input.BackspaceDown", CDP_STEP_MS, 1),
        ("Input.BackspaceUp", CDP_STEP_MS, 1),
        ("Runtime.empty_check", CDP_STEP_MS, 1),
        ("Input.insertText", CDP_STEP_MS, 1),
    ]
);
// Coordinate classification runs twice (admission and dispatch recheck).
budget!(
    BROWSER_CLICK_POINT,
    "click_point",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("attachment", CDP_STEP_MS, 3),
        ("committed_document", CDP_STEP_MS, 2),
        ("classification_Page.getLayoutMetrics", CDP_STEP_MS, 2),
        ("classification_DOM.getNodeForLocation", CDP_STEP_MS, 2),
        ("frame_point", FRAME_POINT_PHASE_MS, 2),
        ("classification_DOM.enable", CDP_STEP_MS, 2),
        ("classification_DOM.getFlattenedDocument", CDP_STEP_MS, 2),
        ("Page.getLayoutMetrics", CDP_STEP_MS, 1),
        ("Page.enable", CDP_STEP_MS, 1),
        ("Network.enable", CDP_STEP_MS, 1),
        ("Input.mousePressed", CDP_STEP_MS, 1),
        ("Input.mouseReleased", CDP_STEP_MS, 1),
        ("settle", NAVIGATION_SETTLE_MS, 1),
        ("dialogs", DIALOG_DISMISS_PHASE_MS, 1),
    ]
);
budget!(
    BROWSER_SCROLL,
    "scroll",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("attachment", CDP_STEP_MS, 3),
        ("committed_document", CDP_STEP_MS, 2),
        ("prepare_frame", FRAME_DISCOVERY_PHASE_MS, 1),
        ("scroll", CDP_STEP_MS, 3),
        ("draw", 2_000, 1),
    ]
);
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
