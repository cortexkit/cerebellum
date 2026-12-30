//! Revocation must still allow a pressed key or mouse button to be released
//! and the action's journal record to be closed. Cancellation therefore signals
//! the running action instead of dropping it. Before each new external effect,
//! the dispatch gate also rechecks the exact grant rows the action selected.

use std::sync::{Arc, Mutex};

use cerebellum_core::call::Call;

use crate::ability_grants::InvocationGuard;
#[cfg(any(windows, test, permission_fixtures))]
use crate::agent_grants::GrantLapse;
use crate::agent_grants::{ClassificationUse, GrantUse};
use crate::cingulate_client::desk::ConsentDesk;
use crate::computer_grants::once::OnceUse;
#[cfg(any(windows, test, permission_fixtures))]
use crate::computer_grants::process_approval::ProcessApprovalUse;
use crate::CancelHandle;

pub mod reply_release;

pub trait PermissionCall: Call {
    fn bind_grants(&self, grants: Arc<CallGrants>);
    fn track_grant_consent(&self, id: &str);
    fn track_consent(&self, desk: Arc<ConsentDesk>, id: &str);
    fn consent_call_held(&self) -> bool;
}

tokio::task_local! {
    pub static PERMISSION_CALL: Arc<dyn PermissionCall>;
}

pub(crate) fn current_call() -> Option<Arc<dyn PermissionCall>> {
    PERMISSION_CALL.try_with(Arc::clone).ok()
}

#[derive(Default)]
pub struct CallGrants {
    active: std::sync::atomic::AtomicBool,
    rows: Mutex<Vec<TrackedGrant>>,
    invocation: Mutex<Option<Arc<InvocationGuard>>>,
    #[cfg(any(windows, test, permission_fixtures))]
    parent_launch_invocation: Option<Arc<InvocationGuard>>,
    #[cfg(any(windows, test, permission_fixtures))]
    processes: Mutex<Vec<ProcessApprovalUse>>,
    once: Mutex<Vec<OnceUse>>,
    changed: tokio::sync::Notify,
}

#[derive(Clone)]
struct TrackedGrant {
    row: GrantUse,
    classification: Option<Arc<ClassificationUse>>,
}

impl TrackedGrant {
    fn is_live(&self) -> bool {
        match &self.classification {
            Some(read) => read.is_live(),
            None => self.row.is_live(),
        }
    }
}

tokio::task_local! {
    static CALL_GRANTS: Arc<CallGrants>;
}

impl CallGrants {
    pub(crate) fn uses_row(&self, id: &str) -> bool {
        self.active.load(std::sync::atomic::Ordering::Acquire)
            && self
                .rows
                .lock()
                .unwrap()
                .iter()
                .any(|grant| grant.row.row().id == id)
    }
    pub fn is_live(&self) -> bool {
        self.ordinary_grants_live() && self.invocation_live()
    }

    pub fn invocation_live(&self) -> bool {
        self.invocation().is_none_or(|guard| guard.check().is_ok())
    }

    fn invocation(&self) -> Option<Arc<InvocationGuard>> {
        self.invocation.lock().unwrap().clone()
    }

    #[cfg(any(windows, test, permission_fixtures))]
    fn launch_invocation(&self) -> Option<Arc<InvocationGuard>> {
        self.invocation()
            .or_else(|| self.parent_launch_invocation.clone())
    }

    pub fn ordinary_grants_live(&self) -> bool {
        #[cfg(any(windows, test, permission_fixtures))]
        {
            let processes = self.processes.lock().unwrap().clone();
            if !processes.iter().all(ProcessApprovalUse::is_live) {
                return false;
            }
        }
        if !self.once.lock().unwrap().iter().all(OnceUse::is_live) {
            return false;
        }
        let rows = self.rows.lock().unwrap().clone();
        rows.iter().all(TrackedGrant::is_live)
    }

    async fn invalidated(&self) {
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let rows = self.rows.lock().unwrap().clone();
            #[cfg(any(windows, test, permission_fixtures))]
            let processes = self.processes.lock().unwrap().clone();
            let checks = async {
                let mut waiting = tokio::task::JoinSet::new();
                for grant in rows {
                    waiting.spawn(async move {
                        grant.row.invalidated_if(|| grant.is_live()).await;
                    });
                }
                #[cfg(any(windows, test, permission_fixtures))]
                for process in processes {
                    waiting.spawn(async move {
                        // Process exit is also checked synchronously at each
                        // commit; poll here so a waiting call is cancelled.
                        while process.is_live() {
                            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                        }
                    });
                }
                if waiting.is_empty() {
                    std::future::pending::<()>().await;
                } else {
                    let _ = waiting.join_next().await;
                }
            };
            tokio::select! {
                _ = notified => {},
                _ = checks => return,
            }
        }
    }
}

pub fn track_invocation(guard: &Arc<InvocationGuard>) {
    let _ = CALL_GRANTS.try_with(|grants| {
        *grants.invocation.lock().unwrap() = Some(Arc::clone(guard));
        // Do not notify `invalidated`: this grant refuses future commits, but
        // the outer call still owns the refusal reply and its journal record.
        if let Some(call) = current_call() {
            call.bind_grants(Arc::clone(grants));
        }
    });
}

