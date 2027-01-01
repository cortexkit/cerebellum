//! Host-side admission and reply delivery for private-content marks.

use std::time::Duration;

use cerebellum_core::{call_context::CALL_DEADLINE, identity::RouteIdentity};
use serde_json::{json, Map, Value};
use subc_protocol::{scope::ScopeStamp, Frame, Principal, RouteTarget};
use tokio::{sync::mpsc, time::Instant};

use crate::{
    broker_scopes::{Requested, Verified},
    private_content::{self, LiveSessions, ReplyPlane, Source, VerifiedSession, VisitRoutes},
    scope_watch::{BrokerScopeFailure, ScopeKey},
    AcceptedBindFacts, ModuleError, Planes, RouteBindings,
};

impl LiveSessions for Planes {
    fn while_current(&self, key: &ScopeKey, visit: &mut VisitRoutes<'_>) {
        let _ = self.scopes.with_current_capture_epochs([key], || {
            let routes = self.routes.inner.read().unwrap();
            visit(&mut routes.values());
        });
    }
}

// Only the broker can construct Verified. Looking at the route table alone
// can disprove its attribution, but cannot create that proof.
struct Session<'a> {
    verified: &'a Verified<'a>,
    routes: &'a RouteBindings,
}

impl VerifiedSession for Session<'_> {
    fn agent_id(&self) -> Option<&str> {
        self.verified.agent_id()
    }

    fn stamps(&self) -> [Option<&ScopeStamp>; 2] {
        let mut stamps = self.verified.stamps();
        [stamps.next(), stamps.next()]
    }

    fn inspect_routes(&self, visit: &mut VisitRoutes<'_>) {
        let routes = self.routes.inner.read().unwrap();
        visit(&mut routes.values());
    }

    fn read_current(&self, visit: &mut VisitRoutes<'_>) {
        let _ = self.verified.read(|| self.inspect_routes(visit));
    }
}

pub(crate) async fn send_reply(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    plane: ReplyPlane,
    writer: &mpsc::Sender<Frame>,
    address: (u8, u16, u32, u64),
    reply: Value,
) -> Result<(), ModuleError> {
    let (ver, channel, epoch, corr) = address;
    let response = crate::tool_response_frame(ver, channel, epoch, corr, reply)?;
    let delivered: Value = serde_json::from_slice(&response.body).map_err(ModuleError::Json)?;
    mark_delivered(planes, facts, plane, &delivered).await;
    crate::send(writer, response).await
}

pub(crate) async fn mark_delivered(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    plane: ReplyPlane,
    delivered: &Value,
) {
    if let Some(source) = classify_delivered(planes, &facts.identity, plane, delivered) {
        write_delivery_marks(planes, facts, &[source]).await;
    }
}

pub(crate) fn classify_delivered(
    planes: &Planes,
    identity: &RouteIdentity,
    plane: ReplyPlane,
    delivered: &Value,
) -> Option<Source> {
    private_content::classify_reply(&planes.signed_in, identity, plane, delivered)
}

pub(crate) async fn write_delivery_marks(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    sources: &[Source],
) {
    private_content::record_delivery(&planes.private_content, planes, facts, sources).await;
}

#[cfg(any(test, module_fixtures, mail_source_reviewed))]
pub(crate) async fn mark_assigned_mail(planes: &Planes, facts: &AcceptedBindFacts) -> bool {
    private_content::record_assigned_mail(&planes.private_content, planes, facts).await
}

pub(crate) fn is_broca(principal: &Option<Principal>) -> bool {
    matches!(principal, Some(Principal::Reserved { module_id }) if module_id == "broca")
}

pub(crate) fn bind_admitted(principal: &Option<Principal>, target: &RouteTarget) -> bool {
    is_broca(principal)
        && matches!(target, RouteTarget::ManagementSurface { module_id } if module_id == "cerebellum")
}

pub(crate) async fn handle(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    planes: &Planes,
    request: &Map<String, Value>,
) -> Result<(), ModuleError> {
    let (ver, channel, epoch, corr) = (
        frame.header.ver,
        frame.header.channel,
        frame.header.epoch,
        frame.header.corr,
    );
    if !is_broca(&facts.principal) {
        return crate::send_route_error(
            writer,
            ver,
            channel,
            epoch,
            corr,
            "principal_denied",
            "private-content queries need reserved:broca",
        )
        .await;
    }
    let scopes = match Requested::query(request) {
        Ok(parsed) => parsed,
        Err((field, reason)) => {
            return crate::send_invalid_request_response(
                writer, ver, channel, epoch, corr, &field, reason,
            )
            .await
        }
    };
    let reply = query(planes, &scopes).await;
    crate::send_tool_response(writer, ver, channel, epoch, corr, reply).await
}

async fn query(planes: &Planes, requested: &Requested) -> Value {
    // Model Runner waits one second. Leave room for the conservative reply.
    let end = Instant::now() + Duration::from_millis(900);
    let deadline = CALL_DEADLINE
        .try_with(|inbound| end.min(*inbound))
        .unwrap_or(end);
    match requested.verify(&planes.scopes, Some(deadline)).await {
        Ok(verified) => private_content::checked_query(
            &planes.agent_data,
            &planes.private_content,
            &Session {
                verified: &verified,
                routes: &planes.routes,
            },
            deadline,
        )
        .await
        .unwrap_or_else(private_content::closed_answer),
        Err(BrokerScopeFailure::ResyncDeadline) => json!({
            "outcome": "session_unverified",
            "context": null,
            "session": null,
            "detail": {"retry": true},
        }),
        Err(BrokerScopeFailure::NotVerified) => private_content::closed_answer(),
    }
}
