//! Admission for a launch that this module makes itself, when the CortexKit
//! service doesn't offer to create the process.

use super::{resume_admitted, LaunchPermit};
use crate::{grant_enforcement::LaunchGrantWitness, CancelHandle, TerminalArbiter};
use cerebellum_computer::app_state::{source::WindowsResumeFailure, LaunchLatch};
use std::sync::Arc;
use std::time::Instant;

pub(crate) struct InJobLaunch {
    terminal: Option<(Arc<TerminalArbiter>, LaunchPermit)>,
    cancel: CancelHandle,
    grants: LaunchGrantWitness,
    latch: Arc<LaunchLatch>,
    deadline: Instant,
    /// Runs after the full grant check and before the final one, so a test can
    /// change a grant in exactly that window.
    #[cfg(test)]
    pub(super) before_final_admission: Option<Box<dyn Fn() + Send + Sync>>,
}

impl InJobLaunch {
    /// `None` when the calling task has no grant that allows a launch. Call
    /// it on that task: a blocking worker can't see which grants it selected.
    pub(crate) fn capture(
        terminal: Option<Arc<TerminalArbiter>>,
        cancel: CancelHandle,
        latch: Arc<LaunchLatch>,
        deadline: Instant,
    ) -> Option<Self> {
        let grants = LaunchGrantWitness::capture()?;
        let terminal = terminal.map(|terminal| {
            let permit = terminal.prepare_windows_launch();
            (terminal, permit)
        });
        Some(Self {
            terminal,
            cancel,
            grants,
            latch,
            deadline,
            #[cfg(test)]
            before_final_admission: None,
        })
    }

    #[cfg(windows)]
    pub(crate) fn terminal(&self) -> Option<&(Arc<TerminalArbiter>, LaunchPermit)> {
        self.terminal.as_ref()
    }

    fn live(&self) -> bool {
        !self.cancel.is_cancelled() && Instant::now() < self.deadline
    }

    pub(crate) fn begin_creation(&self) -> bool {
        self.live()
            && self
                .terminal
                .as_ref()
                .is_none_or(|(terminal, permit)| terminal.begin_windows_creation(*permit))
    }

    pub(crate) fn resume(
        &self,
        native: impl FnOnce() -> Result<(), WindowsResumeFailure>,
    ) -> Option<Result<(), WindowsResumeFailure>> {
        // The full check can read the grant files, so it runs with no lock
        // held. `admit` catches a grant that changes after it, and keeps every
        // grant from changing until the latch has started.
        let Some(proof) = self.live().then(|| self.grants.prove()).flatten() else {
            self.latch.stop();
            return None;
        };
        let admit = || {
            #[cfg(test)]
            if let Some(hook) = &self.before_final_admission {
                hook();
            }
            let held = self.grants.admit(&proof).filter(|_| self.live());
            if held.is_none() {
                self.latch.stop();
            }
            held
        };
        resume_admitted(self.terminal.as_ref(), &self.latch, admit, native)
    }
}