pub fn current_invocation() -> Option<Arc<InvocationGuard>> {
    CALL_GRANTS
        .try_with(|grants| grants.invocation())
        .ok()
        .flatten()
}

#[cfg(ability_package_host_reviewed)]
pub fn inherit<F: std::future::Future>(future: F) -> impl std::future::Future<Output = F::Output> {
    let grants = CALL_GRANTS.try_with(Arc::clone).ok();
    async move {
        match grants {
            Some(grants) => CALL_GRANTS.scope(grants, future).await,
            None => future.await,
        }
    }
}

#[cfg(any(windows, test, permission_fixtures))]
pub(crate) fn track_process(process: &ProcessApprovalUse) {
    let _ = CALL_GRANTS.try_with(|grants| {
        grants.processes.lock().unwrap().push(process.clone());
        grants.changed.notify_waiters();
        if let Some(call) = current_call() {
            call.bind_grants(Arc::clone(grants));
        }
    });
}

/// Keep an answer that allows this call only. The dispatch gate asks about it
/// again before each step.
pub(crate) fn track_once(once: &OnceUse) {
    let _ = CALL_GRANTS.try_with(|grants| {
        grants.once.lock().unwrap().push(once.clone());
        if let Some(call) = current_call() {
            call.bind_grants(Arc::clone(grants));
        }
    });
}

pub fn track(row: &GrantUse) {
    track_grant(row, None);
}

pub fn track_classification(row: &GrantUse) -> Option<Arc<ClassificationUse>> {
    let read = ClassificationUse::new(row);
    track_grant(row, read.clone());
    read
}

fn track_grant(row: &GrantUse, classification: Option<Arc<ClassificationUse>>) {
    reply_release::track(row, classification.as_ref());
    if let (Some(call), Some(id)) = (current_call(), row.row().elicitation_ref()) {
        call.track_grant_consent(id);
    }
    let _ = CALL_GRANTS.try_with(|grants| {
        grants.rows.lock().unwrap().push(TrackedGrant {
            row: row.clone(),
            classification,
        });
        row.register(grants);
        grants.changed.notify_waiters();
        if let Some(call) = current_call() {
            call.bind_grants(Arc::clone(grants));
        }
    });
}

pub fn commit_current() -> bool {
    CALL_GRANTS
        .try_with(|grants| grants.is_live())
        .unwrap_or(true)
}

/// Carry the selected grants to a worker that cannot see the caller's task locals.
pub fn commit_checker() -> impl Fn() -> bool + Send + Sync + 'static {
    let grants = current_grants();
    move || grants.as_ref().is_none_or(|grants| grants.is_live())
}

pub fn current_grants() -> Option<Arc<CallGrants>> {
    CALL_GRANTS.try_with(Arc::clone).ok()
}

pub fn inherit_blocking<T>(work: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let grants = current_grants();
    move || match grants {
        Some(grants) => CALL_GRANTS.sync_scope(grants, work),
        None => work(),
    }
}

/// A blocking launch worker has no task-local grant scope. Carry the selected
/// uses and invocation from its calling task rather than selecting new grants.
#[cfg(any(windows, test, permission_fixtures))]
pub struct LaunchGrantWitness {
    call: Arc<CallGrants>,
    rows: Vec<GrantUse>,
    processes: Vec<ProcessApprovalUse>,
    invocation: Option<Arc<InvocationGuard>>,
}

