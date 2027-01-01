//! An agent-data write uses the terminal decision and deadline of its own call.

use super::{unavailable, ErrorBody};
use cerebellum_core::call_context::CALL_DEADLINE;
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;

/// Leave time for terminal selection rather than starting another disk sync
/// just as the call expires. This bounds the start, not the syscall itself.
pub(super) const SYNC_RETRY_CUTOFF: Duration = Duration::from_millis(25);

#[derive(Debug)]
pub(crate) enum Failure {
    Refusal(ErrorBody),
    Silent,
}

impl From<ErrorBody> for Failure {
    fn from(error: ErrorBody) -> Self {
        Self::Refusal(error)
    }
}

pub(crate) type Outcome<T> = Result<T, Failure>;

pub(crate) enum AgentDataWrite {
    Intermediate,
    OutcomeBearing,
}

/// Share the route's terminal decision with a checkpoint worker without
/// giving that worker access to the route or to reply delivery.
pub(crate) trait WriteTurn: Send + Sync {
    fn watch_reply(&self) -> tokio::sync::oneshot::Receiver<bool>;
    fn publish_read(&self, publish: Box<dyn FnOnce() + '_>) -> bool;
    fn authorize_write(&self, kind: AgentDataWrite) -> bool;
    fn release_outcome(&self);
    fn silence_outcome(&self) -> bool;
}

#[derive(Clone)]
pub(crate) struct WriteContext {
    terminal: Option<Arc<dyn WriteTurn>>,
    deadline: Option<Instant>,
}

impl WriteContext {
    /// Task locals aren't inherited by blocking workers.
    pub(crate) fn capture(terminal: Option<Arc<dyn WriteTurn>>) -> Self {
        Self {
            terminal,
            deadline: CALL_DEADLINE.try_with(|deadline| *deadline).ok(),
        }
    }

    /// Dropping the wait does not stop blocking I/O. Use this only when
    /// the detached worker can safely finish without the waiting request.
    pub(super) async fn until_stopped<T>(
        &self,
        work: impl std::future::Future<Output = Outcome<T>>,
    ) -> Outcome<T> {
        if let Some(terminal) = &self.terminal {
            tokio::select! {
                biased;
                _ = terminal.watch_reply() => Err(Failure::Silent),
                result = work => result,
            }
        } else {
            work.await
        }
    }

    /// The deadline of the call carrying this request, if it has one.
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    pub(super) fn publish_read(&self, publish: impl FnOnce()) -> Outcome<()> {
        if let Some(terminal) = &self.terminal {
            if !terminal.publish_read(Box::new(publish)) {
                return Err(Failure::Silent);
            }
        } else {
            publish();
        }
        Ok(())
    }

    pub(super) fn authorize(&self, kind: AgentDataWrite) -> Outcome<()> {
        if self
            .terminal
            .as_ref()
            .is_some_and(|terminal| !terminal.authorize_write(kind))
        {
            // The route already has its terminal outcome. Do not send a frame
            // or let the detached worker start another effect.
            return Err(Failure::Silent);
        }
        Ok(())
    }

    pub(super) fn release_outcome(&self) {
        if let Some(terminal) = &self.terminal {
            terminal.release_outcome();
        }
    }

    pub(super) fn unknown_outcome(&self) -> Failure {
        if let Some(terminal) = &self.terminal {
            terminal.silence_outcome();
        }
        Failure::Silent
    }

    pub(super) fn worker_failed(&self, error: tokio::task::JoinError) -> Failure {
        if self
            .terminal
            .as_ref()
            .is_some_and(|terminal| terminal.silence_outcome())
        {
            Failure::Silent
        } else {
            unavailable(error).into()
        }
    }

    pub(super) fn retry_sync(&self, mut sync: impl FnMut() -> std::io::Result<()>) -> bool {
        let Some(deadline) = self.deadline else {
            // Direct calls have no terminal deadline. Try once without
            // spinning indefinitely if the filesystem is still failing.
            return sync().is_ok();
        };
        const PAUSE: Duration = Duration::from_millis(5);
        while deadline.saturating_duration_since(Instant::now()) > SYNC_RETRY_CUTOFF {
            if sync().is_ok() {
                return true;
            }
            std::thread::sleep(PAUSE);
        }
        false
    }
}
