//! The wait for an extension that lets go of a tab later than the caller can
//! wait for it.
//!
//! A failed or cancelled action has ended only when the extension says so: it
//! has then released what it pressed and detached from the tab. On a busy
//! computer that takes longer than a caller should wait. The caller then gets
//! its answer without the proof, and the action's own task goes on waiting. It
//! keeps what made the action safe until then:
//!
//! - the connection's lane, because the extension refuses every other action,
//!   on any tab, while it still cleans one up. Other calls wait their turn as
//!   behind any slow action;
//! - the action's registration as withdrawn, so that an Attach or Dispatch of
//!   it that is still queued is never written;
//! - the call's permits, and the mark on the tab that refuses the next call.

use super::*;
use std::sync::atomic::AtomicBool;
use tokio::sync::oneshot;

/// How long after its Cancel an action's end may stay unproven before the
/// connection is closed. Closing makes the extension let go, but it also ends
/// every agent's claims, and the extension connects again only after half a
/// minute. So this is far longer than a cleanup takes even on an overloaded
/// computer. It stays below [`QUEUE_DEADLINE`], so that a call that waits for
/// its turn meanwhile still gets it.
pub const DETACH_PROOF_DEADLINE: Duration = Duration::from_secs(20);

const _: () = assert!(
    CANCEL_DEADLINE.as_millis() < DETACH_PROOF_DEADLINE.as_millis()
        && DETACH_PROOF_DEADLINE.as_millis() < QUEUE_DEADLINE.as_millis()
);

/// What an action's task tells its caller before the action has ended.
pub(super) struct Answer {
    early: Mutex<Option<oneshot::Sender<ActionOutcome>>>,
    /// The action got its turn, so what is known of the call's work in the
    /// extension is about this action.
    began: AtomicBool,
}

impl Answer {
    pub(super) fn new() -> (Self, oneshot::Receiver<ActionOutcome>) {
        let (sender, receiver) = oneshot::channel();
        let answer = Self {
            early: Mutex::new(Some(sender)),
            began: AtomicBool::new(false),
        };
        (answer, receiver)
    }

    /// Answer the caller while the action's end is still unproven. The caller
    /// may be gone already.
    pub(super) fn give(&self, outcome: ActionOutcome) {
        if let Some(sender) = self.early.lock().unwrap().take() {
            let _ = sender.send(outcome);
        }
    }

    pub(super) fn given(&self) -> bool {
        self.early.lock().unwrap().is_none()
    }

    pub(super) fn begin(&self) {
        self.began.store(true, Ordering::Relaxed);
    }

    pub(super) fn began(&self) -> bool {
        self.began.load(Ordering::Relaxed)
    }
}

impl CallControl {
    /// Ends once an earlier action of the same call was left unproven. A call
    /// that has its answer about that action has nothing to wait for.
    pub(super) async fn left_unproven(&self) {
        match &self.execution {
            Some(execution) => execution.left_unproven().await,
            None => std::future::pending().await,
        }
    }
}

impl ActionOutcome {
    /// Finish an action whose end the extension did not prove.
    pub(super) fn finish_unproven(&mut self, terminal: Terminal) {
        let dispatched = self.phases.contains(&ActionPhase::Dispatched);
        if dispatched && self.input_dispatched != Some(true) {
            self.input_dispatched = None;
        }
        let terminal = if dispatched {
            Terminal::OutcomeUnknown
        } else {
            terminal
        };
        self.finish(terminal, Some(Reason::CancelDeadline));
    }
}

#[cfg(test)]
mod tests;
