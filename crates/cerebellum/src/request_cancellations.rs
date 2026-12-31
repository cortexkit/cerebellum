use super::{CancelHandle, TerminalArbiter, TerminalCause};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};

type RequestKey = (u16, u32, u64);
type RequestCancelMap = std::collections::BTreeMap<RequestKey, CallCancellation>;

#[derive(Clone)]
pub(crate) struct CallCancellation {
    pub(crate) handle: CancelHandle,
    terminal: Arc<OnceLock<Weak<TerminalArbiter>>>,
    frame_cancel: Arc<AtomicBool>,
}

impl From<CancelHandle> for CallCancellation {
    fn from(handle: CancelHandle) -> Self {
        Self {
            handle,
            terminal: Arc::new(OnceLock::new()),
            frame_cancel: Arc::default(),
        }
    }
}

impl CallCancellation {
    pub(super) fn cancel_from_frame(&self) {
        self.frame_cancel.store(true, Ordering::Release);
        self.handle.cancel();
    }

    pub(crate) fn cancelled_by_frame(&self) -> bool {
        self.frame_cancel.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn terminal_for_test(&self) -> Option<Arc<TerminalArbiter>> {
        self.terminal.get().and_then(Weak::upgrade)
    }

    /// The agent whose cursor badge this request drew, if it was a computer
    /// call that drew one.
    pub(crate) fn cursor_agent(&self) -> Option<String> {
        self.terminal
            .get()
            .and_then(Weak::upgrade)
            .and_then(|terminal| terminal.cursor_agent())
    }
}

#[derive(Clone, Default)]
pub(super) struct RequestCancellations(
    pub(super) Arc<std::sync::Mutex<RequestCancelMap>>,
    /// Told of each request that has ended, after its reply was sent.
    pub(super) Arc<tokio::sync::Notify>,
);

pub(super) struct RequestCancellationGuard {
    pub(super) registry: RequestCancellations,
    key: (u16, u32, u64),
    cancel: CallCancellation,
}

impl RequestCancellationGuard {
    pub(super) fn handle(&self) -> &CancelHandle {
        &self.cancel.handle
    }

    pub(super) fn bind_call(&self, terminal: &Arc<TerminalArbiter>) {
        self.cancel.terminal.set(Arc::downgrade(terminal)).unwrap();
        self.handle().bind_call(terminal.clone());
    }
}

impl RequestCancellations {
    pub(super) fn namespace(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
    }
    pub(super) fn register(&self, key: (u16, u32, u64)) -> RequestCancellationGuard {
        let cancel = CallCancellation::from(CancelHandle::pending());
        self.0.lock().unwrap().insert(key, cancel.clone());
        RequestCancellationGuard {
            registry: self.clone(),
            key,
            cancel,
        }
    }
    #[cfg(any(test, target_os = "macos"))]
    pub(super) fn running(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    pub(super) fn get(&self, key: (u16, u32, u64)) -> Option<CancelHandle> {
        self.0
            .lock()
            .unwrap()
            .get(&key)
            .map(|call| call.handle.clone())
    }
    pub(super) fn get_call(&self, key: RequestKey) -> Option<CallCancellation> {
        self.0.lock().unwrap().get(&key).cloned()
    }
    pub(super) fn cancel_route(&self, channel: u16, epoch: u32) {
        crate::computer_capability::restore::cancel_late_fronting_route(
            self.namespace(),
            channel,
            epoch,
        );
        for ((c, e, _), call) in self.0.lock().unwrap().iter() {
            if (*c, *e) == (channel, epoch) {
                call.handle.stop_terminal(TerminalCause::RouteClosed);
                call.handle.cancel();
            }
        }
    }

    pub(super) fn stop_all(&self, cause: TerminalCause) {
        crate::computer_capability::restore::cancel_late_fronting_all(self.namespace());
        for call in self.0.lock().unwrap().values() {
            call.handle.stop_terminal(cause);
        }
    }
}

impl Drop for RequestCancellationGuard {
    fn drop(&mut self) {
        let mut registry = self.registry.0.lock().unwrap();
        // A reused correlation must not be removed by the older task's drop.
        if registry
            .get(&self.key)
            .is_some_and(|call| call.handle.same_signal(self.handle()))
        {
            registry.remove(&self.key);
        }
        drop(registry);
        self.registry.1.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_the_previous_request_keeps_the_reused_correlation_registered() {
        let requests = RequestCancellations::default();
        let key = (1, 2, 3);
        let previous = requests.register(key);
        let current = requests.register(key);
        assert!(!current.handle().same_signal(previous.handle()));
        drop(previous);
        let routed = requests.get(key).unwrap();
        assert!(current.handle().same_signal(&routed));
        routed.cancel();
        assert!(current.handle().is_cancelled());
        drop(current);
        assert!(requests.get(key).is_none());
    }
}
