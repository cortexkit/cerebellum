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
