//! Operator confirmation for an admitted settings request, before any store change.

use std::sync::Arc;

use cerebellum_core::activity::{Code as Label, Detail, Place};
use serde_json::{json, Value};
use subc_protocol::Frame;
use tokio::{sync::mpsc, time::Instant};

use crate::causes::{beside, Code};
use crate::computer_capability::operator_confirm::{self, Call, Cause, CONFIRM_LIMIT};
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
    /// Why there is no answer: the word in the reply, and what an app says about it.
    Unavailable(&'static str, Code),
}

impl Outcome {
    fn from_cause(cause: Cause) -> Self {
        let (reason, code) = match cause {
            Cause::Declined | Cause::Backoff { .. } => return Self::Declined,
            Cause::PresenceUnavailable => ("presence_unavailable", Code::CheckUnavailable),
            // The service doesn't know this request yet.
            Cause::Unsupported => ("unsupported", Code::ServiceTooOld),
            Cause::NotPermitted => ("not_permitted", Code::CheckFailed),
            Cause::NotConfirmed => ("not_confirmed", Code::CheckNotCompleted),
            Cause::Timeout => ("timeout", Code::CheckNotCompleted),
            // The person closed the app, or its connection ended.
            Cause::RouteClosed => ("route_closed", Code::CheckNotCompleted),
            Cause::NoChannel => ("no_channel", Code::CheckFailed),
            Cause::Cancelled => ("cancelled", Code::CheckNotCompleted),
            Cause::SummaryInvalid => ("summary_invalid", Code::CheckFailed),
        };
        Self::Unavailable(reason, code)
    }

    fn name(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Declined => "operator_confirmation_declined",
            Self::Unavailable(..) => "operator_confirmation_unavailable",
        }
    }

    fn reason(self) -> Option<&'static str> {
        match self {
            Self::Unavailable(reason, _) => Some(reason),
            _ => None,
        }
    }

    fn check(self) -> Check {
        match self {
            Self::Confirmed => Check::Confirmed,
            Self::Declined => Check::Refused(beside(
                json!({"outcome": self.name()}),
                Code::CheckDeclined.cause(),
            )),
            Self::Unavailable(reason, code) => Check::Refused(beside(
                json!({"outcome": self.name(), "detail": {"reason": reason}}),
                code.cause(),
            )),
        }
    }
}

/// Who and what the grant request was about, excluding the selected items.
#[derive(Clone, Copy)]
pub(crate) struct Subject<'a> {
    pub(crate) agent_id: &'a str,
    pub(crate) abilities: &'a [&'a str],
}

/// Ask the operator and note the answer. A confirmed request then goes through
/// the same grant checks before the caller notes whether it was saved.
pub(crate) async fn confirm(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    planes: &Planes,
    subject: Subject<'_>,
    summary: &str,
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
                return Outcome::Unavailable("deadline_too_short", Code::CheckFailed);
            }
            if planes.routes.get(route.0, route.1).is_none() {
                return Outcome::from_cause(Cause::RouteClosed);
            }
            let call = Call {
                wire: Arc::clone(&planes.operator_confirm),
                writer: writer.clone(),
                route,
            };
            match operator_confirm::confirm(Some(&call), summary).await {
                Ok(()) => Outcome::Confirmed,
                Err(cause) => Outcome::from_cause(cause),
            }
        };
        tokio::select! {
            biased;
            _ = reply => {
                let reason = stopped_code(planes, route);
                (Outcome::Unavailable(reason, Code::CheckNotCompleted), true)
            }
            outcome = run => (outcome, false),
        }
    } else {
        (Outcome::from_cause(Cause::NoChannel), false)
    };
    record(
        facts,
        planes,
        subject,
        "operator.confirm",
        outcome.name(),
        outcome.reason(),
    );
    if stopped || terminal.is_some_and(|terminal| terminal.gate.stopped()) {
        if let Outcome::Confirmed = outcome {
            // The request stopped after the operator confirmed it.
            let refused = Err(stopped_code(planes, route));
            record_result(facts, planes, subject, refused);
        }
        Check::Stopped
    } else {
        outcome.check()
    }
}

/// Why a request that stopped has no reply of its own.
pub(crate) fn stopped_code(planes: &Planes, route: (u16, u32)) -> &'static str {
    if planes.routes.get(route.0, route.1).is_none() {
        "route_closed"
    } else {
        "cancelled"
    }
}

/// Note what came of a confirmed request, without any grant contents.
pub(crate) fn record_result(
    facts: &AcceptedBindFacts,
    planes: &Planes,
    subject: Subject<'_>,
    result: Result<(), &str>,
) {
    let (how, reason) = match result {
        Ok(()) => ("saved", None),
        Err(code) => ("refused", Some(code)),
    };
    record(facts, planes, subject, "ability_access.result", how, reason);
}

fn record(
    facts: &AcceptedBindFacts,
    planes: &Planes,
    subject: Subject<'_>,
    what: &'static str,
    how: &'static str,
    reason: Option<&str>,
) {
    let place = match subject.abilities {
        [name] => Place::ability(name),
        _ => Place::unknown(),
    };
    let reason = reason.map(|code| Detail::Reason(Label::new(code)));
    planes.activity.note_with(
        crate::ability::activity::attributed(facts, subject.agent_id, facts.flow_id.as_deref()),
        Label::new(what),
        place,
        Label::new(how),
        reason.as_slice(),
    );
}

#[cfg(test)]
mod tests;
