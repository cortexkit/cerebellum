//! Binding and cleanup for a child delivered by the daemon, not created in our job.

use super::source::{OpenAppError, WindowsLaunchGate, WindowsResumeFailure};
use super::suspended_launch::{terminate_and_wait, ExitCleanup, EXIT_WAIT_MS};
use std::io;

pub(crate) struct BindingReadings {
    pub(crate) pid: u32,
    pub(crate) creation_time: u64,
    pub(crate) thread_pid: u32,
    pub(crate) process_inheritable: bool,
    pub(crate) thread_inheritable: bool,
}

pub(crate) trait Child: ExitCleanup {
    type Process: ExitCleanup;

    fn reply_identity(&self) -> (u32, u64);
    fn binding_readings(&self) -> io::Result<BindingReadings>;
    fn retain_process(&self) -> io::Result<Self::Process>;
    fn resume(&self) -> Result<(), WindowsResumeFailure>;
}

#[derive(Clone, Copy)]
pub(crate) enum SettlementOutcome {
    Resumed,
    Terminated,
}

pub(crate) trait Settlement<A> {
    type Frame;

    fn prepare(&self, app: &A, outcome: SettlementOutcome) -> Option<Self::Frame>;
    fn send(self, frame: Self::Frame);
}

enum ReapReference<A: Child> {
    Process(A::Process),
    App(A),
}

/// A bound process reference. Reaping can only retry termination and wait;
/// it cannot send a daemon settlement or change the launch outcome.
pub(crate) struct DaemonReap<A: Child>(ReapReference<A>);

impl<A: Child> ExitCleanup for DaemonReap<A> {
    fn terminate(&self) -> io::Result<()> {
        match &self.0 {
            ReapReference::Process(process) => process.terminate(),
            ReapReference::App(app) => app.terminate(),
        }
    }

    fn wait_for_exit(&mut self, timeout_ms: u32) -> io::Result<bool> {
        match &mut self.0 {
            ReapReference::Process(process) => process.wait_for_exit(timeout_ms),
            ReapReference::App(app) => app.wait_for_exit(timeout_ms),
        }
    }
}

pub(crate) trait Reap<A: Child> {
    fn retain(self, child: DaemonReap<A>);
}

struct Prepared<F> {
    resumed: F,
    terminated: F,
}

/// Once the thread may run, dropping the SDK owner must only close handles.
/// On successful resume, this guard sends the prepared daemon settlement once,
/// even if the resume callback unwinds.
struct Runnable<A, S: Settlement<A>> {
    _app: A,
    settlement: Option<S>,
    prepared: Option<Prepared<S::Frame>>,
    resumed: bool,
}

impl<A, S: Settlement<A>> Drop for Runnable<A, S> {
    fn drop(&mut self) {
        if self.resumed {
            if let (Some(settlement), Some(prepared)) =
                (self.settlement.take(), self.prepared.take())
            {
                settlement.send(prepared.resumed);
            }
        }
    }
}

/// Owns the sole cleanup callback from receipt through binding and refusal.
/// Before binding, dropping the guard only closes the process and thread
/// handles delivered by the SDK.
pub(crate) struct Guard<A, S, C, R>
where
    A: Child,
    S: Settlement<A>,
    C: FnOnce(bool),
    R: Reap<A>,
{
    app: Option<A>,
    settlement: Option<S>,
    cleanup: Option<C>,
    reap: Option<R>,
    bound: bool,
    prepared: Option<Prepared<S::Frame>>,
    // None until the clone is attempted. If it fails, reaping keeps the app
    // and its original process handle instead of a duplicate.
    retained: Option<Result<A::Process, ()>>,
}

