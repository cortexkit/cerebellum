//! Read only the assigned Inbox, then recheck authority as the reply is queued.

mod memory;
pub(in crate::mail_address) use memory::{Learned, NonMatch};
mod read;
mod send;

use std::{path::PathBuf, sync::Arc, time::Duration};

use cortexkit_role_tool_provider::result::ToolResult;
use serde_json::Value;
use subc_protocol::{call_mode::CallMode, Frame};
use tokio::{sync::mpsc, time::Instant};

use crate::{
    ability_grants::{mail_limit::AssignedMail, AbilityGrants},
    ability_use, AcceptedBindFacts, ModuleError, Planes, RouteSurface, SessionKind,
    TerminalArbiter,
};

use super::super::assigned_tool::{self, Action, Refusal};

pub(in crate::mail_address) use memory::{Memory, Slot};
pub(in crate::mail_address) use read::{Proof, Query};
pub(crate) use read::{Question, Reading};
pub(crate) use send::Delivery;

#[derive(Clone)]
pub(crate) struct Config {
    pub(crate) machine: subc_protocol::MachineId,
    pub(crate) data_home: PathBuf,
    #[cfg(test)]
    pub(crate) clock: Option<u64>,
}

pub(crate) fn caller<'a>(planes: &Planes, facts: &'a AcceptedBindFacts) -> Option<&'a str> {
    if facts.surface != RouteSurface::Tools
        || facts.paired_device.is_some()
        || facts.flow_id.is_some()
    {
        return None;
    }
    let scope = facts.scope.as_ref()?;
    match facts.call_mode {
        CallMode::Classic if facts.codemode_head.is_none() => (),
        CallMode::Codemode
            if cerebellum_core::identity::codemode_carrier_candidate(
                scope,
                &facts.principal,
                &facts.call_mode,
            ) =>
        {
            crate::codemode::live_head(planes, facts).ok()??;
        }
        _ => return None,
    }
    let head = facts.head_context();
    let stamp = crate::codemode::admitted_head_scope(head)?;
    if head.paired_device.is_some()
        || head.identity.session_kind != SessionKind::Primary
        || planes.scopes.is_superseded(scope)
        || planes.scopes.is_superseded(stamp)
    {
        return None;
    }
    ability_use::agent(facts)
}

pub(crate) async fn handle(
    planes: &Planes,
    config: Option<&Config>,
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
) -> Result<(), ModuleError> {
    let h = &frame.header;
    let route = (h.channel, h.epoch, h.corr);
    let Some(facts) = planes.routes.get(h.channel, h.epoch) else {
        return Ok(());
    };
    let Some(owner) = caller(planes, &facts) else {
        return send::refuse(frame, writer, Refusal::AssignmentNotCurrent).await;
    };
    if cerebellum_ability::app_command::raw::unique_all_levels(&frame.body).is_err() {
        return send::refuse(frame, writer, Refusal::InvalidRequest).await;
    }
    let Ok(envelope) = serde_json::from_slice::<Value>(&frame.body) else {
        return send::refuse(frame, writer, Refusal::InvalidRequest).await;
    };
    let Some(object) = envelope.as_object() else {
        return send::refuse(frame, writer, Refusal::InvalidRequest).await;
    };
    if let Err(error) = crate::tool_provider::check_tool_call(object, planes) {
        return crate::tool_provider::send_error(
            error,
            (h.ver, h.channel, h.epoch, h.corr),
            writer,
        )
        .await;
    }
    // Never enter the keyed call journal or retain a result to replay. A key
    // can still let the program's end stop work on an active request.
    let _run = match envelope.get("call_key") {
        Some(Value::String(key)) if crate::journal::call_records::valid_call_key(key) => planes
            .run_calls
            .register(&facts, key, planes.cancellations.get_call(route)),
        None => None,
        Some(_) => return send::refuse(frame, writer, Refusal::InvalidRequest).await,
    };
    let request = match assigned_tool::parse(&envelope["arguments"]) {
        Ok(request) => request,
        Err(reason) => return send::refuse(frame, writer, reason).await,
    };
    let Some(config) = config else {
        return send::refuse(frame, writer, Refusal::SourceUnavailable).await;
    };
    let act = match request.action {
        Action::List { .. } => "list",
        Action::Open { .. } => "open",
    };
    let Some(gate) = TerminalArbiter::current() else {
        return send::refuse(frame, writer, Refusal::SourceUnavailable).await;
    };
    let end = Instant::now() + Duration::from_secs(20);
    let end = crate::call_context::CALL_DEADLINE
        .try_with(|deadline| end.min(*deadline))
        .unwrap_or(end);
    let call = read::Call {
        planes,
        config,
        owner,
        gate: &gate,
        end,
    };
    let answer = tokio::select! {
        biased;
        _ = gate.watch_reply() => {
            send::activity(planes, owner, act, "stopped", 0);
            return Ok(());
        }
        answer = Box::pin(call.read(request)) => answer,
    };
    let reason = match answer {
        Ok(answer) => {
            let marked = answer.count == 0
                || tokio::select! {
                    biased;
                    _ = gate.watch_reply() => false,
                    marked = crate::private_content::mark_assigned_mail(planes, &facts) => marked,
                };
            if marked && !gate.gate.stopped() {
                return Box::pin(send::deliver(planes, frame, writer, owner, act, answer)).await;
            }
            Refusal::SourceUnavailable
        }
        Err(reason) => reason,
    };
    if gate.gate.stopped() {
        send::activity(planes, owner, act, "stopped", 0);
        return Ok(());
    }
    send::activity(planes, owner, act, reason.code(), 0);
    send::refuse(frame, writer, reason).await
}

struct Answer {
    result: ToolResult,
    count: usize,
    store: Arc<AbilityGrants>,
    before: Arc<AssignedMail>,
    after: AssignedMail,
    assignment: String,
    end: Instant,
    references: memory::Pending,
}
