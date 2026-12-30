//! Admission for a suspended create request. Native resume is a separate step.

use super::{resume_admitted, LaunchPermit};
use crate::computer_capability::call::DesktopCall;
use cerebellum_computer::app_state::{source::WindowsResumeFailure, LaunchLatch};
use cerebellum_permissions::{
    agent_grants::GrantLapse,
    cancel_handle::CancelHandle,
    grant_enforcement::{LaunchGrantWitness, LaunchProof},
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::RecvTimeoutError,
    Arc,
};
use std::time::{Duration, Instant};

#[cfg(any(test, desktop_fixtures))]
pub(crate) mod fixtures;

const CREATE_CEILING: Duration = Duration::from_secs(20);
const STOP_CHECK_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreateError {
    Failed,
    Stopped,
    TimedOut,
    /// Nobody stopped the launch, but the program couldn't be confirmed to be
    /// the approved one. An agent that read this as a cancellation would
    /// believe that the person had stopped it.
    ProgramUnconfirmed,
}

impl From<GrantLapse> for CreateError {
    fn from(lapse: GrantLapse) -> Self {
        match lapse {
            GrantLapse::Ended => Self::Stopped,
            GrantLapse::ProgramUnconfirmed => Self::ProgramUnconfirmed,
        }
    }
}

pub struct DaemonCreation {
    terminal: Option<(Arc<dyn DesktopCall>, LaunchPermit)>,
    cancel: CancelHandle,
    grants: LaunchGrantWitness,
    deadline: Instant,
    latch: Arc<LaunchLatch>,
    resolved: Arc<AtomicBool>,
    #[cfg(any(test, desktop_fixtures))]
    clock: Option<Box<dyn Fn() -> Instant + Send + Sync>>,
    /// Runs after the full authority check and before the final admission
    /// check, so a test can change authority in exactly that window.
    #[cfg(any(test, desktop_fixtures))]
    before_final_admission: Option<Box<dyn Fn() + Send + Sync>>,
}

/// Held by the call awaiting the blocking worker, not by the worker itself.
/// Dropping that future closes admission without waiting for the task that
/// observes expired or revoked grants, which may have been dropped too.
pub struct CreationWaiter {
    latch: Arc<LaunchLatch>,
    resolved: Arc<AtomicBool>,
}

impl CreationWaiter {
    #[cfg(windows)]
    pub fn evidence(&self) -> CreationEvidence {
        CreationEvidence {
            latch: self.latch.clone(),
            resolved: self.resolved.clone(),
        }
    }

    #[cfg(any(test, desktop_fixtures))]
    pub fn exit_unconfirmed(&self) -> bool {
        self.latch.creation_committed() && !self.resolved.load(Ordering::Acquire)
    }
}

#[cfg(windows)]
pub struct CreationEvidence {
    pub(crate) latch: Arc<LaunchLatch>,
    resolved: Arc<AtomicBool>,
}

#[cfg(windows)]
impl CreationEvidence {
    pub fn exit_unconfirmed(&self) -> bool {
        self.latch.creation_committed() && !self.resolved.load(Ordering::Acquire)
    }

    pub(crate) fn transfer_runnable_child(&self) {
        self.resolved.store(true, Ordering::Release);
    }
}

impl Drop for CreationWaiter {
    fn drop(&mut self) {
        self.latch.stop();
    }
}

impl DaemonCreation {
    pub fn capture(
        terminal: Option<Arc<dyn DesktopCall>>,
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
        let resolved = Arc::new(AtomicBool::new(false));
        let waiter = CreationWaiter {
            latch: latch.clone(),
            resolved: resolved.clone(),
        };
        Ok((
            Self {
                terminal,
                cancel,
                grants,
                deadline: process_deadline.min(action_deadline),
                latch,
                resolved,
                #[cfg(any(test, desktop_fixtures))]
                clock: None,
                #[cfg(any(test, desktop_fixtures))]
                before_final_admission: None,
            },
            waiter,
        ))
    }

    #[cfg(windows)]
    pub fn limit_process_deadline(mut self, deadline: Instant) -> Self {
        self.deadline = self.deadline.min(deadline);
        self
    }

