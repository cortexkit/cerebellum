//! Journal-only work that must not keep the runtime alive during shutdown.

use super::*;
use cerebellum_computer::audit::{AuditReply, AuditToken, ComputerAuditError, SharedAudit};

pub(super) async fn wait<X>(
    deadline: std::time::Instant,
    reply: AuditReply<X>,
) -> Result<X, ComputerAuditError> {
    let value = tokio::time::timeout_at(deadline.into(), reply.receive())
        .await
        .map_err(|_| ComputerAuditError::BindingUnavailable)??;
    if std::time::Instant::now() >= deadline {
        return Err(ComputerAuditError::BindingUnavailable);
    }
    Ok(value)
}

pub(super) fn token<R, T, S>(
    audit: SharedAudit<R, T, S>,
    gate: Arc<dyn cerebellum_computer::dispatch::MutationGate>,
    deadline: std::time::Instant,
) -> AuditToken<R, T, S>
where
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
{
    AuditToken::with_deadline(audit, gate, deadline)
}

pub(super) async fn reserve_actuation<R, T, S>(
    mut token: AuditToken<R, T, S>,
    identity: JournalIdentity,
    request: DispatchRequest,
    work: quarantine::CallWork,
) -> Option<(AuditToken<R, T, S>, DispatchRequest)>
where
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
{
    if request.row.action_kind != cerebellum_computer::platform::ActionKind::Observe {
        let descriptor = cerebellum_computer::dispatch::actuation_descriptor(&request).ok()?;
        let claim = wait(
            work.dispatch_deadline(),
            token.request_reserve_ahead(identity, descriptor.clone()),
        )
        .await
        .ok()?;
        token.accept_reserved_ahead(claim, descriptor);
    }
    Some((token, request))
}
