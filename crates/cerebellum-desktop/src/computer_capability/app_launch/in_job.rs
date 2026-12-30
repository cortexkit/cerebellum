//! Admission for a launch that this module makes itself, when the CortexKit
//! service doesn't offer to create the process.

use super::{creation::CreateError, resume_admitted, LaunchPermit};
use crate::computer_capability::call::DesktopCall;
use cerebellum_computer::app_state::{source::WindowsResumeFailure, LaunchLatch};
use cerebellum_permissions::{cancel_handle::CancelHandle, grant_enforcement::LaunchGrantWitness};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

pub struct InJobLaunch {
    terminal: Option<(Arc<dyn DesktopCall>, LaunchPermit)>,
    cancel: CancelHandle,
    grants: LaunchGrantWitness,
    latch: Arc<LaunchLatch>,
    deadline: Instant,
    refusal: OnceLock<CreateError>,
    /// Runs after the full grant check and before the final one, so a test can
    /// change a grant in exactly that window.
    #[cfg(any(test, desktop_fixtures))]
    pub(super) before_final_admission: Option<Box<dyn Fn() + Send + Sync>>,
}

impl InJobLaunch {
    /// `None` when the calling task has no grant that allows a launch. Call
    /// it on that task: a blocking worker can't see which grants it selected.
    pub fn capture(
        terminal: Option<Arc<dyn DesktopCall>>,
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
            refusal: OnceLock::new(),
            #[cfg(any(test, desktop_fixtures))]
            before_final_admission: None,
        })
    }

    #[cfg(windows)]
    pub(crate) fn terminal(&self) -> Option<&(Arc<dyn DesktopCall>, LaunchPermit)> {
        self.terminal.as_ref()
    }

    fn live(&self) -> bool {
        !self.cancel.is_cancelled() && Instant::now() < self.deadline
    }

    /// Why the launch was refused, once `begin_creation` or `resume` has
    /// refused it.
    pub(crate) fn refusal(&self) -> CreateError {
        self.refusal.get().copied().unwrap_or(CreateError::Stopped)
    }

    /// Record a refusal. A stop or an expired deadline explains any check that
    /// failed along with it, so those come before `error`.
    fn refuse(&self, error: CreateError) {
        let _ = self.refusal.set(if self.cancel.is_cancelled() {
            CreateError::Stopped
        } else if Instant::now() >= self.deadline {
            CreateError::TimedOut
        } else {
            error
        });
    }

    pub(crate) fn begin_creation(&self) -> bool {
        let begun = self.live()
            && self
                .terminal
                .as_ref()
                .is_none_or(|(terminal, permit)| terminal.begin_windows_creation(*permit));
        if !begun {
            self.refuse(CreateError::Stopped);
        }
        begun
    }

    #[cfg(any(test, desktop_fixtures))]
    pub fn resume(
        &self,
        native: impl FnOnce() -> Result<(), WindowsResumeFailure>,
    ) -> Option<Result<(), WindowsResumeFailure>> {
        self.resume_with(|| Some(()), |()| native())
    }

    pub fn resume_with<Leave>(
        &self,
        authorize: impl FnOnce() -> Option<Leave>,
        native: impl FnOnce(Leave) -> Result<(), WindowsResumeFailure>,
    ) -> Option<Result<(), WindowsResumeFailure>> {
        // The full check can read the grant files, so it runs with no lock
        // held. `admit` catches a grant that changes after it, and keeps every
        // grant from changing until the latch has started.
        let proof = if self.live() {
            self.grants.prove().map_err(CreateError::from)
        } else {
            Err(CreateError::Stopped)
        };
        let proof = match proof {
            Ok(proof) => proof,
            Err(error) => {
                self.latch.stop();
                self.refuse(error);
                return None;
            }
        };
        let admit = || {
            #[cfg(any(test, desktop_fixtures))]
            if let Some(hook) = &self.before_final_admission {
                hook();
            }
            // The call's gate can read the stores. Ask it before locking them
            // for the generation proof and latch transition below.
            let admitted = authorize().and_then(|leave| {
                let held = self.grants.admit(&proof).filter(|_| self.live())?;
                Some((held, leave))
            });
            if admitted.is_none() {
                self.latch.stop();
            }
            admitted
        };
        let resumed = resume_admitted(self.terminal.as_ref(), &self.latch, admit, native);
        if resumed.is_none() {
            self.refuse(CreateError::Stopped);
        }
        resumed
    }
}

#[cfg(any(test, desktop_fixtures))]
pub(crate) mod fixtures {
    use super::*;

    pub fn before_in_job_admission(
        launch: &mut InJobLaunch,
        checkpoint: Box<dyn Fn() + Send + Sync>,
    ) {
        launch.before_final_admission = Some(checkpoint);
    }

    pub trait InJobLaunchFixture {
        fn begin_creation(&self) -> bool;
        fn refusal(&self) -> CreateError;
    }

    impl InJobLaunchFixture for InJobLaunch {
        fn begin_creation(&self) -> bool {
            self.begin_creation()
        }
        fn refusal(&self) -> CreateError {
            self.refusal()
        }
    }
}