    pub fn handoff<P, S>(
        self,
        reserve: impl FnOnce() -> Option<P>,
        send: impl FnOnce(P, &mut CreationCleanupGuard) -> Result<S, CreateError>,
    ) -> Result<(S, CreationCleanupGuard), CreateError> {
        let mut cleanup = CreationCleanupGuard {
            attempt: Arc::new(self),
            end: None,
            proof: None,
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
        // Signature and grant reads can block. Make them before entering the
        // writer handoff, with neither the slot nor terminal mutex held.
        cleanup.proof = Some(cleanup.attempt.check_authority(cleanup.deadline())?);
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

    /// The full check: the terminal permit, then every selected grant, process
    /// approval and ability invocation, which can block on store and process
    /// reads. The returned proof is confirmed by `final_admission`.
    fn check_authority(&self, deadline: Instant) -> Result<LaunchProof, CreateError> {
        self.check_time_and_stop(deadline)?;
        let proof = if self
            .terminal
            .as_ref()
            .is_some_and(|(terminal, permit)| !terminal.daemon_creation_pending(*permit))
        {
            Err(CreateError::Stopped)
        } else {
            self.grants.prove().map_err(CreateError::from)
        };
        // First, because the proof also fails when its readings run out of
        // time, or when the call was stopped while they ran.
        self.check_time_and_stop(deadline)?;
        proof.inspect_err(|_| {
            self.latch.stop();
        })
    }

    /// The last check before an irreversible step: the create frame's commit
    /// bit, or native resume. It may run under the reply-slot lock, so it
    /// confirms `proof` without waiting, reading files or notifying, and its
    /// time check comes after every step that could have waited. Hold the
    /// returned guard only across the latch transition. Also returns the time
    /// of that last check.
    fn final_admission(
        &self,
        proof: Option<&LaunchProof>,
        deadline: Instant,
    ) -> Result<(impl Sized + '_, Instant), CreateError> {
        self.check_time_and_stop(deadline)?;
        #[cfg(any(test, desktop_fixtures))]
        if let Some(hook) = &self.before_final_admission {
            hook();
        }
        let Some(held) = proof.and_then(|proof| self.grants.admit(proof)) else {
            self.latch.stop();
            return Err(CreateError::Stopped);
        };
        if self.cancel.is_cancelled() || self.latch.stopped() {
            self.latch.stop();
            return Err(CreateError::Stopped);
        }
        let now = self.now();
        if now >= deadline {
            self.latch.stop();
            return Err(CreateError::TimedOut);
        }
        Ok((held, now))
    }

    fn now(&self) -> Instant {
        #[cfg(any(test, desktop_fixtures))]
        if let Some(clock) = &self.clock {
            return clock();
        }
        Instant::now()
    }
}

pub struct CreationCleanupGuard {
    attempt: Arc<DaemonCreation>,
    end: Option<Instant>,
    /// Set by the full check before the writer handoff; taken by `commit`.
    proof: Option<LaunchProof>,
}

impl CreationCleanupGuard {
    pub fn deadline(&self) -> Instant {
        self.end.unwrap_or(self.attempt.deadline)
    }

    pub fn check_stop(&self) -> Result<(), CreateError> {
        self.attempt.check_time_and_stop(self.deadline())
    }

    /// The slot owner calls this after checking that it can enqueue. A stop
    /// or block teardown racing the checks must still win or lose on the latch.
    /// Authority that lapsed after the full check refuses here, without
    /// waiting for the grant watcher to stop the latch.
    pub fn commit(&mut self) -> Result<(), CreateError> {
        let proof = self.proof.take();
        let (held, now) = self
            .attempt
            .final_admission(proof.as_ref(), self.attempt.deadline)?;
        self.end = Some(self.attempt.deadline.min(now + CREATE_CEILING));
        let committed = self.attempt.latch.commit_creation();
        drop(held);
        if committed {
            Ok(())
        } else {
            Err(CreateError::Stopped)
        }
    }

    pub fn receive<T>(
        self,
        mut receive: impl FnMut(Duration) -> Result<Option<T>, RecvTimeoutError>,
    ) -> Result<(T, Self), CreateError> {
        loop {
            self.check_stop()?;
            let wait = self
                .deadline()
                .saturating_duration_since(self.attempt.now());
            match receive(wait.min(STOP_CHECK_INTERVAL)) {
                // A delivered pair still needs binding and cleanup if stop
                // won while we waited; possession does not grant resume.
                Ok(Some(app)) => return Ok((app, self)),
                Ok(None) => {
                    // Only a matching negative acknowledgment proves there was no child.
                    self.attempt.resolved.store(true, Ordering::Release);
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

    pub fn resume_authority(&self) -> ResumeAuthority {
        ResumeAuthority {
            attempt: self.attempt.clone(),
            deadline: self.deadline(),
        }
    }

    pub fn into_cleanup(self) -> impl FnOnce(bool) {
        // The closure owns the guard itself, including its unwind path.
        move |exit_confirmed| {
            if exit_confirmed {
                self.attempt.resolved.store(true, Ordering::Release);
            }
            drop(self);
        }
    }
}

pub struct ResumeAuthority {
    attempt: Arc<DaemonCreation>,
    deadline: Instant,
}

impl ResumeAuthority {
    #[cfg(windows)]
    pub fn refuse_image(&self) {
        if let Some((terminal, permit)) = &self.attempt.terminal {
            terminal.refuse_windows_launch_image(*permit);
        }
    }

    #[cfg(any(test, desktop_fixtures))]
    pub fn resume(
        &self,
        native: impl FnOnce() -> Result<(), WindowsResumeFailure>,
    ) -> Result<Result<(), WindowsResumeFailure>, CreateError> {
        self.resume_with(|| Some(()), |()| native())
    }

    pub fn resume_with<Leave>(
        &self,
        authorize: impl FnOnce() -> Option<Leave>,
        native: impl FnOnce(Leave) -> Result<(), WindowsResumeFailure>,
    ) -> Result<Result<(), WindowsResumeFailure>, CreateError> {
        let proof = self.attempt.check_authority(self.deadline)?;
        let mut last_check = Ok(());
        // Runs after the terminal mutex, the last step that can wait. The
        // grant stores stay locked only until the latch has started.
        let admit = || {
            // Do not call the general dispatch gate under the final grant locks.
            let leave = authorize()?;
            match self.attempt.final_admission(Some(&proof), self.deadline) {
                Ok((held, _)) => Some((held, leave)),
                Err(error) => {
                    last_check = Err(error);
                    None
                }
            }
        };
        let result = resume_admitted(
            self.attempt.terminal.as_ref(),
            &self.attempt.latch,
            admit,
            native,
        );
        last_check?;
        result.ok_or(CreateError::Stopped)
    }
}

impl Drop for CreationCleanupGuard {
    fn drop(&mut self) {
        let unconfirmed = self.attempt.latch.creation_committed()
            && !self.attempt.resolved.load(Ordering::Acquire);
        if let Some((terminal, permit)) = &self.attempt.terminal {
            terminal.acknowledge_daemon_creation(*permit, unconfirmed);
        }
    }
}
