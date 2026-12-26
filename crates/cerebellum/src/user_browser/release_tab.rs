use super::*;
use crate::user_browser_bridge::{ActionPhase, DispatchFence};

const ACTION: &str = "release_tab";
const UNCONFIRMED: &str = "tab_release_unconfirmed";
pub(crate) const STATUS_REMEDY: &str =
    "The tab return may have taken effect. Call status in Your Chrome to check which tabs are available.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Released {
    tab: String,
    connection_epoch: u64,
}

struct Attempt<'a> {
    target: &'a UserBrowser,
    connection: u64,
    tab: &'a str,
    claim: Arc<Route>,
    handoff: Arc<DispatchFence>,
}

impl Attempt<'_> {
    fn is_current(&self, state: &State) -> bool {
        state.connection == Some(self.connection)
            && state
                .claims
                .get(self.tab)
                .is_some_and(|claim| Arc::ptr_eq(claim, &self.claim))
    }

    fn invalidate(&self, state: &mut State) {
        // The release may have ended this claim before the connection did.
        state.forget_ended_claim(self.tab, *self.claim);
        if !self.is_current(state) {
            return;
        }
        state.claims.remove(self.tab);
        state.opened.remove(self.tab);
        state.prompts.remove(self.tab);
        state.unobserved_blank.remove(self.tab);
        state.settlement_noted.remove(self.tab);
        state.snapshots.retain(|_, snapshot| {
            snapshot.route != *self.claim
                || snapshot.tab != self.tab
                || snapshot.connection != self.connection
        });
        let State {
            snapshots,
            snapshot_order,
            ..
        } = state;
        snapshot_order.retain(|id| snapshots.contains_key(id));
        self.target.claims_ended.notify_waiters();
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        if self.handoff.abandon() {
            self.invalidate(&mut self.target.state());
        }
    }
}

fn unconfirmed() -> Value {
    let mut reply = refusal(UNCONFIRMED);
    mark_possible(&mut reply);
    reply
}

fn mark_possible(reply: &mut Value) {
    reply["effect_status"] = json!("effect_indeterminate");
    if reply["reason"] != UNCONFIRMED || !reply["remedy"].is_string() {
        reply["remedy"] = json!(STATUS_REMEDY);
    }
}

fn local_claim(context: &Context<'_>, tab: &str) -> Result<Arc<Route>, Value> {
    let (claim, ended) = {
        let state = context.target().state();
        if state.connection != Some(context.connection) {
            return Err(static_refusal(refusal("not_connected")));
        }
        let claim = state.claims.get(tab).ok_or_else(|| {
            static_refusal(state.unclaimed(context.route, tab, "tab_not_claimed"))
        })?;
        (
            Arc::clone(claim),
            state.ended_routes.contains(claim.as_ref()),
        )
    };
    if ended {
        return Err(static_refusal(refusal("tab_not_claimed")));
    }
    if *claim != context.route {
        let live = context
            .target()
            .claim_route_is_live(*claim, &context.planes.routes);
        return Err(static_refusal(refusal(if live {
            "tab_claimed_by_other_route"
        } else {
            "tab_not_claimed"
        })));
    }
    Ok(claim)
}

pub(super) async fn release(context: &Context<'_>, tab: &str) -> Result<Value, Value> {
    let claim = local_claim(context, tab)?;
    revision::require_revision(context, RELEASE_TAB_MIN_REVISION)
        .await
        .map_err(|mut reply| {
            // Losing the status reply cannot have returned a tab: the only
            // command the bridge could have handed off was the revision probe.
            if reply["outcome"] == "outcome_unknown" {
                reply["outcome"] = json!("refused");
                reply["remedy"] = json!(
                    "Call status in Your Chrome to check whether the Alfonso extension is connected."
                );
            }
            reply["input_dispatched"] = json!(false);
            static_refusal(reply)
        })?;
    context
        .planes
        .browser
        .journal_user_browser(
            &context.facts.identity,
            ACTION,
            None,
            "dispatch_committed",
            None,
            None,
        )
        .await
        .map_err(|_| static_refusal(refusal("journal_unavailable")))?;

    let bridge = context.bridge();
    let attempt = Attempt {
        target: context.target(),
        connection: context.connection,
        tab,
        claim,
        handoff: EXECUTION.with(|execution| {
            Arc::clone(
                execution
                    .release_handoff
                    .as_ref()
                    .expect("release tracks bridge handoff"),
            )
        }),
    };
    if !attempt.is_current(&attempt.target.state()) {
        return Err(static_refusal(refusal("tab_not_claimed")));
    }
    let mut outcome = bridge
        .invoke_with_handoff(
            context.route,
            json!({"version":2,"action":ACTION,"tab":tab}),
            context.cancel.clone(),
            Some(context.connection),
            Some(Arc::clone(&attempt.handoff)),
        )
        .await;

    let enqueued = outcome.phases.contains(&ActionPhase::Dispatched);
    let input_reported = outcome.input_dispatched == Some(true);
    outcome.input_dispatched = (outcome.terminal != Terminal::OutcomeUnknown).then_some(false);
    let result = decode_invocation(
        ACTION,
        RELEASE_TAB_MIN_REVISION,
        RELEASE_TAB_MIN_REVISION,
        outcome,
    );
    let raw = match result {
        Ok((raw, _)) => raw,
        Err(mut reply) => {
            if !enqueued {
                return Err(static_refusal(reply));
            }
            match reply["reason"].as_str() {
                Some("unknown_tab" | "tab_not_in_agent_group" | "tab_not_claimed")
                    if !input_reported =>
                {
                    // The refusal confirms the claim is already gone in Chrome.
                    attempt.invalidate(&mut attempt.target.state());
                    attempt.handoff.confirm_non_effect();
                }
                Some(
                    "invalid_plan"
                    | "tab_claimed_by_other_route"
                    | "tab_not_handed"
                    | "tab_release_refused",
                ) if !input_reported => {
                    attempt.handoff.confirm_non_effect();
                }
                Some(UNCONFIRMED) => mark_possible(&mut reply),
                _ if reply["outcome"] == "cancelled" || reply["outcome"] == "outcome_unknown" => {
                    mark_possible(&mut reply);
                }
                _ => reply = unconfirmed(),
            }
            return Err(static_refusal(reply));
        }
    };
    let released: Released =
        serde_json::from_value(raw).map_err(|_| static_refusal(unconfirmed()))?;
    if input_reported
        || released.tab != tab
        || released.connection_epoch != context.connection
        || !bridge.connection_is_live(context.connection)
        || context.cancel.is_cancelled()
        || context
            .planes
            .routes
            .get(context.inbound.channel, context.inbound.epoch)
            .is_none()
    {
        return Err(static_refusal(unconfirmed()));
    }
    {
        let mut state = attempt.target.state();
        if !attempt.is_current(&state) || state.ended_routes.contains(&context.route) {
            return Err(static_refusal(unconfirmed()));
        }
        attempt.invalidate(&mut state);
    }
    Ok(provider_metadata(
        json!({"browser":"user","outcome":"ok","tab":tab,"input_dispatched":false}),
    ))
}
