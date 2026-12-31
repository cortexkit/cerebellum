//! Own the Automatic deadline from discovery through the DevTools pipe handshake.

use super::{map_readiness_error, PlatformReleasedChild, ProductionLaunchJournal, SharedRollback};
pub(super) use crate::browser_choice::attempt::Refusal;
use crate::browser_choice::{
    attempt::LaunchAttempt,
    resolution::{ResolutionBudget, ResolutionFailure, ResolutionWorkers},
    BrowserProduct,
};
use crate::browser_config::BrowserConfig;
#[cfg(all(any(test, browser_fixtures), target_os = "macos"))]
use crate::browser_crash_reports::test_support::ScriptedQuery;
use crate::browser_launch::diagnostics::Stage;
use crate::browser_launch::{
    commit_barred_observing_intent, AttestedLaunchError, AttestedLaunchRequest,
    BarredLaunchProcess, BarredProcessLauncher, BrowserProcessGeneration, ExecutableIdentityChain,
    LaunchJournalPort, PlatformLaunchError, ReleasedAttestedBrowser, VerifiedExecutableIdentity,
};
use crate::browser_launch_readiness::{
    complete_pipe_handshake_until, AttestedReadinessError, FailedLaunchRollback,
    LaunchReadinessError, ReadinessCleanupStage, ReadyAttestedBrowser, UnixCdpPipe,
};
use crate::browser_session::{BrowserSessionTerminalOutcome, CleanupStage};
use serde_json::{json, Value};
use std::cell::Cell;
use std::os::fd::RawFd;
use std::path::Path;
#[cfg(any(test, browser_fixtures))]
use std::time::Instant;

#[cfg(any(test, browser_fixtures))]
pub(crate) mod fixtures;
mod native;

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

#[cfg(any(test, browser_fixtures))]
type TestResolver = dyn Fn(BrowserProduct, ResolutionBudget) -> Result<Box<dyn VerifiedLauncher>, ResolutionFailure>
    + Send
    + Sync;

#[cfg(any(test, browser_fixtures))]
#[derive(Clone, Default)]
pub struct Hooks {
    resolve: Option<std::sync::Arc<TestResolver>>,
    now: Option<std::sync::Arc<dyn Fn() -> Instant + Send + Sync>>,
    before_creation: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    acquired: Option<std::sync::Arc<TestProfileObserver>>,
    #[cfg(target_os = "macos")]
    backup_query: Option<std::sync::Arc<ScriptedQuery>>,
    #[cfg(target_os = "macos")]
    before_backup_query: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    #[cfg(target_os = "linux")]
    screen: Option<Option<super::BrowserScreen>>,
    pub(crate) journal: Option<cerebellum_core::journal::InMemoryJournalStorage>,
}

#[cfg(any(test, browser_fixtures))]
impl Hooks {
    pub(super) fn substitutes_launcher(&self) -> bool {
        self.resolve.is_some()
    }

    pub fn report_absence_before_profile_setup() -> Self {
        Self {
            // If a reader actually starts, it must differ from the refusal
            // of a start that never got a place in the worker pool.
            resolve: Some(std::sync::Arc::new(|_, _| {
                Err(ResolutionFailure::NotInstalled)
            })),
            acquired: Some(std::sync::Arc::new(|_, _, _, _| {
                panic!("a launch without an executable must not acquire a profile")
            })),
            journal: Some(cerebellum_core::journal::InMemoryJournalStorage::new()),
            ..Self::default()
        }
    }
}

#[cfg(any(test, browser_fixtures))]
type TestProfileObserver = dyn Fn(bool, &Path, &Path, &str) + Send + Sync;

pub(super) struct Attempt<'a> {
    policy: LaunchAttempt<'a>,
    #[cfg(any(test, browser_fixtures))]
    hooks: Option<&'a Hooks>,
}

