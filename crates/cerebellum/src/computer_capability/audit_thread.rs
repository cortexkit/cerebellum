//! Journal-only work that must not keep the runtime alive during shutdown.

use super::*;
use cerebellum_computer::audit::{
    note_reservation_cleanup_failure, AuditToken, ComputerAuditError, ComputerPlaneDescriptor,
    ObservationState, SharedAudit, TypedCaptureDispatch,
};
use cerebellum_computer::grounding::ContainmentRung;

pub(super) fn spawn(name: &str, write: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(crate::thread_entry::protect(write))
        .map(drop)
}

pub(super) async fn run<T: Send + 'static>(
    name: &str,
    write: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (result, receive) = tokio::sync::oneshot::channel();
    // Unlike Tokio's blocking pool, this native thread is not joined during
    // runtime shutdown. Only the async caller can act on its acknowledgment.
    spawn(name, move || {
        let _ = result.send(write());
    })
    .ok()?;
    receive.await.ok()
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
    AuditToken::on_runtime(audit, gate, deadline, |audit, finish| {
        spawn("computer-audit-final", move || {
            if finish(&mut lock_audit(&audit)).is_err() {
                note_reservation_cleanup_failure();
            }
        })
        .map_err(|_| ComputerAuditError::BindingUnavailable)
    })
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
    tokio::task::spawn_blocking(move || {
        let _work = work;
        cerebellum_computer::dispatch::reserve_actuation_ahead(&mut token, identity, &request)
            .ok()?;
        Some((token, request))
    })
    .await
    .ok()
    .flatten()
}

#[cfg(all(test, ability_package_host_reviewed))]
tokio::task_local! {
    pub(in crate::computer_capability) static LIST_APPS_AUDIT: Arc<dyn Fn() + Send + Sync>;
}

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
    #[cfg(all(test, ability_package_host_reviewed))]
    let before_lock = LIST_APPS_AUDIT.try_with(Arc::clone).ok();
    let work = quarantine::CallWork::current();
    run("list-apps-audit", move || {
        let _work = work;
        #[cfg(all(test, ability_package_host_reviewed))]
        if let Some(before_lock) = before_lock {
            before_lock();
        }
        let mut audit = lock_audit(&audit);
        // Listing reads no process, so its recorded scope is the whole machine.
        let capability = ComputerCapability::ListApps;
        let rung = ContainmentRung::GlobalNone;
        let observation = ObservationState::HumanUnobserved;
        let descriptor = ComputerPlaneDescriptor::new(capability, rung, observation);
        let reservation = audit.reserve(identity, descriptor).map_err(|_| ())?;
        let dispatch = TypedCaptureDispatch::new(capability, rung, observation)
            .dispatch_material(capability.capability_id().as_bytes().to_vec());
        let token = audit
            .commit_dispatched(reservation, &dispatch, b"session_route".to_vec(), None)
            .map_err(|_| ())?;
        audit
            .finalize_dispatched(
                token,
                serde_json::to_vec(&summary).map_err(|_| ())?,
                Vec::new(),
            )
            .map(drop)
            .map_err(|_| ())
    })
    .await
    .unwrap_or(Err(()))
}