impl<A, S, C, R> Guard<A, S, C, R>
where
    A: Child,
    S: Settlement<A>,
    C: FnOnce(bool),
    R: Reap<A>,
{
    pub(crate) fn new(app: A, settlement: S, cleanup: C, reap: R) -> Self {
        Self {
            app: Some(app),
            settlement: Some(settlement),
            cleanup: Some(cleanup),
            reap: Some(reap),
            bound: false,
            prepared: None,
            retained: None,
        }
    }

    pub(crate) fn bind(mut self) -> Result<Self, OpenAppError> {
        let app = self.app.as_ref().expect("received SDK owner");
        let (pid, creation_time) = app.reply_identity();
        let facts = app.binding_readings().map_err(|_| OpenAppError::Failed)?;
        if facts.pid != pid
            || facts.creation_time != creation_time
            || facts.thread_pid != pid
            || facts.process_inheritable
            || facts.thread_inheritable
        {
            return Err(OpenAppError::Failed);
        }

        // The binding proof is the only transition to destructive cleanup.
        // Neither payload is usable if the other could not be prepared.
        self.bound = true;
        let settlement = self.settlement.as_ref().expect("reserved settlement");
        let resumed = settlement.prepare(app, SettlementOutcome::Resumed);
        let terminated = settlement.prepare(app, SettlementOutcome::Terminated);
        let (Some(resumed), Some(terminated)) = (resumed, terminated) else {
            return Err(OpenAppError::Failed);
        };
        self.prepared = Some(Prepared {
            resumed,
            terminated,
        });
        self.retained = Some(Err(()));
        let process = app.retain_process().map_err(|_| OpenAppError::Failed)?;
        self.retained = Some(Ok(process));
        Ok(self)
    }

    pub(crate) fn process(&self) -> Option<&A::Process> {
        self.retained
            .as_ref()
            .and_then(|result| result.as_ref().ok())
    }

    pub(crate) fn resume(
        mut self,
        gate: &dyn WindowsLaunchGate,
    ) -> Result<A::Process, OpenAppError> {
        let result = gate.resume(&mut || {
            let result = self.app.as_ref().expect("bound SDK owner").resume();
            if result != Err(WindowsResumeFailure::NotResumed) {
                // Move out of the destructive guard before publishing evidence
                // or returning to the gate. The moves cannot call user code.
                let runnable = self.app.take().map(|app| Runnable {
                    _app: app,
                    settlement: self.settlement.take(),
                    prepared: self.prepared.take(),
                    resumed: result.is_ok(),
                });
                gate.note_possible_resume();
                // Drop also sends during unwind, without waiting for any reply.
                drop(runnable);
            }
            result
        });
        match result {
            Some(Ok(())) => self
                .retained
                .take()
                .and_then(Result::ok)
                .ok_or(OpenAppError::ResumeOutcomeUnknown),
            Some(Err(WindowsResumeFailure::AlreadyRunnable)) => {
                Err(OpenAppError::ResumeOutcomeUnknown)
            }
            Some(Err(WindowsResumeFailure::NotResumed)) => Err(OpenAppError::ResumeFailed),
            None => Err(gate.resume_refusal()),
        }
    }
}

impl<A, S, C, R> Drop for Guard<A, S, C, R>
where
    A: Child,
    S: Settlement<A>,
    C: FnOnce(bool),
    R: Reap<A>,
{
    fn drop(&mut self) {
        let Some(mut app) = self.app.take() else {
            return;
        };
        let settlement = self.settlement.take().expect("reserved settlement");
        let exit_confirmed = self.bound && terminate_and_wait(&mut app, EXIT_WAIT_MS);
        if exit_confirmed {
            if let Some(Prepared {
                resumed,
                terminated,
            }) = self.prepared.take()
            {
                drop(resumed);
                settlement.send(terminated);
            } else {
                drop(settlement);
            }
            drop(app);
        } else {
            // Return the reserved space for a settlement message on the
            // daemon connection before handing off to the reap queue.
            drop(settlement);
            drop(self.prepared.take());
            if self.bound {
                let process = self
                    .retained
                    .take()
                    .unwrap_or_else(|| app.retain_process().map_err(|_| ()));
                let reference = match process {
                    Ok(process) => {
                        drop(app);
                        ReapReference::Process(process)
                    }
                    Err(()) => ReapReference::App(app),
                };
                self.reap
                    .take()
                    .expect("reserved reap slot")
                    .retain(DaemonReap(reference));
            } else {
                drop(app);
            }
        }
        self.cleanup.take().expect("owned cleanup callback")(exit_confirmed);
    }
}

#[cfg(test)]
mod tests;
