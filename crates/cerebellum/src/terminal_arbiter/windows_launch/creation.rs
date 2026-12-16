//! Admission for a suspended create request. Native resume is a separate step.

// The daemon path is deliberately not selected by open_app until the worker
// can bind the received process and thread handles, clean up and settle.
#![allow(dead_code)]

use super::LaunchPermit;
use crate::{grant_enforcement::LaunchGrantWitness, CancelHandle, TerminalArbiter};
use cerebellum_computer::app_state::LaunchLatch;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::RecvTimeoutError,
    Arc,
};
use std::time::{Duration, Instant};

const CREATE_CEILING: Duration = Duration::from_secs(20);
const STOP_CHECK_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CreateError {
    Failed,
    Stopped,
    TimedOut,
}

pub(crate) struct DaemonCreation {
    terminal: Option<(Arc<TerminalArbiter>, LaunchPermit)>,
    cancel: CancelHandle,
    grants: LaunchGrantWitness,
    deadline: Instant,
    latch: Arc<LaunchLatch>,
    no_child: Arc<AtomicBool>,
    #[cfg(test)]
    clock: Option<Box<dyn Fn() -> Instant + Send>>,
}

/// Held by the call awaiting the blocking worker, not by the worker itself.
/// Dropping that future closes admission without waiting for the task that
/// observes expired or revoked grants, which may have been dropped too.
pub(crate) struct CreationWaiter {
    latch: Arc<LaunchLatch>,
    no_child: Arc<AtomicBool>,
}

impl CreationWaiter {
    pub(crate) fn exit_unconfirmed(&self) -> bool {
        self.latch.creation_committed() && !self.no_child.load(Ordering::Acquire)
    }
}

impl Drop for CreationWaiter {
    fn drop(&mut self) {
        self.latch.stop();
    }
}

impl DaemonCreation {
    pub(crate) fn capture(
        terminal: Option<Arc<TerminalArbiter>>,
        cancel: CancelHandle,
        process_deadline: Instant,
        action_deadline: Instant,
    ) -> Result<(Self, CreationWaiter), CreateError> {
        let grants = LaunchGrantWitness::capture().ok_or(CreateError::Stopped)?;
        let (terminal, latch) = if let Some(terminal) = terminal {
            let (permit, latch) = terminal
                .prepare_daemon_launch()
                .ok_or(CreateError::Stopped)?;
            (Some((terminal, permit)), latch)
        } else {
            (None, cancel.arm_standalone_launch())
        };
        let no_child = Arc::new(AtomicBool::new(false));
        let waiter = CreationWaiter {
            latch: latch.clone(),
            no_child: no_child.clone(),
        };
        Ok((
            Self {
                terminal,
                cancel,
                grants,
                deadline: process_deadline.min(action_deadline),
                latch,
                no_child,
                #[cfg(test)]
                clock: None,
            },
            waiter,
        ))
    }

    pub(crate) fn handoff<P, S>(
        self,
        reserve: impl FnOnce() -> Option<P>,
        send: impl FnOnce(P, &mut CreationCleanupGuard) -> Result<S, CreateError>,
    ) -> Result<(S, CreationCleanupGuard), CreateError> {
        let mut cleanup = CreationCleanupGuard {
            attempt: self,
            end: None,
        };
        cleanup.check_stop()?;
        if cleanup
            .attempt
            .terminal
            .as_ref()
            .is_some_and(|(terminal, permit)| !terminal.begin_daemon_creation(*permit))
        {
            return Err(CreateError::Stopped);
        }
        let prepared = reserve().ok_or(CreateError::Failed)?;
        cleanup.check_authority()?;
        let sent = send(prepared, &mut cleanup)?;
        Ok((sent, cleanup))
    }

    fn check_time_and_stop(&self, deadline: Instant) -> Result<(), CreateError> {
        if self.cancel.is_cancelled() || self.latch.stopped() || !self.grants.active() {
            self.latch.stop();
            return Err(CreateError::Stopped);
        }
        if self.now() >= deadline {
            self.latch.stop();
            return Err(CreateError::TimedOut);
        }
        Ok(())
    }

    fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(clock) = &self.clock {
            return clock();
        }
        Instant::now()
    }
}

pub(crate) struct CreationCleanupGuard {
    attempt: DaemonCreation,
    end: Option<Instant>,
}

impl CreationCleanupGuard {
    pub(crate) fn deadline(&self) -> Instant {
        self.end.unwrap_or(self.attempt.deadline)
    }

    /// Signature and grant reads can block. Check them before entering the
    /// writer handoff, with neither the slot nor terminal mutex held.
    pub(crate) fn check_authority(&self) -> Result<(), CreateError> {
        self.check_stop()?;
        if self
            .attempt
            .terminal
            .as_ref()
            .is_some_and(|(terminal, permit)| !terminal.daemon_creation_pending(*permit))
            || !self.attempt.grants.is_live()
        {
            self.attempt.latch.stop();
            return Err(CreateError::Stopped);
        }
        self.check_stop()
    }

    pub(crate) fn check_stop(&self) -> Result<(), CreateError> {
        self.attempt.check_time_and_stop(self.deadline())
    }

    /// The slot owner calls this after checking that it can enqueue. A stop
    /// or block teardown racing the checks must still win or lose on the latch.
    pub(crate) fn commit(&mut self) -> Result<(), CreateError> {
        self.check_stop()?;
        let now = self.attempt.now();
        if now >= self.attempt.deadline {
            self.attempt.latch.stop();
            return Err(CreateError::TimedOut);
        }
        self.end = Some(self.attempt.deadline.min(now + CREATE_CEILING));
        if self.attempt.latch.commit_creation() {
            Ok(())
        } else {
            Err(CreateError::Stopped)
        }
    }

    pub(crate) fn receive<T>(
        self,
        mut receive: impl FnMut(Duration) -> Result<Option<T>, RecvTimeoutError>,
    ) -> Result<(T, Self), CreateError> {
        loop {
            self.check_stop()?;
            let wait = self
                .deadline()
                .saturating_duration_since(self.attempt.now());
            match receive(wait.min(STOP_CHECK_INTERVAL)) {
                Ok(Some(app)) => {
                    // Receipt of the process and thread handles does not
                    // grant permission to resume the initial thread.
                    self.check_authority()?;
                    return Ok((app, self));
                }
                Ok(None) => {
                    // Only a matching negative acknowledgment proves there was no child.
                    self.attempt.no_child.store(true, Ordering::Release);
                    self.check_stop()?;
                    return Err(CreateError::Failed);
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.check_stop()?;
                    return Err(CreateError::Failed);
                }
                Err(RecvTimeoutError::Timeout) => continue,
            }
        }
    }
}

impl Drop for CreationCleanupGuard {
    fn drop(&mut self) {
        let unconfirmed = self.attempt.latch.creation_committed()
            && !self.attempt.no_child.load(Ordering::Acquire);
        if let Some((terminal, permit)) = &self.attempt.terminal {
            terminal.acknowledge_daemon_creation(*permit, unconfirmed);
        }
    }
}

#[cfg(test)]
mod tests;
