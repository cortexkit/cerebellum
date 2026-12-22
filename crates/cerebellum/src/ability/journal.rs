//! Content-free policy events and recovery of failed commits per source unit.

use std::sync::{Arc, Mutex};

use cerebellum_ability::{BoundScope, Token};
use serde_json::{json, Value};

use super::serving::{ReadReply, ReadResult};
use crate::{
    journal::{
        reservation::ReservationHandle, store::JournalStore, GoverningObservation, GrantDecision,
        JournalEntry, JournalError, JournalIdentity, Phase, FORMAT_VERSION,
    },
    private_content::earlier_reads,
    AcceptedBindFacts,
};

#[derive(Clone)]
pub(super) struct Summary {
    outcome: String,
    item_count: Option<usize>,
}

impl Summary {
    pub(super) fn from_result(result: &ReadResult) -> Self {
        let (outcome, item_count) = match result {
            Err(refusal) => (refusal.wire().0.to_owned(), None),
            Ok(None) => ("stopped".into(), None),
            Ok(Some(ReadReply::OfferChoices(choices))) => ("ok".into(), Some(choices.len())),
            // Nothing was listed, so there is no count to record.
            Ok(Some(ReadReply::OfferReady)) => ("ok".into(), None),
            Ok(Some(ReadReply::Wire(reply))) => {
                if let Some(state) = reply.get("state").and_then(Value::as_str) {
                    (state.to_owned(), None)
                } else {
                    let count = reply
                        .get("items")
                        .or_else(|| reply.get("choices"))
                        .and_then(Value::as_array)
                        .map(Vec::len)
                        .or_else(|| reply.get("item").map(|_| 1));
                    ("ok".into(), count)
                }
            }
        };
        Self {
            outcome,
            item_count,
        }
    }
}

/// Only a successful reservation creates this proof. A plane explicitly built
/// without a journal also succeeds, but allocates no durable reservation.
/// The completion slot retains counts, never data, after a route has closed.
pub(super) struct ReservedRead {
    completion: Arc<Mutex<Option<Summary>>>,
}

impl ReservedRead {
    pub(super) fn completion(&self) -> Arc<Mutex<Option<Summary>>> {
        self.completion.clone()
    }
}

pub(super) struct Reservation {
    handle: Option<ReservationHandle>,
    entry: Option<JournalEntry>,
    completion: Arc<Mutex<Option<Summary>>>,
}

pub(super) fn read_detail(token: Token, op: &str, scope: &BoundScope) -> Value {
    // `session_marked` tells `earlier_reads` that the build which wrote this
    // line marks the receiving session itself.
    json!({"event": earlier_reads::STORE_READ, "token": token.as_str(), "operation": op,
        "bound_count": scope.ids().len(), "session_marked": true})
}

pub(super) fn choices_detail(token: Token) -> Value {
    // Keep the journal shape for internal pick listings stable.
    json!({
        "event": "ability.scope_choices",
        "token": token.as_str(),
        "op": null,
        "key": token.info().scope_key,
        "flow_id": null,
        "run_id": null,
        "install_id": null,
        "install_version": null,
        "bound_count": null,
        "bound_ids": null,
        "outcome": null,
        "item_count": null,
    })
}

pub(super) fn reserve(
    store: Option<&mut JournalStore>,
    pending: &mut Option<u64>,
    facts: &AcceptedBindFacts,
    detail: Value,
) -> Result<Reservation, JournalError> {
    let completion = Arc::default();
    let Some(store) = store else {
        return Ok(Reservation {
            handle: None,
            entry: None,
            completion,
        });
    };
    if let Some(sequence) = *pending {
        if !store.recover_policy_event(sequence) {
            return Err(JournalError::internal_failure());
        }
        *pending = None;
    }
    let identity = JournalIdentity {
        principal: crate::principal_label(&facts.principal),
        ..crate::browser::journal_identity(&facts.identity)
    };
    let handle = store.reserve_policy_event(&identity)?;
    *pending = Some(handle.sequence());
    let entry = JournalEntry {
        format_version: FORMAT_VERSION.into(),
        sequence: handle.sequence(),
        phase: Phase::Dispatched,
        identity,
        capability: None,
        intent_redacted: None,
        requested_severity: None,
        effective_severity: None,
        grant_decision: GrantDecision::not_reached(),
        governing_observation: GoverningObservation::observation_not_required(),
        action: None,
        locator: None,
        snapshot_ids: Vec::new(),
        outcome: None,
        payload: None,
        detail: Some(detail),
    };
    Ok(Reservation {
        handle: Some(handle),
        entry: Some(entry),
        completion,
    })
}

impl Reservation {
    pub(super) fn proof(&self) -> ReservedRead {
        ReservedRead {
            completion: self.completion.clone(),
        }
    }

    pub(super) fn commit(
        mut self,
        store: Option<&mut JournalStore>,
        pending: &mut Option<u64>,
        result: &ReadResult,
    ) -> Result<(), JournalError> {
        let Some(handle) = self.handle else {
            return Ok(());
        };
        let summary = if matches!(result, Ok(None)) {
            self.completion
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| Summary::from_result(result))
        } else {
            Summary::from_result(result)
        };
        let entry = self.entry.as_mut().expect("reserved entry");
        let detail = entry.detail.as_mut().expect("policy detail");
        detail["outcome"] = json!(summary.outcome);
        detail["item_count"] = json!(summary.item_count);
        store
            .ok_or_else(JournalError::internal_failure)?
            .commit_reserved_policy(handle, entry.export_line().into_bytes())?;
        *pending = None;
        Ok(())
    }
}