impl<'a> Attempt<'a> {
    pub(super) fn new(
        config: &BrowserConfig,
        cancelled: &'a dyn Fn() -> bool,
        #[cfg(any(test, browser_fixtures))] hooks: Option<&'a Hooks>,
    ) -> Self {
        Self {
            policy: LaunchAttempt::new(
                config,
                cancelled,
                #[cfg(any(test, browser_fixtures))]
                hooks.and_then(|hooks| hooks.now.as_deref()),
            ),
            #[cfg(any(test, browser_fixtures))]
            hooks,
        }
    }

    pub(super) fn check(&self) -> Result<(), Value> {
        self.policy.check().map_err(Refusal::as_json)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn crash_reports(&self) -> Result<super::CrashReportDirectory, Value> {
        use crate::browser_crash_reports::{
            BackupExclusionQuery, CrashReportDirectory, CrashReportRefusal, Tmutil,
            EXCLUSION_CHECK_DEADLINE,
        };

        let query: &dyn BackupExclusionQuery = &Tmutil;
        #[cfg(any(test, browser_fixtures))]
        let query = self
            .hooks
            .and_then(|hooks| hooks.backup_query.as_deref())
            .map_or(query, |scripted| scripted);

        #[cfg(any(test, browser_fixtures))]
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
            Some(self.policy.deadline()),
        );
        // Expiry or cancellation while the tool was running has the same
        // launch outcome as at the other pre-spawn checks, even on an error.
        self.check()?;
        directory.map_err(CrashReportRefusal::launch_refusal)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn screen(&self) -> Option<super::BrowserScreen> {
        #[cfg(any(test, browser_fixtures))]
        if let Some(screen) = self.hooks.and_then(|hooks| hooks.screen.clone()) {
            return screen;
        }
        super::BrowserScreen::read(Some(self.policy.deadline()))
    }

    pub(super) fn resolve(
        &self,
        product: BrowserProduct,
    ) -> Result<Box<dyn VerifiedLauncher>, Value> {
        #[cfg(any(test, browser_fixtures))]
        let fake = self.hooks.and_then(|hooks| hooks.resolve.clone());
        self.policy
            .resolve(move |budget| {
                #[cfg(any(test, browser_fixtures))]
                if let Some(resolve) = fake {
                    return resolve(product, budget);
                }
                native::resolve(product, budget)
            })
            .map_err(Refusal::as_json)
    }

    #[cfg(any(test, browser_fixtures))]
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
        let verified = executable.verify_install(self.policy.budget());
        self.policy.check()?;
        verified.map_err(|()| Refusal::LateMismatch)
    }

