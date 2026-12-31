//! The `permissions.list` rows and the removal of standing approvals for
//! changes to Calendar, Contacts and Reminders.

use cerebellum_ability::changes::Operation;
use serde_json::{json, Value};

use super::{labels::with_labels, StoreError};
use crate::ability_grants::{
    organizer::WithdrawalSettlement as Settlement,
    standing_rules::{ListedRules, Removal, RuleView},
};
use crate::organizer_wording::{
    standing_rule_labels, unconfirmed_withdrawal, ALL_CHANGES_NOW_OFF, ALL_CHANGES_NOW_OFF_BUT_ONE,
};
use crate::permission_revoke::RevokeOutcome;
use crate::{Planes, TerminalArbiter};

pub(super) use crate::ability_grants::standing_rules::is_rule_id;

/// A stopped request may look at the store but not write to it. The revoke feed
/// has no request that could stop.
fn request_live() -> impl Fn() -> bool {
    let request = TerminalArbiter::current();
    move || {
        request
            .as_ref()
            .is_none_or(|request| !request.gate.stopped())
    }
}

/// Add the rules to the list. Returns whether the list is incomplete.
pub(super) fn add_rows(
    planes: &Planes,
    agent: Option<&str>,
    grants: &mut Vec<Value>,
) -> Result<bool, StoreError> {
    let listed = match &planes.management.abilities.ability_grants {
        Some(store) => store
            .standing_rules(agent, request_live())
            .map_err(|_| StoreError::StandingRules)?,
        None => ListedRules::default(),
    };
    grants.extend(listed.rules().map(describe));
    Ok(listed.incomplete())
}

fn describe(rule: RuleView<'_>) -> Value {
    describe_values(
        rule.id(),
        rule.agent_id(),
        rule.operation(),
        rule.place(),
        rule.account(),
        rule.created_at_ms(),
    )
}

pub(super) fn describe_values(
    id: &str,
    agent_id: &str,
    operation: Operation,
    place: &str,
    account: &str,
    created_at_ms: u64,
) -> Value {
    let (subject_label, scope_label) = standing_rule_labels(operation, place, account);
    let row = json!({
        "id": id,
        "agent_id": agent_id,
        "holder": {"kind": "agent", "agent_id": agent_id},
        "module": "cerebellum",
        "scope": "ability_change",
        "granted_at_ms": created_at_ms,
    });
    with_labels(row, subject_label, scope_label)
}

/// Remove the rule durably, then wait for the changes it allowed.
async fn remove(planes: &Planes, id: &str) -> Result<(Removal, Settlement), StoreError> {
    let (removal, drain) = planes
        .management
        .abilities
        .ability_grants
        .as_ref()
        .ok_or(StoreError::StandingRules)?
        .remove_standing_rule(id, request_live())
        .map_err(|_| StoreError::StandingRules)?;
    Ok((removal, drain.wait().await))
}

/// The outcome for the revoke feed. It delivers a request again until it is
/// confirmed, so it is told what the request did, also when an earlier delivery
/// did it.
#[cfg(any(test, module_fixtures))]
pub(super) async fn revoke(planes: &Planes, id: &str) -> Result<RevokeOutcome, StoreError> {
    match remove(planes, id).await? {
        (_, Settlement::Unsettled) => Err(StoreError::ChangeOutstanding),
        (Removal::NotFound, _) => Ok(RevokeOutcome::NotFound),
        (Removal::Removed | Removal::AllRemoved | Removal::RemovedEarlier, _) => {
            Ok(RevokeOutcome::Revoked)
        }
    }
}

/// The reply to `permissions.revoke`. A message replaces the app's own sentence
/// about the removal.
pub(super) async fn revoke_reply(planes: &Planes, id: &str) -> Result<Value, StoreError> {
    let (removal, settlement) = remove(planes, id).await?;
    let mut reply = match (settlement, removal) {
        (Settlement::Unsettled, _) => unconfirmed_withdrawal(),
        (_, Removal::Removed | Removal::AllRemoved) => json!({"outcome": RevokeOutcome::Revoked}),
        (_, Removal::RemovedEarlier | Removal::NotFound) => {
            json!({"outcome": RevokeOutcome::NotFound})
        }
    };
    if removal == Removal::AllRemoved {
        reply["message"] = json!(match settlement {
            Settlement::Unsettled => ALL_CHANGES_NOW_OFF_BUT_ONE,
            Settlement::Settled => ALL_CHANGES_NOW_OFF,
        });
    }
    Ok(reply)
}