#[cfg(any(windows, test, permission_fixtures))]
impl LaunchGrantWitness {
    pub fn capture() -> Option<Self> {
        CALL_GRANTS
            .try_with(|call| {
                // A website read held for its own approval may follow the row
                // that replaced its grant. A launch never does: it checks the
                // row the call selected.
                let rows: Vec<_> = call
                    .rows
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|grant| grant.row.clone())
                    .collect();
                let processes = call.processes.lock().unwrap().clone();
                if rows.is_empty() && processes.is_empty() {
                    return None;
                }
                Some(Self {
                    call: Arc::clone(call),
                    rows,
                    processes,
                    invocation: call.launch_invocation(),
                })
            })
            .ok()
            .flatten()
    }

    /// The full check, which can read the grant files and the process. Call it
    /// with no lock held that another thread may wait on. `admit` later
    /// confirms the returned proof without blocking.
    pub fn prove(&self) -> Result<LaunchProof, GrantLapse> {
        // Read before the guard's full check, so a publication during that
        // check refuses at the final step as well.
        let invocation = match &self.invocation {
            Some(guard) => Some(guard.launch_publication().ok_or(GrantLapse::Ended)?),
            None => None,
        };
        if !self.active() || !self.processes.iter().all(ProcessApprovalUse::is_live) {
            return Err(GrantLapse::Ended);
        }
        let rows = self
            .rows
            .iter()
            .map(GrantUse::prove_for_launch)
            .collect::<Result<Vec<_>, _>>()?;
        let invocation_live = self
            .invocation
            .as_ref()
            .is_none_or(|guard| guard.check().is_ok());
        (invocation_live && self.active())
            .then_some(LaunchProof { rows, invocation })
            .ok_or(GrantLapse::Ended)
    }

    /// The final admission step immediately before an irreversible launch
    /// effect, which may run under a lock other threads wait on. It never
    /// waits, reads files, asks the OS about a process, allocates or notifies:
    /// each check is on in-memory state already selected by `prove`, and any
    /// that cannot be made without waiting refuses. The rows' expiry is checked
    /// last. Hold the returned value only across the decision itself; while it
    /// is held, no grant publication can start.
    pub fn admit(&self, proof: &LaunchProof) -> Option<impl Sized + '_> {
        if !self.active() {
            return None;
        }
        let publications = GrantUse::admit_proven(&self.rows, &proof.rows)?;
        if !self
            .processes
            .iter()
            .all(ProcessApprovalUse::still_approved)
        {
            return None;
        }
        let invocation = match (&self.invocation, proof.invocation) {
            (Some(guard), Some(publication)) => Some(guard.hold_final(publication)?),
            (None, None) => None,
            _ => return None,
        };
        (GrantUse::proven_rows_unexpired(&self.rows, &proof.rows) && self.active())
            .then_some((publications, invocation))
    }

    pub fn active(&self) -> bool {
        self.call.active.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// What a launch's full check proved about each selected grant row. Only
/// `admit` uses it, so the final step confirms those rows without selecting
/// others.
#[cfg(any(windows, test, permission_fixtures))]
pub struct LaunchProof {
    rows: Vec<crate::agent_grants::LaunchRowProof>,
    /// The ability store's publication count, read before the invocation's
    /// full check.
    invocation: Option<u64>,
}

pub async fn scope<F: std::future::Future>(cancel: CancelHandle, future: F) -> F::Output {
    let grants = Arc::new(CallGrants {
        // A computer call in an ability block installs its own app-grant
        // scope. Its daemon worker still needs the invoking ability's guard.
        #[cfg(any(windows, test, permission_fixtures))]
        parent_launch_invocation: CALL_GRANTS
            .try_with(|parent| parent.launch_invocation())
            .ok()
            .flatten(),
        ..CallGrants::default()
    });
    grants
        .active
        .store(true, std::sync::atomic::Ordering::Release);
    struct Active(Arc<CallGrants>);
    impl Drop for Active {
        fn drop(&mut self) {
            self.0
                .active
                .store(false, std::sync::atomic::Ordering::Release);
        }
    }
    let _active = Active(Arc::clone(&grants));
    CALL_GRANTS
        .scope(Arc::clone(&grants), async {
            tokio::pin!(future);
            tokio::select! {
                result = &mut future => result,
                _ = grants.invalidated() => {
                    #[cfg(all(windows, feature = "desk-probe", debug_assertions))]
                    cerebellum_windows::desk_note!("grant_enforcement.cancel", "tracked grant watcher requested cancellation");
                    cancel.cancel();
                    future.await
                },
            }
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[tokio::test]
    async fn nested_grants_end_only_their_own_list_and_keep_the_launch_invocation() {
        let calendar = crate::ability_grants::CalendarCall::new(None);
        let outer = scope(CancelHandle::pending(), async {
            calendar.track();
            let outer = current_grants().unwrap();
            let inner = scope(CancelHandle::pending(), async {
                let inner = current_grants().unwrap();
                assert!(!Arc::ptr_eq(&inner, &outer));
                assert!(outer.active.load(Ordering::Acquire));
                assert!(inner.active.load(Ordering::Acquire));
                assert!(current_invocation().is_none());
                assert!(calendar.is_invocation(&inner.launch_invocation().unwrap()));
                inner
            })
            .await;
            assert!(!inner.active.load(Ordering::Acquire));
            assert!(outer.active.load(Ordering::Acquire));
            assert!(Arc::ptr_eq(&outer, &current_grants().unwrap()));
            assert!(calendar.is_invocation(&current_invocation().unwrap()));
            outer
        })
        .await;
        assert!(!outer.active.load(Ordering::Acquire));
        assert!(current_grants().is_none());
    }

    #[cfg(ability_package_host_reviewed)]
    #[tokio::test]
    async fn inherited_job_reads_the_same_list_even_after_it_has_ended() {
        let (grants, live_job, ended_job) = scope(CancelHandle::pending(), async {
            let grants = current_grants().unwrap();
            let observe = || async {
                let grants = current_grants().unwrap();
                let active = grants.active.load(Ordering::Acquire);
                (grants, active)
            };
            let live_job = tokio::spawn(inherit(observe()));
            let ended_job = inherit(observe());
            (grants, live_job.await.unwrap(), ended_job)
        })
        .await;
        assert!(Arc::ptr_eq(&grants, &live_job.0));
        assert!(live_job.1);
        assert!(current_grants().is_none());
        let (ended_grants, active) = ended_job.await;
        assert!(Arc::ptr_eq(&grants, &ended_grants));
        assert!(!active);
        assert!(current_grants().is_none());
    }
}
