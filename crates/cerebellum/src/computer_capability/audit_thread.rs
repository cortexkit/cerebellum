//! Journal-only work that must not keep the runtime alive during shutdown.

use super::*;
use cerebellum_computer::audit::{
    AuditReply, AuditToken, ComputerAuditError, ComputerPlaneDescriptor, ObservationState,
    SharedAudit, TypedCaptureDispatch,
};
use cerebellum_computer::grounding::ContainmentRung;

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

pub(super) fn queue_late_cleanup<R, T, S>(
    audit: &SharedAudit<R, T, S>,
    identity: JournalIdentity,
    capability: ComputerCapability,
    result: serde_json::Value,
) -> AuditReply<()>
where
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
{
    // The restore has already ended. A shutdown signal cannot undo it or
    // make an accepted report optional.
    audit.request(move |audit| {
        audit
            .record_fronting_cleanup(identity, capability, result)
            .map(drop)
    })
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

/// Bracket a one-way focus request on the platform worker. Its row is
/// independent of the later read or element action, which may never run.
pub(super) fn foreground_dispatch<R, T, S, X>(
    audit: &SharedAudit<R, T, S>,
    deadline: std::time::Instant,
    capability: ComputerCapability,
    identity: JournalIdentity,
    dispatch: impl FnOnce() -> (X, Vec<u8>),
) -> Result<(X, bool), ComputerAuditError>
where
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
{
    let rung = ContainmentRung::GlobalNone;
    let observation = ObservationState::HumanUnobserved;
    let reservation = audit
        .reserve(
            Some(deadline),
            identity,
            ComputerPlaneDescriptor::new(capability, rung, observation),
            |audit, reservation| {
                audit
                    .finalize_rejected(reservation, FRONT_STOPPED.to_vec())
                    .map(drop)
            },
        )
        .wait(Some(deadline))?
        .take();
    let marker = TypedCaptureDispatch::new(capability, rung, observation)
        .dispatch_material(b"foreground_front".to_vec());
    let commitment = audit
        .commit_app_grant_dispatch(
            Some(deadline),
            reservation,
            marker,
            FRONT_UNKNOWN.to_vec(),
            Vec::new(),
        )
        .wait(Some(deadline))?;
    // Keep the claim through the platform call. Unwinding before a known
    // result enqueues an unknown outcome instead of dropping the final slot.
    let (result, material) = dispatch();
    let token = commitment.take();
    let finalized = audit
        .finalize(
            token.action_obligation_id(),
            Some(deadline),
            move |audit, _| {
                audit
                    .finalize_dispatched(token, material, Vec::new())
                    .map(drop)
            },
        )
        .wait(Some(deadline))
        .is_ok();
    Ok((result, finalized))
}

pub(super) const FRONT_STOPPED: &[u8] = br#"{"outcome":"dispatch_stopped"}"#;
pub(super) const FRONT_UNKNOWN: &[u8] =
    br#"{"outcome":"dispatch_outcome_unknown","detail":{"dispatched":true}}"#;

/// A text-free row for `list_apps`: the capability and count, never app names.
pub(super) async fn list_apps<R, T, S>(
    audit: SharedAudit<R, T, S>,
    identity: JournalIdentity,
    summary: Value,
) -> Result<(), ()>
where
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
{
    let deadline = quarantine::CallWork::current().dispatch_deadline();
    let material = serde_json::to_vec(&summary).map_err(|_| ())?;
    wait(
        deadline,
        audit.transaction(Some(deadline), move |audit| {
            // Listing reads no process, so its recorded scope is the whole machine.
            let capability = ComputerCapability::ListApps;
            let rung = ContainmentRung::GlobalNone;
            let observation = ObservationState::HumanUnobserved;
            let descriptor = ComputerPlaneDescriptor::new(capability, rung, observation);
            let reservation = audit.reserve(identity, descriptor)?;
            let dispatch = TypedCaptureDispatch::new(capability, rung, observation)
                .dispatch_material(capability.capability_id().as_bytes().to_vec());
            let token =
                audit.commit_dispatched(reservation, &dispatch, b"session_route".to_vec(), None)?;
            audit
                .finalize_dispatched(token, material, Vec::new())
                .map(drop)
        }),
    )
    .await
    .map_err(|_| ())
}
