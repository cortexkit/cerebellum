//! Work phases and action budgets for the Fonso's own browser.

use std::time::Duration;

use cerebellum_core::budgets::{budget, ActionBudget, GRANT_LOOKUP_MS, PREFLIGHT_MS};
use cerebellum_permissions::fleet_permissions::budgets::STORE_MS;

pub const DEFAULT_CONSENT_PARK_LIMIT: Duration = Duration::from_secs(120);

tokio::task_local! {
    pub static BROWSER_CONSENT_PARK_LIMIT: Duration;
}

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
