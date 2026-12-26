//! What a Fonso would lose if this process ended now.

use std::sync::Arc;

use cerebellum_core::health::DetachedWorkerGuard;
use tokio::sync::Notify;

use crate::Planes;

/// Counts the rest of a call that goes on after its reply, and tells when it ends.
pub(crate) struct DetachedWorker {
    counted: Option<DetachedWorkerGuard>,
    ended: Arc<Notify>,
}

impl Drop for DetachedWorker {
    fn drop(&mut self) {
        // The count has to be down when somebody looks because of the signal.
        self.counted = None;
        self.ended.notify_waiters();
    }
}

impl Planes {
    pub(crate) fn enter_detached_worker(&self) -> DetachedWorker {
        DetachedWorker {
            counted: Some(self.health.enter_detached_worker()),
            ended: Arc::clone(&self.cancellations.1),
        }
    }
}

#[cfg(any(test, target_os = "macos"))]
impl Planes {
    /// Whether a Fonso would lose something: an open agent browser, a tab of the
    /// person's Chrome, a login capture, a card that waits for an answer, or a
    /// running call. Up to `own_calls` running calls don't count, because they
    /// are the caller's own.
    pub(crate) fn work_is_open(&self, own_calls: usize) -> bool {
        self.sessions.any_open()
            || self.user_browser.target().any_claim()
            || self.capture.in_progress()
            || self.consent.any_waiting()
            || self.cancellations.running() > own_calls
            || self.health.detached_workers() > 0
    }

    /// Resolves when one of these may have ended. It hears of everything that ends
    /// after this function returns, also before it is awaited. So call it first,
    /// then look with [`Self::work_is_open`], then await it.
    pub(crate) fn work_ends(&self) -> impl std::future::Future<Output = ()> + Send + '_ {
        let browser = self.sessions.settled().notified();
        let tab = self.user_browser.target().claims_ended().notified();
        let card = self.consent.changed().notified();
        let call = self.cancellations.1.notified();
        let capture = self.capture.capture_ended();
        async move {
            tokio::select! {
                () = browser => {}
                () = tab => {}
                () = card => {}
                () = call => {}
                () = capture => {}
            }
        }
    }
}
