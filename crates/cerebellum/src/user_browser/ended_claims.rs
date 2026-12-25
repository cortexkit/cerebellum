//! Claims that ended with their connection to Chrome.
//!
//! The extension forgets every claim when its connection ends, and so does the
//! module. The agent that held one learns it from the refusal of its next call,
//! which would otherwise look as if it had never claimed the tab.

use super::*;

const CONNECTED_AGAIN: &str =
    "The connection to Chrome was started again meanwhile, so claims have ended.";
/// Only a tab the person handed over can be claimed again. A tab that an agent
/// opened can't, and the general text already says how to go on with one.
const CLAIM_AGAIN: &str = "Call claim_tab for this tab again.";

/// Who held a tab when its connection ended.
pub(super) struct EndedClaim {
    pub(super) route: Route,
    opened: bool,
}

impl State {
    /// Take over the claims of a connection that has ended. A claim of an
    /// earlier connection is kept: its owner may not have called since.
    pub(super) fn end_claims(&mut self) {
        for (tab, route) in std::mem::take(&mut self.claims) {
            let opened = self.opened.contains(&tab);
            let route = *route;
            self.ended_claims.insert(tab, EndedClaim { route, opened });
        }
    }

    pub(super) fn forget_ended_claim(&mut self, tab: &str, route: Route) {
        if self
            .ended_claims
            .get(tab)
            .is_some_and(|ended| ended.route == route)
        {
            self.ended_claims.remove(tab);
        }
    }

    /// The refusal of a call on a tab that `route` has no claim on.
    pub(super) fn unclaimed(&self, route: Route, tab: &str, reason: &str) -> Value {
        let mut reply = refusal(reason);
        let ended = self
            .ended_claims
            .get(tab)
            .filter(|ended| ended.route == route);
        if let (Some(ended), Some(text)) = (ended, refusal_text::for_code(reason)) {
            let mut remedy = format!("{text} {CONNECTED_AGAIN}");
            if !ended.opened {
                remedy = format!("{remedy} {CLAIM_AGAIN}");
            }
            reply["remedy"] = json!(remedy);
        }
        reply
    }
}
