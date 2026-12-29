use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, Weak,
};

use cerebellum_computer::app_state::LaunchLatch;
use tokio::sync::Notify;

use cerebellum_core::call::{Call, TerminalCause};

/// A caller-owned interrupt signal; firing it never aborts the task that must
/// release held input and finalize the journal.
#[derive(Clone, Debug)]
pub struct CancelHandle(Arc<CancelSignal>);

/// The flag a polling loop reads, and a notifier for a call that waits on
/// something else (a person's answer) and must stop at once when cancelled.
#[derive(Debug, Default)]
pub struct CancelSignal {
    cancelled: AtomicBool,
    notify: Notify,
    terminal: Mutex<Option<Weak<dyn Call>>>,
    standalone_launch: Mutex<Option<Weak<LaunchLatch>>>,
}

impl CancelHandle {
    pub fn pending() -> Self {
        Self(Arc::new(CancelSignal::default()))
    }
    pub fn for_uninterruptible_probe() -> Self {
        Self::pending()
    }
    pub(crate) fn same_signal(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    pub(crate) fn bind_call(&self, call: Arc<dyn Call>) {
        *self.0.terminal.lock().unwrap() = Some(Arc::downgrade(&call));
    }
    pub fn cancel(&self) {
        self.stop_terminal(TerminalCause::Cancelled);
        self.0.cancelled.store(true, Ordering::Release);
        if let Some(latch) = self
            .0
            .standalone_launch
            .lock()
            .unwrap()
            .take()
            .and_then(|latch| latch.upgrade())
        {
            latch.stop();
        }
        self.0.notify.notify_waiters();
    }

    pub(crate) fn arm_standalone_launch(&self) -> Arc<LaunchLatch> {
        let latch = Arc::<LaunchLatch>::default();
        let mut registered = self.0.standalone_launch.lock().unwrap();
        if self.is_cancelled() {
            latch.stop();
        }
        *registered = Some(Arc::downgrade(&latch));
        latch
    }
    pub(crate) fn stop_terminal(&self, cause: TerminalCause) {
        if let Some(terminal) = self
            .0
            .terminal
            .lock()
            .unwrap()
            .as_ref()
            .and_then(Weak::upgrade)
        {
            terminal.stop(cause);
        }
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
    }
    /// Resolve once the handle is cancelled, immediately if it already is.
    pub async fn cancelled(&self) {
        loop {
            // Registered before the flag is read, so a cancel landing between
            // the read and the wait still wakes this.
            let notified = self.0.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}
