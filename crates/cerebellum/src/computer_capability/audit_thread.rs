//! Journal-only work that must not keep the runtime alive during shutdown.

use super::*;
use cerebellum_computer::audit::{
    ComputerPlaneDescriptor, ObservationState, SharedAudit, TypedCaptureDispatch,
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
