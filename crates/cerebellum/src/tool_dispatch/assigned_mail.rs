//! Admit assigned Mail on the route that carries the request.

use std::{sync::Arc, time::Duration};

use cerebellum_core::identity::{AcceptedBindFacts, RouteSurface, SessionKind};
use serde_json::Value;
use subc_protocol::{call_mode::CallMode, Frame};
use tokio::{sync::mpsc, time::Instant};

use crate::ability::call::AbilityCall;
use crate::ability_use::{self, release::ReplyFuture};
use crate::mail_address::{
    assigned_tool::{self, Action, Refusal},
    source::tool::{self as service, Config},
};
use crate::{ModuleError, Planes, TerminalArbiter};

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
    let address = (h.ver, h.channel, h.epoch, h.corr);
    let send_frame = |frame| -> ReplyFuture<'_> { Box::pin(crate::send(writer, frame)) };
    let send_stored = |reply| -> ReplyFuture<'_> {
        Box::pin(async move {
            crate::egress::StoredReply::try_from(reply)?
                .send(writer, planes)
                .await
        })
    };
    let services = service::Services {
        store: planes.management.abilities.ability_grants.as_ref(),
        worker: planes.mail_address.as_deref(),
        activity: &planes.activity,
        build_reply: super::ability_calls::build_reply,
        send_frame: &send_frame,
        send_stored: &send_stored,
    };
    let route = (h.channel, h.epoch, h.corr);
    let Some(facts) = planes.routes.get(h.channel, h.epoch) else {
        return Ok(());
    };
    let Some(owner) = caller(planes, &facts) else {
        return service::refuse(&services, address, Refusal::AssignmentNotCurrent).await;
    };
    if cerebellum_ability::app_command::raw::unique_all_levels(&frame.body).is_err() {
        return service::refuse(&services, address, Refusal::InvalidRequest).await;
    }
    let Ok(envelope) = serde_json::from_slice::<Value>(&frame.body) else {
        return service::refuse(&services, address, Refusal::InvalidRequest).await;
    };
    let Some(object) = envelope.as_object() else {
        return service::refuse(&services, address, Refusal::InvalidRequest).await;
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
    // still lets program termination stop work on an active request.
    let _run = match envelope.get("call_key") {
        Some(Value::String(key)) if cerebellum_core::call::valid_call_key(key) => planes
            .run_calls
            .register(&facts, key, planes.cancellations.get_call(route)),
        None => None,
        Some(_) => return service::refuse(&services, address, Refusal::InvalidRequest).await,
    };
    let request = match assigned_tool::parse(&envelope["arguments"]) {
        Ok(request) => request,
        Err(reason) => return service::refuse(&services, address, reason).await,
    };
    let Some(config) = config else {
        return service::refuse(&services, address, Refusal::SourceUnavailable).await;
    };
    let act = match request.action {
        Action::List { .. } => "list",
        Action::Open { .. } => "open",
    };
    let Some(gate) = TerminalArbiter::current() else {
        return service::refuse(&services, address, Refusal::SourceUnavailable).await;
    };
    let end = Instant::now() + Duration::from_secs(20);
    let end = crate::call_context::CALL_DEADLINE
        .try_with(|deadline| end.min(*deadline))
        .unwrap_or(end);
    let gate: Arc<dyn AbilityCall> = gate;
    let call = service::Call {
        services: &services,
        config,
        owner,
        gate: &gate,
        end,
    };
    let answer = tokio::select! {
        biased;
        _ = gate.watch_reply() => {
            service::activity(services.activity, owner, act, "stopped", 0);
            return Ok(());
        }
        answer = Box::pin(call.read(request)) => answer,
    };
    let reason = match answer {
        Ok(answer) => {
            let marked = answer.count() == 0
                || tokio::select! {
                    biased;
                    _ = gate.watch_reply() => false,
                    marked = crate::private_content::mark_assigned_mail(planes, &facts) => marked,
                };
            if marked && !gate.stopped() {
                return Box::pin(service::deliver(&services, address, owner, act, answer)).await;
            }
            Refusal::SourceUnavailable
        }
        Err(reason) => reason,
    };
    if gate.stopped() {
        service::activity(services.activity, owner, act, "stopped", 0);
        return Ok(());
    }
    service::activity(services.activity, owner, act, reason.code(), 0);
    service::refuse(&services, address, reason).await
}
