//! Coordinate the profile registry and custody around a launch.

use super::{AttestedLaunchError, BrowserLaunchOutcome, LaunchCleanupStage, PlatformLaunchError};
use crate::browser_launch_readiness::{FailedLaunchRollback, ProfileStartupIndeterminate};
use crate::profile::{
    AbortCause, AbortResult, DispatchCommitmentToken, InvocationToken, JournalReservationHandle,
    LaunchResult, OpenedContext, PrepareResult, PreparedOpen, PreparedProfileAttempt,
    ProfileDisposition, ProfileLifecycle, ProfileOutcome, ReleaseCause, ReleaseResult,
    StampedBindContext,
};
use crate::profile_custody::{
    HolderId, ProfileCustodyAcquisition, ProfileCustodyClaim, ProfileCustodyJournal,
    ProfileCustodyKey, ProfileCustodyLocks, ProfileCustodyRelease, SupervisorLivenessProbe,
};
use std::path::Path;

/// Keep registry attachment contention distinct from internal failures, even
/// when the new launch already holds the profile's exclusive custody lock.
pub fn map_profile_outcome(outcome: ProfileOutcome) -> BrowserLaunchOutcome {
    match outcome {
        ProfileOutcome::ProfileBusy { profile_uuid: _ } => {
            BrowserLaunchOutcome::RegistryProfileBusy
        }
        ProfileOutcome::ProfileGrantRequired { reason_code: _ } => {
            BrowserLaunchOutcome::ProfileGrantRequired
        }
        ProfileOutcome::NoSession { reason_code } => {
            BrowserLaunchOutcome::InternalFailure { reason_code }
        }
        ProfileOutcome::UntrustworthyRegistry { reason } => {
            BrowserLaunchOutcome::ProfileRegistryUntrustedRoot { reason }
        }
        ProfileOutcome::StorageUnavailable {
            reason_code,
            origin: _,
        } => BrowserLaunchOutcome::ProfileStorageUnavailable { reason_code },
        ProfileOutcome::InternalFailure { reason_code } => {
            BrowserLaunchOutcome::InternalFailure { reason_code }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldPreparedProfile {
    prepared: PreparedOpen,
    attempt: PreparedProfileAttempt,
    claim: ProfileCustodyClaim,
}

impl HeldPreparedProfile {
    pub fn holder_id(&self) -> &HolderId {
        self.claim.holder_id()
    }

    pub fn attempt(&self) -> &PreparedProfileAttempt {
        &self.attempt
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldOpenedProfile {
    opened: OpenedContext,
    attempt: PreparedProfileAttempt,
    claim: ProfileCustodyClaim,
}

impl HeldOpenedProfile {
    pub fn holder_id(&self) -> &HolderId {
        self.claim.holder_id()
    }

    pub fn opened(&self) -> &OpenedContext {
        &self.opened
    }

    pub fn profile_directory(&self) -> &Path {
        self.attempt.directory()
    }
}

pub struct ProfileBoundLaunch<'a, J, P>
where
    J: ProfileCustodyJournal,
    P: SupervisorLivenessProbe,
{
    lifecycle: &'a mut ProfileLifecycle,
    locks: &'a mut ProfileCustodyLocks<J, P>,
    launch_timeout_ms: Option<u64>,
}

impl<'a, J, P> ProfileBoundLaunch<'a, J, P>
where
    J: ProfileCustodyJournal,
    P: SupervisorLivenessProbe,
{
    pub fn new(
        lifecycle: &'a mut ProfileLifecycle,
        locks: &'a mut ProfileCustodyLocks<J, P>,
    ) -> Self {
        Self {
            lifecycle,
            locks,
            launch_timeout_ms: None,
        }
    }

    pub fn with_launch_timeout(mut self, timeout_ms: u64) -> Self {
        self.launch_timeout_ms = Some(timeout_ms);
        self
    }

    /// Acquire the logical profile before the existing prepare API performs any
    /// profile mutation. Failure after acquisition enters the same rollback path
    /// even when preparation itself did not finish.
    pub fn acquire_and_prepare(
        &mut self,
        key: ProfileCustodyKey,
        invocation: &InvocationToken,
        reservation: &JournalReservationHandle,
        context: &StampedBindContext,
    ) -> Result<HeldPreparedProfile, BrowserLaunchOutcome> {
        self.acquire_and_prepare_with(
            key,
            invocation,
            reservation,
            context,
            |_, locks, key, holder| locks.acquire(key, holder),
        )
    }

    pub(crate) fn acquire_and_prepare_with(
        &mut self,
        key: ProfileCustodyKey,
        invocation: &InvocationToken,
        reservation: &JournalReservationHandle,
        context: &StampedBindContext,
        acquire: impl FnOnce(
            &ProfileLifecycle,
            &mut ProfileCustodyLocks<J, P>,
            ProfileCustodyKey,
            HolderId,
        ) -> Result<
            ProfileCustodyAcquisition,
            crate::profile_custody::ProfileCustodyLockError,
        >,
    ) -> Result<HeldPreparedProfile, BrowserLaunchOutcome> {
        self.acquire_and_prepare_by(key, acquire, |lifecycle| {
            lifecycle.prepare_context_open(invocation, reservation, context)
        })
    }

    pub(crate) fn acquire_and_prepare_by(
        &mut self,
        key: ProfileCustodyKey,
        acquire: impl FnOnce(
            &ProfileLifecycle,
            &mut ProfileCustodyLocks<J, P>,
            ProfileCustodyKey,
            HolderId,
        ) -> Result<
            ProfileCustodyAcquisition,
            crate::profile_custody::ProfileCustodyLockError,
        >,
        prepare: impl FnOnce(&mut ProfileLifecycle) -> PrepareResult,
    ) -> Result<HeldPreparedProfile, BrowserLaunchOutcome> {
        let holder_id =
            self.locks
                .mint_holder()
                .map_err(|_| BrowserLaunchOutcome::InternalFailure {
                    reason_code: "custody_holder_mint",
                })?;
        let mut claim = match acquire(self.lifecycle, self.locks, key, holder_id) {
            Ok(ProfileCustodyAcquisition::Acquired(claim)) => claim,
            Ok(ProfileCustodyAcquisition::ProfileBusy { holder_id }) => {
                if let Some(detail) = crate::profile_custody::lease_refusal(holder_id.as_str()) {
                    return Err(BrowserLaunchOutcome::ResourceBusy { detail });
                }
                // Another supervisor's durable lock has no timing this process
                // can know without changing the disk format. Keep its legacy refusal.
                return Err(BrowserLaunchOutcome::ProfileBusy { holder_id });
            }
            Err(_) => {
                return Err(BrowserLaunchOutcome::InternalFailure {
                    reason_code: "custody_acquisition",
                })
            }
        };

        if let Some(timeout_ms) = self.launch_timeout_ms {
            crate::profile_custody::lease_deadline(
                claim.holder_id().as_str(),
                std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms),
            );
        }
        let prepared = match prepare(self.lifecycle) {
            PrepareResult::Prepared(prepared) => prepared,
            PrepareResult::Closed(outcome) => {
                let primary = map_profile_outcome(outcome);
                return match self.release_unprepared(&claim) {
                    Ok(()) => Err(primary),
                    Err(cleanup) => Err(cleanup),
                };
            }
        };
        let attempt = match self.lifecycle.prepared_profile_attempt(&prepared) {
            Ok(attempt) => attempt,
            Err(outcome) => {
                let primary = map_profile_outcome(outcome);
                return match self.rollback_prepared_parts(prepared, None, claim) {
                    Ok(()) => Err(primary),
                    Err(cleanup) => Err(cleanup),
                };
            }
        };
        if self
            .locks
            .bind_profile_directory(&mut claim, attempt.directory())
            .is_err()
        {
            return match self.rollback_prepared_parts(prepared, Some(attempt), claim) {
                Ok(()) => Err(BrowserLaunchOutcome::InternalFailure {
                    reason_code: "custody_profile_directory_bind",
                }),
                Err(cleanup) => Err(cleanup),
            };
        }
        Ok(HeldPreparedProfile {
            prepared,
            attempt,
            claim,
        })
    }

    pub fn launch_prepared(
        &mut self,
        held: HeldPreparedProfile,
        token: &DispatchCommitmentToken,
    ) -> Result<HeldOpenedProfile, BrowserLaunchOutcome> {
        self.launch_prepared_with(held, |lifecycle, prepared| {
            lifecycle.launch_prepared_context(prepared, token)
        })
    }

    #[cfg(all(windows, feature = "windows-browser-release"))]
    pub(crate) fn launch_windows_prepared(
        &mut self,
        held: HeldPreparedProfile,
        token: &DispatchCommitmentToken,
        attempt_id: &str,
    ) -> Result<HeldOpenedProfile, BrowserLaunchOutcome> {
        let Some(attachment) = crate::profile::windows_attachment::WindowsAttachment::new(
            held.holder_id().as_str(),
            attempt_id,
            held.claim.supervisor(),
        ) else {
            self.rollback_prepared(held)?;
            return Err(BrowserLaunchOutcome::InternalFailure {
                reason_code: "custody_acquisition",
            });
        };
        self.launch_prepared_with(held, |lifecycle, prepared| {
            lifecycle.launch_windows_context(prepared, token, attachment)
        })
    }

    fn launch_prepared_with(
        &mut self,
        held: HeldPreparedProfile,
        launch: impl FnOnce(&mut ProfileLifecycle, PreparedOpen) -> LaunchResult,
    ) -> Result<HeldOpenedProfile, BrowserLaunchOutcome> {
        if self.locks.verify_exact_holder(&held.claim).is_err() {
            return Err(BrowserLaunchOutcome::CleanupFailure {
                stage: LaunchCleanupStage::CustodyRelease,
            });
        }
        match launch(self.lifecycle, held.prepared.clone()) {
            LaunchResult::Opened(opened) => Ok(HeldOpenedProfile {
                opened,
                attempt: held.attempt,
                claim: held.claim,
            }),
            LaunchResult::Closed(outcome) => {
                let primary = map_profile_outcome(outcome);
                match self.rollback_prepared(held) {
                    Ok(()) => Err(primary),
                    Err(cleanup) => Err(cleanup),
                }
            }
        }
    }

    pub fn into_opened_rollback(self, held: HeldOpenedProfile) -> OpenedProfileRollback<'a, J, P> {
        OpenedProfileRollback {
            lifecycle: self.lifecycle,
            locks: self.locks,
            held: Some(held),
            cleanup_failure: None,
        }
    }

    /// Roll back a failure that happened before the profile API transferred the
    /// prepared handle into an opened context.
    pub fn rollback_prepared(
        &mut self,
        held: HeldPreparedProfile,
    ) -> Result<(), BrowserLaunchOutcome> {
        self.rollback_prepared_parts(held.prepared, Some(held.attempt), held.claim)
    }

    /// Roll back a failure after profile launch but before a ready session owns
    /// the profile. Callers invoke this only after any child has been reaped.
    pub fn rollback_opened(&mut self, held: HeldOpenedProfile) -> Result<(), BrowserLaunchOutcome> {
        self.locks.verify_exact_holder(&held.claim).map_err(|_| {
            BrowserLaunchOutcome::CleanupFailure {
                stage: LaunchCleanupStage::CustodyRelease,
            }
        })?;
        self.locks
            .record_rollback_terminalization(&held.claim)
            .map_err(|_| BrowserLaunchOutcome::CleanupFailure {
                stage: LaunchCleanupStage::RecordTerminalization,
            })?;
        let rollback = self
            .lifecycle
            .terminalize_opened_rollback(&held.opened, ReleaseCause::SessionEnd)
            .map_err(|_| BrowserLaunchOutcome::CleanupFailure {
                stage: LaunchCleanupStage::RecordTerminalization,
            })?;
        self.finish_rollback(&held.claim, &held.attempt, |lifecycle| {
            matches!(
                lifecycle.complete_opened_rollback(rollback, &held.attempt),
                ReleaseResult::Released
            )
        })
    }

    fn rollback_prepared_parts(
        &mut self,
        prepared: PreparedOpen,
        attempt: Option<PreparedProfileAttempt>,
        claim: ProfileCustodyClaim,
    ) -> Result<(), BrowserLaunchOutcome> {
        self.locks.verify_exact_holder(&claim).map_err(|_| {
            BrowserLaunchOutcome::CleanupFailure {
                stage: LaunchCleanupStage::CustodyRelease,
            }
        })?;
        self.locks
            .record_rollback_terminalization(&claim)
            .map_err(|_| BrowserLaunchOutcome::CleanupFailure {
                stage: LaunchCleanupStage::RecordTerminalization,
            })?;
        let rollback = self
            .lifecycle
            .terminalize_prepared_rollback(&prepared, AbortCause::Teardown)
            .map_err(|_| BrowserLaunchOutcome::CleanupFailure {
                stage: LaunchCleanupStage::RecordTerminalization,
            })?;
        let attempt = attempt.ok_or(BrowserLaunchOutcome::CleanupFailure {
            stage: LaunchCleanupStage::RecordTerminalization,
        })?;
        self.finish_rollback(&claim, &attempt, |lifecycle| {
            matches!(
                lifecycle.complete_prepared_rollback(rollback, &attempt),
                AbortResult::Aborted(_)
            )
        })
    }

    fn release_unprepared(
        &mut self,
        claim: &ProfileCustodyClaim,
    ) -> Result<(), BrowserLaunchOutcome> {
        self.locks
            .record_rollback_terminalization(claim)
            .map_err(|_| BrowserLaunchOutcome::CleanupFailure {
                stage: LaunchCleanupStage::RecordTerminalization,
            })?;
        self.release_rollback_holder(claim)
    }

    fn finish_rollback(
        &mut self,
        claim: &ProfileCustodyClaim,
        attempt: &PreparedProfileAttempt,
        complete: impl FnOnce(&mut ProfileLifecycle) -> bool,
    ) -> Result<(), BrowserLaunchOutcome> {
        if claim.profile_directory() != Some(attempt.directory()) {
            return Err(BrowserLaunchOutcome::CleanupFailure {
                stage: LaunchCleanupStage::CustodyRelease,
            });
        }
        if attempt.disposition() == ProfileDisposition::Disposable {
            self.locks.record_disposable_delete(claim).map_err(|_| {
                BrowserLaunchOutcome::CleanupFailure {
                    stage: LaunchCleanupStage::DisposableDelete,
                }
            })?;
        }
        #[cfg(not(windows))]
        self.release_rollback_holder(claim)?;
        if !complete(self.lifecycle) {
            return Err(BrowserLaunchOutcome::CleanupFailure {
                stage: cleanup_stage_after_profile_completion(attempt),
            });
        }
        #[cfg(windows)]
        self.release_rollback_holder(claim)?;
        Ok(())
    }

    fn release_rollback_holder(
        &mut self,
        claim: &ProfileCustodyClaim,
    ) -> Result<(), BrowserLaunchOutcome> {
        match self.locks.release_exact(claim) {
            Ok(ProfileCustodyRelease::Released) => Ok(()),
            _ => Err(BrowserLaunchOutcome::CleanupFailure {
                stage: LaunchCleanupStage::CustodyRelease,
            }),
        }
    }
}

/// Readiness invokes this adapter only after it has confirmed the child is gone
/// and reaped. The held profile is consumed once, so a second callback cannot
/// repeat terminalization, release, or deletion.
pub struct OpenedProfileRollback<'a, J, P>
where
    J: ProfileCustodyJournal,
    P: SupervisorLivenessProbe,
{
    lifecycle: &'a mut ProfileLifecycle,
    locks: &'a mut ProfileCustodyLocks<J, P>,
    held: Option<HeldOpenedProfile>,
    cleanup_failure: Option<BrowserLaunchOutcome>,
}

impl<J, P> OpenedProfileRollback<'_, J, P>
where
    J: ProfileCustodyJournal,
    P: SupervisorLivenessProbe,
{
    pub fn cleanup_failure(&self) -> Option<&BrowserLaunchOutcome> {
        self.cleanup_failure.as_ref()
    }

    pub fn rollback_now(&mut self) -> Result<(), BrowserLaunchOutcome> {
        let held = self
            .held
            .take()
            .ok_or(BrowserLaunchOutcome::InternalFailure {
                reason_code: "opened_rollback_already_consumed",
            })?;
        match ProfileBoundLaunch::new(self.lifecycle, self.locks).rollback_opened(held) {
            Ok(()) => Ok(()),
            Err(outcome) => {
                self.cleanup_failure = Some(outcome.clone());
                Err(outcome)
            }
        }
    }
}

impl<J, P> FailedLaunchRollback for OpenedProfileRollback<'_, J, P>
where
    J: ProfileCustodyJournal,
    P: SupervisorLivenessProbe,
{
    fn rollback(
        &mut self,
        _failure: &ProfileStartupIndeterminate,
    ) -> Result<(), PlatformLaunchError> {
        self.rollback_now()
            .map_err(|_| PlatformLaunchError::ProcessControl)
    }

    fn rollback_attested(
        &mut self,
        _failure: &AttestedLaunchError,
    ) -> Result<(), PlatformLaunchError> {
        self.rollback_now()
            .map_err(|_| PlatformLaunchError::ProcessControl)
    }
}

fn cleanup_stage_after_profile_completion(attempt: &PreparedProfileAttempt) -> LaunchCleanupStage {
    if attempt.disposition() == ProfileDisposition::Disposable {
        LaunchCleanupStage::DisposableDelete
    } else {
        LaunchCleanupStage::RecordTerminalization
    }
}
