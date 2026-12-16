//! Revocation must still allow a pressed key or mouse button to be released
//! and the action's journal record to be closed. Cancellation therefore signals
//! the running action instead of dropping it. Before each new external effect,
//! the dispatch gate also rechecks the exact grant rows the action selected.

use std::sync::{Arc, Mutex};

use crate::ability_grants::InvocationGuard;
use crate::agent_grants::GrantUse;
#[cfg(any(windows, test))]
use crate::computer_grants::process_approval::ProcessApprovalUse;
use crate::CancelHandle;

#[derive(Default)]
pub(crate) struct CallGrants {
    active: std::sync::atomic::AtomicBool,
    rows: Mutex<Vec<GrantUse>>,
    invocation: Mutex<Option<Arc<InvocationGuard>>>,
    #[cfg(any(windows, test))]
    parent_launch_invocation: Option<Arc<InvocationGuard>>,
    #[cfg(any(windows, test))]
    processes: Mutex<Vec<ProcessApprovalUse>>,
    changed: tokio::sync::Notify,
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
                .any(|row| row.row().id == id)
    }
    pub(crate) fn is_live(&self) -> bool {
        self.ordinary_grants_live() && self.invocation_live()
    }

    pub(crate) fn invocation_live(&self) -> bool {
        self.invocation().is_none_or(|guard| guard.check().is_ok())
    }

    fn invocation(&self) -> Option<Arc<InvocationGuard>> {
        self.invocation.lock().unwrap().clone()
    }

    #[cfg(any(windows, test))]
    fn launch_invocation(&self) -> Option<Arc<InvocationGuard>> {
        self.invocation()
            .or_else(|| self.parent_launch_invocation.clone())
    }

    pub(crate) fn ordinary_grants_live(&self) -> bool {
        #[cfg(any(windows, test))]
        {
            let processes = self.processes.lock().unwrap().clone();
            if !processes.iter().all(ProcessApprovalUse::is_live) {
                return false;
            }
        }
        let rows = self.rows.lock().unwrap().clone();
        rows.iter().all(GrantUse::is_live)
    }

    async fn invalidated(&self) {
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let rows = self.rows.lock().unwrap().clone();
            #[cfg(any(windows, test))]
            let processes = self.processes.lock().unwrap().clone();
            let checks = async {
                let mut waiting = tokio::task::JoinSet::new();
                for row in rows {
                    waiting.spawn(async move { row.invalidated().await });
                }
                #[cfg(any(windows, test))]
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

pub(crate) fn track_invocation(guard: &Arc<InvocationGuard>) {
    let _ = CALL_GRANTS.try_with(|grants| {
        *grants.invocation.lock().unwrap() = Some(Arc::clone(guard));
        // Do not notify `invalidated`: this grant refuses future commits, but
        // the outer call still owns the refusal reply and its journal record.
        if let Some(terminal) = crate::TerminalArbiter::current() {
            terminal.gate.bind_grants(Arc::clone(grants));
        }
    });
}

pub(crate) fn current_invocation() -> Option<Arc<InvocationGuard>> {
    CALL_GRANTS
        .try_with(|grants| grants.invocation())
        .ok()
        .flatten()
}

#[cfg(ability_package_host_reviewed)]
pub(crate) fn inherit<F: std::future::Future>(
    future: F,
) -> impl std::future::Future<Output = F::Output> {
    let grants = CALL_GRANTS.try_with(Arc::clone).ok();
    async move {
        match grants {
            Some(grants) => CALL_GRANTS.scope(grants, future).await,
            None => future.await,
        }
    }
}

#[cfg(any(windows, test))]
pub(crate) fn track_process(process: &ProcessApprovalUse) {
    let _ = CALL_GRANTS.try_with(|grants| {
        grants.processes.lock().unwrap().push(process.clone());
        grants.changed.notify_waiters();
        if let Some(terminal) = crate::TerminalArbiter::current() {
            terminal.gate.bind_grants(Arc::clone(grants));
        }
    });
}

pub(crate) fn track(row: &GrantUse) {
    if let (Some(terminal), Some(id)) = (
        crate::TerminalArbiter::current(),
        row.row().elicitation_ref(),
    ) {
        terminal.track_grant_consent(id);
    }
    let _ = CALL_GRANTS.try_with(|grants| {
        grants.rows.lock().unwrap().push(row.clone());
        row.register(grants);
        grants.changed.notify_waiters();
        if let Some(terminal) = crate::TerminalArbiter::current() {
            terminal.gate.bind_grants(Arc::clone(grants));
        }
    });
}

pub(crate) fn commit_current() -> bool {
    CALL_GRANTS
        .try_with(|grants| grants.is_live())
        .unwrap_or(true)
}

/// A blocking launch worker has no task-local grant scope. Carry the selected
/// uses and invocation from its calling task rather than selecting new grants.
#[cfg(any(windows, test))]
pub(crate) struct LaunchGrantWitness {
    call: Arc<CallGrants>,
    rows: Vec<GrantUse>,
    processes: Vec<ProcessApprovalUse>,
    invocation: Option<Arc<InvocationGuard>>,
}

#[cfg(any(windows, test))]
impl LaunchGrantWitness {
    pub(crate) fn capture() -> Option<Self> {
        CALL_GRANTS
            .try_with(|call| {
                let rows = call.rows.lock().unwrap().clone();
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

    pub(crate) fn is_live(&self) -> bool {
        self.active()
            && self.processes.iter().all(ProcessApprovalUse::is_live)
            && self.rows.iter().all(GrantUse::is_live)
            && self
                .invocation
                .as_ref()
                .is_none_or(|guard| guard.check().is_ok())
            && self.active()
    }

    pub(crate) fn active(&self) -> bool {
        self.call.active.load(std::sync::atomic::Ordering::Acquire)
    }
}

pub(crate) async fn scope<F: std::future::Future>(cancel: CancelHandle, future: F) -> F::Output {
    let grants = Arc::new(CallGrants {
        // A computer call in an ability block installs its own app-grant
        // scope. Its daemon worker still needs the invoking ability's guard.
        #[cfg(any(windows, test))]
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
