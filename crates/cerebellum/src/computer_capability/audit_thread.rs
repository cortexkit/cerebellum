//! Journal-only work that must not keep the runtime alive during shutdown.

#[cfg(all(test, ability_package_host_reviewed))]
use super::{Arc, JournalStorage, Redactor, SeverityTaxonomy};
use cerebellum_computer::audit::{AuditReply, ComputerAuditError};
#[cfg(all(test, ability_package_host_reviewed))]
use cerebellum_computer::audit::{AuditToken, SharedAudit};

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

#[cfg(all(test, ability_package_host_reviewed))]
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
