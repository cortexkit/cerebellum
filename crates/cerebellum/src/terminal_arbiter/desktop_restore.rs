//! Desktop restore ownership and late-fronting handoff for a call.

use super::{TerminalArbiter, TerminalState};
#[cfg(any(test, all(windows, feature = "desk-probe")))]
use crate::computer_capability::restore::LateWatchObserver;
use crate::computer_capability::restore::{
    forgo_unhanded, handoff, Delivery, RestoreCell, RestoreObligation, RestoreRegistrationRefused,
};
use crate::egress::request_id;
use cerebellum_core::thread_entry::discard_panic;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

impl TerminalArbiter {
    pub(crate) fn start_late_fronting(&self, restore: Option<&Arc<RestoreCell>>) {
        self.handoff_late_fronting(restore, None);
    }

    #[cfg(test)]
    pub(crate) fn observe_late_watch_for_test(
        &self,
    ) -> tokio::sync::oneshot::Receiver<crate::computer::dispatch::LateWatchEnd> {
        let (completed, result) = tokio::sync::oneshot::channel();
        self.observe_late_watch(Box::new(move |observed| {
            let _ = completed.send(observed.expect("this test observes a bracket watch"));
        }));
        result
    }

    #[cfg(any(test, all(windows, feature = "desk-probe")))]
    pub(crate) fn observe_late_watch(&self, observer: LateWatchObserver) {
        *self.late_watch_observer.lock().unwrap() = Some(observer);
    }

    pub(crate) fn handoff_late_fronting(
        &self,
        restore: Option<&Arc<RestoreCell>>,
        delivery: Option<Delivery>,
    ) {
        let (cell, cause) = {
            let state = self.state.lock().unwrap();
            (
                restore.cloned().or_else(|| state.restore.clone()),
                state.cause,
            )
        };
        if let Some(cell) = cell {
            let request = request_id(&self.request);
            let domain = self
                .fronting_domain
                .load(std::sync::atomic::Ordering::Acquire);
            let namespace = self
                .route_namespace
                .load(std::sync::atomic::Ordering::Acquire);
            #[cfg(any(test, all(windows, feature = "desk-probe")))]
            let completed = self.late_watch_observer.lock().unwrap().take();
            let weak = Arc::downgrade(&cell);
            let start = move || {
                if let Some(cell) = weak.upgrade() {
                    handoff(
                        &cell,
                        request,
                        domain,
                        namespace,
                        cause,
                        delivery,
                        #[cfg(any(test, all(windows, feature = "desk-probe")))]
                        completed,
                    );
                }
            };
            cell.start_late_when_ready(start);
        }
    }

    /// Isolate caller fixtures that exercise route-wide cleanup cancellation.
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn set_late_fronting_namespace_for_test(&self, namespace: usize) {
        self.route_namespace
            .store(namespace, std::sync::atomic::Ordering::Release);
    }

    /// Register the restore obligation of a temporary front, before its
    /// first front request. Independent of [`Self::set_release`]: a call may
    /// owe both, and terminal cleanup releases held input first.
    ///
    /// Refused when the terminal reply is already chosen: the obligation is
    /// dropped, releasing its fronting lock, and the worker must not front.
    /// A call owes one restore at a time, so a second registration is refused
    /// too while the first one's decision has not completed.
    pub fn register_restore(
        &self,
        obligation: RestoreObligation,
    ) -> Result<Arc<RestoreCell>, RestoreRegistrationRefused> {
        let mut state = self.state.lock().unwrap();
        if state.chosen.is_some()
            || state
                .restore
                .as_ref()
                .is_some_and(|cell| cell.decided().is_none())
        {
            drop(state);
            drop(obligation);
            return Err(RestoreRegistrationRefused);
        }
        let cell = Arc::new(RestoreCell::new(
            obligation,
            self.fronting_domain
                .load(std::sync::atomic::Ordering::Acquire),
            self.route_namespace
                .load(std::sync::atomic::Ordering::Acquire),
            request_id(&self.request),
        ));
        state.restore = Some(Arc::clone(&cell));
        Ok(cell)
    }

    #[cfg(windows)]
    pub(crate) fn replace_windows_restore(
        &self,
        previous: &Arc<RestoreCell>,
        obligation: RestoreObligation,
    ) -> Result<Arc<RestoreCell>, RestoreRegistrationRefused> {
        let mut state = self.state.lock().unwrap();
        if state.chosen.is_some()
            || state.reply_finalized
            || !state
                .restore
                .as_ref()
                .is_some_and(|cell| Arc::ptr_eq(cell, previous))
            || !previous.settled_windows_restore()
        {
            return Err(RestoreRegistrationRefused);
        }
        let cell = Arc::new(RestoreCell::new(
            obligation,
            self.fronting_domain
                .load(std::sync::atomic::Ordering::Acquire),
            self.route_namespace
                .load(std::sync::atomic::Ordering::Acquire),
            request_id(&self.request),
        ));
        state.restore = Some(Arc::clone(&cell));
        Ok(cell)
    }
}

/// Owns the restore slot until terminal cleanup has handed it to the watch.
/// Dropping the arbiter must not leave the late host and lock in the cell.
pub(crate) struct TakenRestore {
    pub(crate) cell: Arc<RestoreCell>,
    terminal: Option<Arc<TerminalArbiter>>,
}

impl TakenRestore {
    pub(crate) fn take(state: &mut TerminalState, terminal: &Arc<TerminalArbiter>) -> Option<Self> {
        state.restore.take().map(|cell| Self {
            cell,
            terminal: Some(Arc::clone(terminal)),
        })
    }

    pub(crate) fn handoff(&mut self, delivery: Option<Delivery>) {
        if let Some(terminal) = &self.terminal {
            terminal.handoff_late_fronting(Some(&self.cell), delivery);
            self.terminal = None;
        }
    }
}

impl Drop for TakenRestore {
    fn drop(&mut self) {
        if self.terminal.take().is_none() {
            return;
        }
        let result = catch_unwind(AssertUnwindSafe(|| forgo_unhanded(&self.cell)));
        if let Err(payload) = result {
            discard_panic(payload);
        }
    }
}