    fn before_creation(&self, executable: &dyn VerifiedLauncher) -> Result<(), (Stage, Refusal)> {
        self.policy
            .check()
            .map_err(|why| (Stage::BEFORE_SPAWN, why))?;
        self.verify_install(executable)
            .map_err(|why| (Stage::VERIFY_INSTALL, why))?;
        #[cfg(any(test, browser_fixtures))]
        if let Some(gate) = self.hooks.and_then(|hooks| hooks.before_creation.as_ref()) {
            gate();
        }
        self.policy
            .check()
            .map_err(|why| (Stage::BEFORE_SPAWN, why))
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
                        return Err(Stage::REAP.refusal(reap_failure()));
                    }
                    let (stage, primary) = match refusal.get() {
                        Some((stage, refusal)) => (stage, refusal.as_json()),
                        None => (Stage::from(&error), map_attestation_failure(error)),
                    };
                    if let Err(cleanup) = rollback.after_reap() {
                        return Err(stage.refusal(
                            json!({"outcome": "cleanup_failure", "stage": cleanup.as_str()}),
                        ));
                    }
                    if intent.is_some_and(|handle| !journal.settle_unreleased_attempt(handle)) {
                        return Err(stage.refusal(journal_failure()));
                    }
                    return Err(stage.refusal(primary));
                }
            };

        // Keep the child barred through journal work and the final check of
        // the selected install. No resolver runs again after preflight.
        let pre_release = self
            .policy
            .check()
            .map_err(|why| (Stage::BEFORE_RELEASE, why))
            .and_then(|_| {
                self.verify_install(executable)
                    .map_err(|why| (Stage::VERIFY_INSTALL, why))
            });
        if let Err((stage, refusal)) = pre_release {
            child
                .terminate_and_reap()
                .map_err(|_| Stage::REAP.refusal(reap_failure()))?;
            return Err(settle_cancelled_or_unreleased(
                journal, request, rollback, stage, refusal,
            ));
        }
        let process = child
            .release()
            .map_err(|_| Stage::RELEASE.refusal(reap_failure()))?;
        let released = ReleasedAttestedBrowser {
            observed_executable_identity_chain: attestation.executable_identity_chain.clone(),
            attestation,
            process,
            released_at: self.policy.now(),
        };

        match complete_pipe_handshake_until(
            released,
            pipe,
            self.policy.deadline(),
            &mut self.policy.handshake_clock(),
            rollback,
            &|| self.policy.cancelled(),
        ) {
            Ok(ready) => Ok(ready),
            Err(LaunchReadinessError::Cancelled) => Err(settle_cancelled_or_unreleased(
                journal,
                request,
                rollback,
                Stage::HANDSHAKE_CANCELLED,
                Refusal::Cancelled,
            )),
            Err(error) => {
                let stage = Stage::from(&error);
                if let LaunchReadinessError::ProfileStartupIndeterminate(failure) = &error {
                    if journal
                        .finalize_startup_failure(&request.launch_attempt_id, failure)
                        .is_err()
                    {
                        return Err(stage.refusal(map_readiness_error(
                            AttestedReadinessError::Readiness(
                                LaunchReadinessError::CleanupFailed {
                                    primary: Some(failure.clone()),
                                    stage: ReadinessCleanupStage::JournalFinalization,
                                },
                            ),
                        )));
                    }
                }
                Err(
                    stage.refusal(map_readiness_error(AttestedReadinessError::Readiness(
                        error,
                    ))),
                )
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
    failure_stage: Stage,
    refusal: Refusal,
) -> Value {
    if let Err(stage) = rollback.after_reap() {
        return failure_stage
            .refusal(json!({"outcome": "cleanup_failure", "stage": stage.as_str()}));
    }
    if journal
        .finalize_session(
            &request.launch_attempt_id,
            BrowserSessionTerminalOutcome::StartupIndeterminate,
        )
        .is_err()
    {
        return failure_stage.refusal(journal_failure());
    }
    failure_stage.refusal(refusal.as_json())
}

struct GuardedLauncher<'a> {
    executable: &'a dyn VerifiedLauncher,
    fds: ChildFds,
    attempt: &'a Attempt<'a>,
    refusal: &'a Cell<Option<(Stage, Refusal)>>,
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
            .spawn_barred(request, self.fds, self.attempt.policy.budget())
            .map_err(|error| {
                if let Err(refusal) = self.attempt.policy.check() {
                    self.refusal.set(Some((Stage::SPAWN, refusal)));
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
    refusal: &'a Cell<Option<(Stage, Refusal)>>,
}

impl BarredLaunchProcess for GuardedChild<'_> {
    type Released = PlatformReleasedChild;

    fn generation(&self) -> BrowserProcessGeneration {
        self.child.generation()
    }

    fn executed_image_identity(&self) -> Result<ExecutableIdentityChain, PlatformLaunchError> {
        let verified = self.attempt.policy.check().and_then(|_| {
            let verified = self.child.verify_first_image(self.attempt.policy.budget());
            self.attempt.policy.check()?;
            verified.map_err(|()| Refusal::LateMismatch)
        });
        verified.map_err(|refusal| {
            self.refusal.set(Some((Stage::VERIFY_IMAGE, refusal)));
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
