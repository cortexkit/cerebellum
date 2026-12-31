//! How claims end, and what is kept of those that ended with their connection to
//! Chrome.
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

impl UserBrowser {
    /// Whether a tab of the person's Chrome is handed over to a Fonso.
    #[cfg(any(test, chrome_fixtures, target_os = "macos"))]
    pub fn any_claim(&self) -> bool {
        !self.state().claims.is_empty()
    }

    #[cfg(any(test, chrome_fixtures, target_os = "macos"))]
    pub fn claims_ended(&self) -> &tokio::sync::Notify {
        &self.claims_ended
    }

    /// Hand a tab over without a browser.
    #[cfg(any(test, chrome_fixtures))]
    pub fn claim_for_test(&self, tab: &str, route: Route) {
        self.state().claims.insert(tab.into(), Arc::new(route));
    }

    /// Whether `route` held any claim.
    pub(crate) fn release(&self, route: Route) -> bool {
        let mut state = self.state();
        let before = state.claims.len();
        state.claims.retain(|_, owner| **owner != route);
        let released = state.claims.len() < before;
        let claimed: BTreeSet<_> = state.claims.keys().cloned().collect();
        state.ended_claims.retain(|_, ended| ended.route != route);
        state.opened.retain(|tab| claimed.contains(tab));
        state.prompts.retain(|tab, _| claimed.contains(tab));
        state.unobserved_blank.retain(|tab| claimed.contains(tab));
        state.settlement_noted.retain(|tab| claimed.contains(tab));
        state
            .snapshots
            .retain(|_, snapshot| snapshot.route != route);
        let retained: BTreeSet<_> = state.snapshots.keys().cloned().collect();
        state.snapshot_order.retain(|id| retained.contains(id));
        drop(state);
        self.claims_ended.notify_waiters();
        released
    }

    pub(crate) fn end_route(&self, route: Route) -> bool {
        self.mark_ended(route);
        self.release(route)
    }

    pub(crate) fn disconnect(&self) {
        let mut state = self.state();
        let ended_routes = std::mem::take(&mut state.ended_routes);
        let in_flight = std::mem::take(&mut state.in_flight);
        let executions = std::mem::take(&mut state.executions);
        state.end_claims();
        let ended_claims = std::mem::take(&mut state.ended_claims);
        *state = State {
            ended_routes,
            in_flight,
            executions,
            ended_claims,
            ..State::default()
        };
        drop(state);
        self.claims_ended.notify_waiters();
    }
}
