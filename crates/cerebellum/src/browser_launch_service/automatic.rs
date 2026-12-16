//! Own the Automatic deadline from discovery through the DevTools pipe handshake.

use super::{map_readiness_error, PlatformReleasedChild, ProductionLaunchJournal, SharedRollback};
use crate::browser_choice::{
    resolution::{ResolutionBudget, ResolutionFailure, ResolutionWorkers},
    BrowserProduct,
};
#[cfg(all(test, target_os = "macos"))]
use crate::browser_crash_reports::test_support::ScriptedQuery;
use crate::browser_launch::{
    commit_barred_observing_intent, AttestedLaunchError, AttestedLaunchRequest,
    BarredLaunchProcess, BarredProcessLauncher, BrowserProcessGeneration, ExecutableIdentityChain,
    LaunchJournalPort, PlatformLaunchError, ReleasedAttestedBrowser, VerifiedExecutableIdentity,
};
use crate::browser_launch_readiness::{
    complete_pipe_handshake_until, AttestedReadinessError, FailedLaunchRollback, HandshakeClock,
    LaunchReadinessError, ReadinessCleanupStage, ReadyAttestedBrowser, UnixCdpPipe,
};
use crate::browser_session::{BrowserSessionTerminalOutcome, CleanupStage};
use crate::BrowserConfig;
use serde_json::{json, Value};
use std::cell::Cell;
use std::os::fd::RawFd;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

mod native;

#[cfg(test)]
mod tests;

const CANCELLATION_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Clone, Copy)]
pub(super) enum Refusal {
    Cancelled,
    NotInstalled,
    Unverified,
    LateMismatch,
}

impl Refusal {
    pub(super) fn as_json(self) -> Value {
        match self {
            Self::Cancelled => json!({"outcome": "launch_cancelled"}),
            Self::NotInstalled => json!({"outcome": "executable_missing"}),
            Self::Unverified => {
                json!({"outcome": "identity_unverifiable", "reason_code": "executable_probe_failed"})
            }
            Self::LateMismatch => {
                json!({"outcome": "identity_unverifiable", "reason_code": "final_image_mismatch_undisclosed"})
            }
        }
    }
}

