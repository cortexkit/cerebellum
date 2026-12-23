use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, Weak,
};

use cerebellum_computer::app_state::LaunchLatch;
use tokio::sync::Notify;

use crate::{TerminalArbiter, TerminalCause};

/// A caller-owned interrupt signal; firing it never aborts the task that must
/// release held input and finalize the journal.
#[derive(Clone, Debug)]
pub struct CancelHandle(pub(crate) Arc<CancelSignal>);

/// The flag a polling loop reads, and a notifier for a call that waits on
/// something else (a person's answer) and must stop at once when cancelled.
#[derive(Debug, Default)]
pub struct CancelSignal {
    pub(crate) cancelled: AtomicBool,
    pub(crate) notify: Notify,
    pub(crate) terminal: Mutex<Option<Weak<TerminalArbiter>>>,
    pub(crate) standalone_launch: Mutex<Option<Weak<LaunchLatch>>>,
}

impl CancelHandle {
    pub fn pending() -> Self {
        Self(Arc::new(CancelSignal::default()))
    }
    pub fn for_uninterruptible_probe() -> Self {
        Self::pending()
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
    /// The agent whose cursor badge this request drew, if it was a computer
    /// call that drew one.
    pub(crate) fn cursor_agent(&self) -> Option<String> {
        self.0
            .terminal
            .lock()
            .unwrap()
            .as_ref()
            .and_then(Weak::upgrade)
            .and_then(|terminal| terminal.cursor_agent())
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
