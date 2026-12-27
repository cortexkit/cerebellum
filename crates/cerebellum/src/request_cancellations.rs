use super::{CancelHandle, TerminalCause};
use std::sync::Arc;

type RequestKey = (u16, u32, u64);
type RequestCancelMap = std::collections::BTreeMap<RequestKey, CancelHandle>;

#[derive(Clone, Default)]
pub(super) struct RequestCancellations(
    pub(super) Arc<std::sync::Mutex<RequestCancelMap>>,
    /// Told of each request that has ended, after its reply was sent.
    pub(super) Arc<tokio::sync::Notify>,
);

pub(super) struct RequestCancellationGuard {
    pub(super) registry: RequestCancellations,
    key: (u16, u32, u64),
    pub(super) handle: CancelHandle,
}

impl RequestCancellations {
    pub(super) fn namespace(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
    }
    pub(super) fn register(&self, key: (u16, u32, u64)) -> RequestCancellationGuard {
        let handle = CancelHandle::pending();
        self.0.lock().unwrap().insert(key, handle.clone());
        RequestCancellationGuard {
            registry: self.clone(),
            key,
            handle,
        }
    }
    #[cfg(any(test, target_os = "macos"))]
    pub(super) fn running(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    pub(super) fn get(&self, key: (u16, u32, u64)) -> Option<CancelHandle> {
        self.0.lock().unwrap().get(&key).cloned()
    }
    pub(super) fn cancel_route(&self, channel: u16, epoch: u32) {
        crate::computer_capability::restore::cancel_late_fronting_route(
            self.namespace(),
            channel,
            epoch,
        );
        for ((c, e, _), handle) in self.0.lock().unwrap().iter() {
            if (*c, *e) == (channel, epoch) {
                handle.stop_terminal(TerminalCause::RouteClosed);
                handle.cancel();
            }
        }
    }

    pub(super) fn stop_all(&self, cause: TerminalCause) {
        crate::computer_capability::restore::cancel_late_fronting_all(self.namespace());
        for handle in self.0.lock().unwrap().values() {
            handle.stop_terminal(cause);
        }
    }
}

impl Drop for RequestCancellationGuard {
    fn drop(&mut self) {
        let mut registry = self.registry.0.lock().unwrap();
        // A reused correlation must not be removed by the older task's drop.
        if registry
            .get(&self.key)
            .is_some_and(|handle| Arc::ptr_eq(&handle.0, &self.handle.0))
        {
            registry.remove(&self.key);
        }
        drop(registry);
        self.registry.1.notify_waiters();
    }
}