impl From<ResolutionFailure> for Refusal {
    fn from(error: ResolutionFailure) -> Self {
        match error {
            ResolutionFailure::NotInstalled => Self::NotInstalled,
            ResolutionFailure::Unverified | ResolutionFailure::Expired => Self::Unverified,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ChildFds {
    pub(super) command: RawFd,
    pub(super) response: RawFd,
}

/// A held executable that can verify the exact child it starts. An install
/// proof alone cannot use the configured path or its wrapper walk to launch.
pub(super) trait VerifiedLauncher: Send {
    fn path(&self) -> &Path;
    fn identity(&self) -> &VerifiedExecutableIdentity;
    fn verify_install(&self, budget: ResolutionBudget) -> Result<(), ()>;
    /// Return `TerminationOrReapFailed` if creation failed and the child
    /// cannot be proved gone. The caller must then keep custody intact.
    fn spawn_barred(
        &self,
        request: &AttestedLaunchRequest,
        fds: ChildFds,
        budget: ResolutionBudget,
    ) -> Result<Box<dyn VerifiedChild + '_>, AttestedLaunchError>;
}

pub(super) trait VerifiedChild {
    fn generation(&self) -> BrowserProcessGeneration;
    fn verify_first_image(&self, budget: ResolutionBudget) -> Result<ExecutableIdentityChain, ()>;
    fn terminate_and_reap(self: Box<Self>) -> Result<(), PlatformLaunchError>;
    fn release(self: Box<Self>) -> Result<PlatformReleasedChild, PlatformLaunchError>;
}

#[cfg(test)]
type TestResolver = dyn Fn(BrowserProduct, ResolutionBudget) -> Result<Box<dyn VerifiedLauncher>, ResolutionFailure>
    + Send
    + Sync;

#[cfg(test)]
#[derive(Clone, Default)]
pub(crate) struct Hooks {
    resolve: Option<std::sync::Arc<TestResolver>>,
    now: Option<std::sync::Arc<dyn Fn() -> Instant + Send + Sync>>,
    before_creation: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    acquired: Option<std::sync::Arc<TestProfileObserver>>,
    #[cfg(target_os = "macos")]
    backup_query: Option<std::sync::Arc<ScriptedQuery>>,
    #[cfg(target_os = "macos")]
    before_backup_query: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    pub(crate) journal: Option<cerebellum_core::journal::InMemoryJournalStorage>,
}

#[cfg(test)]
type TestProfileObserver = dyn Fn(bool, &Path, &Path, &str) + Send + Sync;

pub(super) struct Attempt<'a> {
    deadline: Instant,
    cancelled: &'a dyn Fn() -> bool,
    #[cfg(test)]
    hooks: Option<&'a Hooks>,
}

impl<'a> Attempt<'a> {
    pub(super) fn new(
        config: &BrowserConfig,
        cancelled: &'a dyn Fn() -> bool,
        #[cfg(test)] hooks: Option<&'a Hooks>,
    ) -> Self {
        let duration = Duration::from_millis(
            config
                .launch_handshake_deadline_ms
                .min(crate::budgets::BROWSER_LAUNCH_MS),
        );
        let now = Instant::now();
        #[cfg(test)]
        let now = hooks
            .and_then(|hooks| hooks.now.as_ref())
            .map_or(now, |clock| clock());
        Self {
            deadline: now + duration,
            cancelled,
            #[cfg(test)]
            hooks,
        }
    }

    fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(clock) = self.hooks.and_then(|hooks| hooks.now.as_ref()) {
            return clock();
        }
        Instant::now()
    }

    fn budget(&self) -> ResolutionBudget {
        ResolutionBudget::until(self.deadline)
    }

    fn remaining(&self) -> Result<Duration, Refusal> {
        if (self.cancelled)() {
            return Err(Refusal::Cancelled);
        }
        self.budget()
            .remaining_at(self.now(), Duration::MAX)
            .ok_or(Refusal::Unverified)
    }

    pub(super) fn check(&self) -> Result<(), Value> {
        self.remaining().map(drop).map_err(Refusal::as_json)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn crash_reports(&self) -> Result<super::CrashReportDirectory, Value> {
        use crate::browser_crash_reports::{
            BackupExclusionQuery, CrashReportDirectory, CrashReportRefusal, Tmutil,
            EXCLUSION_CHECK_DEADLINE,
        };

        let query: &dyn BackupExclusionQuery = &Tmutil;
        #[cfg(test)]
        let query = self
            .hooks
            .and_then(|hooks| hooks.backup_query.as_deref())
            .map_or(query, |scripted| scripted);

        #[cfg(test)]
        if let Some(before_query) = self
            .hooks
            .and_then(|hooks| hooks.before_backup_query.as_ref())
        {
            before_query();
        }
        self.check()?;
        let directory = CrashReportDirectory::create_bounded(
            query,
            EXCLUSION_CHECK_DEADLINE,
            Some(self.deadline),
        );
        // Expiry or cancellation while the tool was running has the same
        // launch outcome as at the other pre-spawn checks, even on an error.
        self.check()?;
        directory.map_err(CrashReportRefusal::launch_refusal)
    }

    pub(super) fn resolve(
        &self,
        product: BrowserProduct,
    ) -> Result<Box<dyn VerifiedLauncher>, Value> {
        self.check()?;
        let (reply, result) = mpsc::channel();
        #[cfg(test)]
        let fake = self.hooks.and_then(|hooks| hooks.resolve.clone());
        let started = ResolutionWorkers::shared().start(
            product,
            self.budget(),
            move |product, budget| {
                #[cfg(test)]
                if let Some(resolve) = fake {
                    return resolve(product, budget);
                }
                native::resolve(product, budget)
            },
            move |outcome| {
                let _ = reply.send(outcome);
            },
        );
        self.check()?;
        started.map_err(|error| Refusal::from(error).as_json())?;
        loop {
            let remaining = self.remaining().map_err(Refusal::as_json)?;
            match result.recv_timeout(remaining.min(CANCELLATION_INTERVAL)) {
                Ok(result) => {
                    self.check()?;
                    return result.map_err(|error| Refusal::from(error).as_json());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.check()?;
                    return Err(Refusal::Unverified.as_json());
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn acquired(
        &self,
        freshly_created: bool,
        root: &Path,
        profile: &Path,
        holder: &str,
    ) {
        if let Some(acquired) = self.hooks.and_then(|hooks| hooks.acquired.as_ref()) {
            acquired(freshly_created, root, profile, holder);
        }
    }

    fn verify_install(&self, executable: &dyn VerifiedLauncher) -> Result<(), Refusal> {
        let verified = executable.verify_install(self.budget());
        self.remaining()?;
        verified.map_err(|()| Refusal::LateMismatch)
    }

    fn before_creation(&self, executable: &dyn VerifiedLauncher) -> Result<(), Refusal> {
        self.remaining()?;
        self.verify_install(executable)?;
        #[cfg(test)]
        if let Some(gate) = self.hooks.and_then(|hooks| hooks.before_creation.as_ref()) {
            gate();
        }
        self.remaining().map(drop)
    }
}

pub(super) trait LaunchRollback: FailedLaunchRollback {
    fn after_reap(&mut self) -> Result<(), CleanupStage>;
}

impl LaunchRollback for SharedRollback {
    fn after_reap(&mut self) -> Result<(), CleanupStage> {
        SharedRollback::after_reap(self)
    }
}

impl Attempt<'_> {
    pub(super) fn start(
        &self,
        executable: &dyn VerifiedLauncher,
        journal: &mut ProductionLaunchJournal,
        request: &AttestedLaunchRequest,
        fds: ChildFds,
        pipe: UnixCdpPipe,
        rollback: &mut impl LaunchRollback,
    ) -> Result<ReadyAttestedBrowser<PlatformReleasedChild, UnixCdpPipe>, Value> {
        let refusal = Cell::new(None);
        let spawn_failure = Cell::new(None);
        let mut launcher = GuardedLauncher {
            executable,
            fds,
            attempt: self,
            refusal: &refusal,
            spawn_failure: &spawn_failure,
        };
        let mut intent = None;
        let (child, attestation) =
            match commit_barred_observing_intent(journal, &mut launcher, request, |handle| {
                intent = Some(*handle)
            }) {
                Ok(committed) => committed,
                Err(error) => {
                    let error = spawn_failure.take().unwrap_or(error);
                    if matches!(error, AttestedLaunchError::TerminationOrReapFailed) {
                        return Err(reap_failure());
                    }
                    let primary = refusal
                        .get()
                        .map_or_else(|| map_attestation_failure(error), Refusal::as_json);
                    if let Err(stage) = rollback.after_reap() {
                        return Err(json!({"outcome": "cleanup_failure", "stage": stage.as_str()}));
                    }
                    if intent.is_some_and(|handle| !journal.settle_unreleased_attempt(handle)) {
                        return Err(journal_failure());
                    }
                    return Err(primary);
                }
            };

        // Keep the child barred through journal work and the final check of
        // the selected install. No resolver runs again after preflight.
        let pre_release = self
            .remaining()
            .and_then(|_| self.verify_install(executable));
        if let Err(refusal) = pre_release {
            child.terminate_and_reap().map_err(|_| reap_failure())?;
            return Err(settle_cancelled_or_unreleased(
                journal, request, rollback, refusal,
            ));
        }
        let process = child.release().map_err(|_| reap_failure())?;
        let released = ReleasedAttestedBrowser {
            observed_executable_identity_chain: attestation.executable_identity_chain.clone(),
            attestation,
            process,
            released_at: self.now(),
        };

        match complete_pipe_handshake_until(
            released,
            pipe,
            self.deadline,
            &mut AttemptClock(self),
            rollback,
            self.cancelled,
        ) {
            Ok(ready) => Ok(ready),
            Err(LaunchReadinessError::Cancelled) => Err(settle_cancelled_or_unreleased(
                journal,
                request,
                rollback,
                Refusal::Cancelled,
            )),
            Err(error) => {
                if let LaunchReadinessError::ProfileStartupIndeterminate(failure) = &error {
                    if journal
                        .finalize_startup_failure(&request.launch_attempt_id, failure)
                        .is_err()
                    {
                        return Err(map_readiness_error(AttestedReadinessError::Readiness(
                            LaunchReadinessError::CleanupFailed {
                                primary: Some(failure.clone()),
                                stage: ReadinessCleanupStage::JournalFinalization,
                            },
                        )));
                    }
                }
                Err(map_readiness_error(AttestedReadinessError::Readiness(
                    error,
                )))
            }
        }
    }
}

fn map_attestation_failure(error: AttestedLaunchError) -> Value {
    match error {
        AttestedLaunchError::ImageAttestationFailed { .. }
        | AttestedLaunchError::ExecutableIdentityMismatch { .. } => Refusal::LateMismatch.as_json(),
        error => map_readiness_error(AttestedReadinessError::AttestedLaunch(error)),
    }
}

fn reap_failure() -> Value {
    json!({"outcome": "cleanup_failure", "stage": "reap"})
}

fn journal_failure() -> Value {
    json!({"outcome": "cleanup_failure", "stage": "record_terminalization"})
}

fn settle_cancelled_or_unreleased(
    journal: &mut ProductionLaunchJournal,
    request: &AttestedLaunchRequest,
    rollback: &mut impl LaunchRollback,
    refusal: Refusal,
) -> Value {
    if let Err(stage) = rollback.after_reap() {
        return json!({"outcome": "cleanup_failure", "stage": stage.as_str()});
    }
    if journal
        .finalize_session(
            &request.launch_attempt_id,
            BrowserSessionTerminalOutcome::StartupIndeterminate,
        )
        .is_err()
    {
        return journal_failure();
    }
    refusal.as_json()
}

struct AttemptClock<'a>(&'a Attempt<'a>);

impl HandshakeClock for AttemptClock<'_> {
    fn now(&mut self) -> Instant {
        self.0.now()
    }

    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration)
    }
}

struct GuardedLauncher<'a> {
    executable: &'a dyn VerifiedLauncher,
    fds: ChildFds,
    attempt: &'a Attempt<'a>,
    refusal: &'a Cell<Option<Refusal>>,
    spawn_failure: &'a Cell<Option<AttestedLaunchError>>,
}

impl<'a> BarredProcessLauncher for GuardedLauncher<'a> {
    type Process = GuardedChild<'a>;

