//! Operator confirmation for an admitted settings request, before any store change.

use std::sync::Arc;

use serde_json::{json, Value};
use subc_protocol::Frame;
use tokio::{sync::mpsc, time::Instant};

use crate::computer_capability::operator_confirm::{self, Call, Cause, CONFIRM_LIMIT};
use crate::journal::{
    GoverningObservation, GrantDecision, JournalEntry, JournalError, JournalIdentity, Phase,
    FORMAT_VERSION,
};
use crate::{AcceptedBindFacts, Planes, TerminalArbiter};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Check {
    Confirmed,
    Refused(Value),
    /// The request stopped during the check. Let [`TerminalArbiter`] send the only reply.
    Stopped,
}

#[derive(Clone, Copy)]
enum Outcome {
    Confirmed,
    Declined,
    Unavailable(&'static str),
}

impl Outcome {
    fn from_cause(cause: Cause) -> Self {
        Self::Unavailable(match cause {
            Cause::Declined | Cause::Backoff { .. } => return Self::Declined,
            Cause::PresenceUnavailable => "presence_unavailable",
            Cause::Unsupported => "unsupported",
            Cause::NotPermitted => "not_permitted",
            Cause::NotConfirmed => "not_confirmed",
            Cause::Timeout => "timeout",
            Cause::RouteClosed => "route_closed",
            Cause::NoChannel => "no_channel",
            Cause::Cancelled => "cancelled",
            Cause::SummaryInvalid => "summary_invalid",
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Declined => "operator_confirmation_declined",
            Self::Unavailable(_) => "operator_confirmation_unavailable",
        }
    }

    fn reason(self) -> Option<&'static str> {
        match self {
            Self::Unavailable(reason) => Some(reason),
            _ => None,
        }
    }

    fn check(self) -> Check {
        match self {
            Self::Confirmed => Check::Confirmed,
            Self::Declined => Check::Refused(json!({"outcome": self.name()})),
            Self::Unavailable(reason) => Check::Refused(json!({
                "outcome": self.name(), "detail": {"reason": reason},
            })),
        }
    }
}

pub(crate) async fn confirm(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    planes: &Planes,
    operation: &'static str,
    summary: &str,
) -> Check {
    confirm_as(frame, writer, facts, planes, operation, summary, None).await
}

/// Like [`confirm`]. `daemon_operation`, when given, is the operation the
/// daemon sees with kind `operation`; `operation` still names the request in
/// the journal's audit entry. Without it the daemon sees neither and never
/// skips its prompt.
pub(crate) async fn confirm_as(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    planes: &Planes,
    operation: &'static str,
    summary: &str,
    daemon_operation: Option<&'static str>,
) -> Check {
    let route = (frame.header.channel, frame.header.epoch);
    let terminal = TerminalArbiter::current();
    let (outcome, stopped) = if let Some(terminal) = terminal.as_ref().filter(|_| route.0 != 0) {
        let reply = terminal.watch_reply();
        let run = async {
            let deadline = crate::call_context::CALL_DEADLINE.try_with(|end| *end).ok();
            if deadline
                .is_none_or(|end| end.saturating_duration_since(Instant::now()) < CONFIRM_LIMIT)
            {
                return Outcome::Unavailable("deadline_too_short");
            }
            if planes.routes.get(route.0, route.1).is_none() {
                return Outcome::Unavailable("route_closed");
            }
            let call = Call {
                wire: Arc::clone(&planes.operator_confirm),
                writer: writer.clone(),
                route,
            };
            match operator_confirm::confirm_operation(Some(&call), summary, daemon_operation).await
            {
                Ok(()) => Outcome::Confirmed,
                Err(cause) => Outcome::from_cause(cause),
            }
        };
        tokio::select! {
            biased;
            _ = reply => {
                let reason = if planes.routes.get(route.0, route.1).is_none() {
                    "route_closed"
                } else {
                    "cancelled"
                };
                (Outcome::Unavailable(reason), true)
            }
            outcome = run => (outcome, false),
        }
    } else {
        (Outcome::from_cause(Cause::NoChannel), false)
    };
    let audit = record(facts, planes, operation, outcome).await;
    if stopped || terminal.is_some_and(|terminal| terminal.gate.stopped()) {
        Check::Stopped
    } else if audit.is_err() {
        // A confirmed check cannot authorize a grant that has no audit record.
        Check::Refused(json!({"outcome": "journal_unavailable"}))
    } else {
        outcome.check()
    }
}

async fn record(
    facts: &AcceptedBindFacts,
    planes: &Planes,
    operation: &'static str,
    outcome: Outcome,
) -> Result<(), JournalError> {
    planes
        .browser
        .with_ability_journal(|store| {
            let Some(store) = store else {
                return Ok(());
            };
            let mut detail = json!({
                "event": "operator.confirm",
                "operation": operation,
                "outcome": outcome.name(),
            });
            if let Some(reason) = outcome.reason() {
                detail["reason"] = json!(reason);
            }
            store.commit_policy_event(JournalEntry {
                format_version: FORMAT_VERSION.into(),
                sequence: 0,
                phase: Phase::PolicyEvent,
                identity: JournalIdentity {
                    principal: crate::principal_label(&facts.principal),
                    ..crate::browser::journal_identity(&facts.identity)
                },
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
            })
        })
        .await
}

#[cfg(test)]
mod tests;
