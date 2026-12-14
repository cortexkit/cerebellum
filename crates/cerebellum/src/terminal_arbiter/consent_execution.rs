use super::{TerminalArbiter, MUTATION_BEGUN};
use crate::cingulate_client::{
    desk::ConsentDesk,
    wire::{Execution, ExecutionReason},
};
use serde_json::Value;
use std::{sync::atomic::Ordering, sync::Arc};
use subc_protocol::{Frame, FrameType};

pub(super) type Cards = Vec<(Arc<ConsentDesk>, String)>;

impl TerminalArbiter {
    /// Applying a grant does not execute the action. Hold the card until the
    /// host call that used it has execution evidence.
    pub(crate) fn track_consent(&self, desk: Arc<ConsentDesk>, id: &str) {
        if !desk
            .raised(id)
            .is_some_and(|card| card.lifecycle.answered && card.lifecycle.final_report.is_none())
        {
            return;
        }
        let mut cards = self.gate.2.lock().unwrap();
        if !cards.iter().any(|(_, existing)| existing == id) {
            cards.push((desk, id.to_string()));
        }
    }

    pub(crate) fn track_grant_consent(&self, id: &str) {
        if let Some(desk) = self.consent_desk.lock().unwrap().clone() {
            self.track_consent(desk, id);
        }
    }

    pub(super) fn finish_consent(&self, reply: &Frame) {
        let body: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
        let state = self.state.lock().unwrap();
        let launch = state.launch_execution();
        #[cfg(ability_package_host_reviewed)]
        if let Some(blocks) = &state.ability_blocks {
            let dispatched = blocks.active_may_have_acted(&state, &self.gate);
            let cards = std::mem::take(&mut *self.gate.2.lock().unwrap());
            drop(state);
            let execution = launch.or(Some(if dispatched {
                Execution::OutcomeUnknown
            } else {
                Execution::ApprovedNotExecuted
            }));
            // The outer reply can describe any earlier block; only the
            // active block's evidence can settle its still-tracked cards.
            return settle_cards(cards, &Value::Null, false, dispatched, execution);
        }
        let dispatched =
            state.possibly_dispatched || self.gate.0.load(Ordering::SeqCst) & MUTATION_BEGUN != 0;
        #[cfg(any(windows, test))]
        let dispatched = state
            .windows_launch
            .may_have_resumed()
            .unwrap_or(dispatched);
        drop(state);
        let response = reply.header.ty == FrameType::Response;
        if response
            && success(&body)
            && serde_json::from_slice::<Value>(&self.request.body)
                .ok()
                .is_some_and(|request| {
                    request["name"] == "browser_use"
                        && request["arguments"]["action"] == "open_grant"
                })
        {
            // Saving or checking permission does not run the browser action
            // that will eventually consume it.
            return;
        }
        let cards = self.gate.2.lock().unwrap().clone();
        settle_cards(cards, &body, response, dispatched, launch);
    }
}

fn success(body: &Value) -> bool {
    matches!(
        body["outcome"].as_str().unwrap_or_default(),
        "ok" | "completed"
            | "launched"
            | "launched_no_window"
            | "already_running"
            | "navigated"
            | "opened"
            | "clicked"
            | "typed"
            | "snapshot"
            | "screenshot"
            | "read"
    )
}

pub(super) fn settle_cards(
    cards: Cards,
    body: &Value,
    response: bool,
    dispatched: bool,
    launch: Option<Execution>,
) {
    let outcome = body["outcome"].as_str().unwrap_or_default();
    if outcome == "consent_pending" && !dispatched {
        // A grant can let a call inspect the app before it needs a second
        // permission to act. Its card still belongs to a future retry.
        return;
    }
    let refused_before_dispatch =
        body["input_dispatched"] == false || body["detail"]["dispatched"] == false;
    let execution = if let Some(execution) = launch {
        execution
    } else if matches!(outcome, "dispatch_outcome_unknown" | "outcome_unknown") {
        Execution::OutcomeUnknown
    } else if body["effect_status"] == "not_dispatched" {
        Execution::ApprovedNotExecuted
    } else if (response && success(body)) || (!refused_before_dispatch && dispatched) {
        Execution::Executed
    } else {
        Execution::ApprovedNotExecuted
    };
    let reason = (execution == Execution::ApprovedNotExecuted).then(|| {
        crate::computer_grants::execution_refusal_reason(body)
            .unwrap_or(ExecutionReason::RefusedAtDispatch)
    });
    for (desk, id) in cards {
        let _ = desk.finish_execution(&id, execution, reason);
    }
}