    fn spawn_barred(
        &mut self,
        request: &AttestedLaunchRequest,
    ) -> Result<Self::Process, PlatformLaunchError> {
        // The journal has recorded intent before calling this method.
        if let Err(refusal) = self.attempt.before_creation(self.executable) {
            self.refusal.set(Some(refusal));
            return Err(PlatformLaunchError::Spawn);
        }
        let child = self
            .executable
            .spawn_barred(request, self.fds, self.attempt.budget())
            .map_err(|error| {
                if let Err(refusal) = self.attempt.remaining() {
                    self.refusal.set(Some(refusal));
                }
                self.spawn_failure.set(Some(error));
                PlatformLaunchError::Spawn
            })?;
        Ok(GuardedChild {
            child,
            attempt: self.attempt,
            refusal: self.refusal,
        })
    }
}

struct GuardedChild<'a> {
    child: Box<dyn VerifiedChild + 'a>,
    attempt: &'a Attempt<'a>,
    refusal: &'a Cell<Option<Refusal>>,
}

impl BarredLaunchProcess for GuardedChild<'_> {
    type Released = PlatformReleasedChild;

    fn generation(&self) -> BrowserProcessGeneration {
        self.child.generation()
    }

    fn executed_image_identity(&self) -> Result<ExecutableIdentityChain, PlatformLaunchError> {
        let verified = self.attempt.remaining().and_then(|_| {
            let verified = self.child.verify_first_image(self.attempt.budget());
            self.attempt.remaining()?;
            verified.map_err(|()| Refusal::LateMismatch)
        });
        verified.map_err(|refusal| {
            self.refusal.set(Some(refusal));
            // Use the attestation failure arm, which requires a successful
            // reap before reporting a refusal for the image.
            PlatformLaunchError::ImageIdentity
        })
    }

    fn terminate_and_reap(self) -> Result<(), PlatformLaunchError> {
        self.child.terminate_and_reap()
    }

    fn release(self) -> Result<Self::Released, PlatformLaunchError> {
        self.child.release()
    }
}
