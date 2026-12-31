//! Compose verified launch, pinned profile custody and the live session owner.

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    sync::Arc,
};

use cerebellum_core::identity::{AcceptedBindFacts, ControlOperationRefusal, SessionKind};
use cerebellum_windows::identity::checked_path_forms;
use serde_json::{json, Value};

use crate::{
    browser_choice::attempt::Refusal,
    browser_launch::{
        windows_recovery::live_journal::SessionCommitment, AttestedLaunchError,
        BrowserLaunchOutcome, HeldOpenedProfile, LaunchCleanupStage, LaunchProfile,
        LaunchProfileIdentity, LaunchRouteIdentity, PlatformLaunchError, ProfileBoundLaunch,
    },
    browser_launch_readiness::{
        AttestedReadinessError, FailedLaunchRollback, HandshakeProcess, LaunchReadinessError,
        ProfileStartupIndeterminate, ReadyAttestedBrowser, SystemHandshakeClock,
    },
    browser_launch_shared::{map_readiness_error, stamped_context},
    browser_session::{
        internal_failure_reply, BrowserSessionTerminalOutcome, CleanupStage, LaunchedBrowser,
        SessionCleanup, SessionCleanupOutcome,
    },
    profile::{
        DispatchCommitmentToken, InvocationToken, JournalReservationHandle, ProfileDisposition,
        ProfileLifecycle, ProfileRegistry, StampedBindContext,
    },
    profile_custody::{
        current_supervisor_generation, with_lease_holder, HolderId, ProfileCustodyAcquisition,
        ProfileCustodyKey, ProfileCustodyLockError, SupervisorGeneration,
    },
    windows_launch::{
        discovery::DiscoveryError, launcher::ProfileLaunchInput, recovery::CustodyLocks,
        teardown::Released,
    },
};

pub(super) struct ProfileScope<'a> {
    pub lifecycle: ProfileLifecycle,
    pub key: ProfileCustodyKey,
    pub context: &'a StampedBindContext,
    pub capture_id: Option<&'a str>,
    pub automatic: Option<&'a AutomaticAttempt<'a>>,
}

use super::{
    writer::{Journal, LaunchState},
    AutomaticAttempt, LaunchImage, ProductionLaunchService,
};

impl ProductionLaunchService {
    pub(super) fn launch_coordinated(
        &self,
        state: &Arc<LaunchState>,
        journal: &mut Journal,
        image: LaunchImage<'_>,
        accepted: &AcceptedBindFacts,
    ) -> Result<LaunchedBrowser, Value> {
        let attempt = new_attempt_id()?;
        let profile = self.take_profile(state, journal, accepted, &attempt, image.automatic)?;
        let (ready, cleanup) =
            self.launch_held(state, journal, image, accepted, &attempt, profile)?;
        Ok(Self::live_session(ready, Box::new(cleanup)))
    }

    pub(super) fn launch_held(
        &self,
        state: &Arc<LaunchState>,
        journal: &mut Journal,
        image: LaunchImage<'_>,
        accepted: &AcceptedBindFacts,
        attempt: &str,
        mut profile: ProfileCleanup,
    ) -> Result<
        (
            ReadyAttestedBrowser<Released, crate::cdp::WindowsCdpPipe>,
            LiveCleanup,
        ),
        Value,
    > {
        #[cfg(any(test, browser_fixtures))]
        crate::windows_launch::launch_trace::mark("custody acquired");
        let holder = profile.holder.clone();
        if guard_profile(profile.directory()).is_err() {
            let refusal = BrowserLaunchOutcome::ProfileStorageUnavailable {
                reason_code: "profile_opened_directory_unavailable",
            };
            return Err(self.rollback_before_ready(state, profile, refusal.as_json()));
        }
        let prepared = profile
            .launch_input(accepted, attempt)
            .and_then(|input| self.prepare_barred(image.executable, input));
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return Err(self.rollback_before_ready(state, profile, error.refusal())),
        };
        let refusal = Cell::new(None);
        let result = match image.automatic {
            Some(attempt) => prepared.launch_automatic(journal, attempt, &mut profile, &refusal),
            None => {
                self.launch_prepared(prepared, journal, &mut SystemHandshakeClock, &mut profile)
            }
        };
        let ready = match result {
            Ok(ready) => ready,
            Err(error) => {
                use crate::browser_launch::diagnostics::Stage;
                let stage = if refusal.get().is_some()
                    && matches!(
                        error,
                        AttestedReadinessError::AttestedLaunch(AttestedLaunchError::SpawnFailed)
                    ) {
                    Stage::BEFORE_SPAWN
                } else {
                    Stage::from(&error)
                };
                let cancelled = matches!(
                    error,
                    AttestedReadinessError::Readiness(LaunchReadinessError::Cancelled)
                );
                if cancelled && profile.rollback_failure.is_none() {
                    // The child is gone; the launcher must still release the profile reservation.
                    let _ = profile.rollback_once();
                }
                let rollback_failure = profile.rollback_failure;
                // A failed drain never calls rollback. Keep the profile pin
                // and exact holder until this supervisor ends and recovery
                // can evaluate the durable evidence.
                if profile.held.is_some() || profile.rollback_failure.is_some() {
                    state.retain_scratch();
                    self.pending_profiles
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .push(profile);
                } else if cancelled || matches!(error, AttestedReadinessError::AttestedLaunch(_)) {
                    journal
                        .finish_windows_failed_launch(&holder, attempt)
                        .map_err(|_| {
                            stage.refusal(if image.automatic.is_some() {
                                json!({"outcome": "cleanup_failure", "stage": "record_terminalization"})
                            } else {
                                internal_failure_reply("journal_finalization")
                            })
                        })?;
                }
                return Err(stage.refusal(if cancelled {
                    rollback_failure.map_or_else(
                        || Refusal::Cancelled.as_json(),
                        |stage| json!({"outcome": "cleanup_failure", "stage": stage.as_str()}),
                    )
                } else if image.automatic.is_some() {
                    automatic_launch_refusal(error, refusal.get())
                } else {
                    map_readiness_error(error)
                }));
            }
        };
        let Some(commitment) =
            journal.windows_session_commitment(&ready.attestation.generation.intent)
        else {
            return Err(if ready.process.terminate_and_reap().is_ok() {
                self.rollback_before_ready(
                    state,
                    profile,
                    internal_failure_reply("journal_finalization"),
                )
            } else {
                state.retain_scratch();
                self.pending_profiles
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(profile);
                json!({"outcome": "cleanup_failure", "stage": "reap"})
            });
        };
        #[cfg(any(test, browser_fixtures))]
        crate::windows_launch::launch_trace::mark("ready");
        Ok((
            ready,
            LiveCleanup {
                profile,
                state: Arc::clone(state),
                commitment,
                outcome: None,
                result: None,
                #[cfg(any(test, browser_fixtures))]
                trace: crate::windows_launch::launch_trace::current_trace(),
            },
        ))
    }

    pub(super) fn rollback_before_ready(
        &self,
        state: &LaunchState,
        mut profile: ProfileCleanup,
        refusal: Value,
    ) -> Value {
        let refusal = profile.rollback_or(refusal);
        if profile.rollback_failure.is_some() {
            state.retain_scratch();
            self.pending_profiles
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(profile);
        }
        refusal
    }

    /// Exercise the same profile acquisition and rollback without starting an image.
    #[doc(hidden)]
    pub fn take_and_return_profile_custody(
        &self,
        accepted: &AcceptedBindFacts,
        _browser_session_id: &str,
    ) -> Result<PathBuf, Value> {
        let state = self
            .startup
            .as_ref()
            .map_err(|_| internal_failure_reply("startup_recovery"))?;
        let attempt = new_attempt_id()?;
        state
            .with_journal(|journal| {
                let mut profile = self.take_profile(state, journal, accepted, &attempt, None)?;
                let path = profile.directory.clone();
                profile
                    .rollback_once()
                    .map_err(|_| internal_failure_reply("custody_release"))?;
                Ok(path)
            })
            .map_err(|_| internal_failure_reply("launch_journal"))?
    }

    fn take_profile(
        &self,
        state: &LaunchState,
        journal: &Journal,
        accepted: &AcceptedBindFacts,
        attempt: &str,
        automatic: Option<&AutomaticAttempt<'_>>,
    ) -> Result<ProfileCleanup, Value> {
        check_automatic(automatic)?;
        let no_profile = || json!({"outcome": "no_profile", "profile_disposition": "none"});
        if accepted.agent_project_id_attested
            && !accepted.acts_as_agent
            && accepted.identity.session_kind == SessionKind::Primary
        {
            return Err(no_profile());
        }
        if accepted.identity.agent_project_id.is_empty() {
            let refusal = ControlOperationRefusal::AgentProjectIdUnattested;
            return Err(
                json!({"outcome": "authorization_denied", "reason": refusal.reason_code(), "remedy": accepted.control_refusal_remedy(refusal)}),
            );
        }
        let context =
            stamped_context(accepted).map_err(|_| json!({"outcome": "authorization_denied"}))?;
        let key = match context.profile_disposition() {
            ProfileDisposition::Durable => {
                let project = context.agent_project_id();
                // The writer lock spans this read and custody acquisition. A
                // released holder can still have an unsettled launch record.
                if journal
                    .windows_has_unsettled_durable_profile(project)
                    .map_err(|_| internal_failure_reply("launch_journal"))?
                {
                    return Err(BrowserLaunchOutcome::RegistryProfileBusy.as_json());
                }
                ProfileCustodyKey::durable(project)
            }
            ProfileDisposition::Disposable => ProfileCustodyKey::disposable_route(
                context.agent_project_id(),
                context.conversation_key(),
                attempt,
            ),
            ProfileDisposition::None => return Err(no_profile()),
        };
        let lifecycle = state
            .lifecycle()
            .map_err(|_| internal_failure_reply("profile_registry"))?;
        self.take_bound_profile(
            state,
            journal,
            accepted,
            attempt,
            ProfileScope {
                lifecycle,
                key,
                context: &context,
                capture_id: None,
                automatic,
            },
        )
    }

    pub(super) fn take_bound_profile(
        &self,
        state: &LaunchState,
        journal: &Journal,
        accepted: &AcceptedBindFacts,
        attempt: &str,
        scope: ProfileScope<'_>,
    ) -> Result<ProfileCleanup, Value> {
        let ProfileScope {
            mut lifecycle,
            key,
            context,
            capture_id,
            automatic,
        } = scope;
        let mut locks = CustodyLocks::open_filesystem(lifecycle.registry().root().canonical_path())
            .map_err(
                |_| json!({"outcome": "custody_locks_unavailable", "stage": "custody_locks"}),
            )?;
        let supervisor = current_supervisor_generation()
            .map_err(|_| internal_failure_reply("custody_acquisition"))?;
        let invocation = InvocationToken::from_trusted_invocation(format!("invocation-{attempt}"));
        let reservation = JournalReservationHandle::from_recorded_reservation(
            &invocation,
            format!("reservation-{attempt}"),
        );
        let commitment = DispatchCommitmentToken::from_durable_commitment(
            &invocation,
            &reservation,
            format!("commitment-{attempt}"),
        );
        let mut binding = ProfileBoundLaunch::new(&mut lifecycle, &mut locks)
            .with_launch_timeout(self.config.launch_handshake_deadline_ms);
        let holder = accepted
            .flow_id
            .as_ref()
            .map_or_else(cortexkit_resource_busy::Holder::head, |id| {
                cortexkit_resource_busy::Holder::flow(id.clone())
            });
        check_automatic(automatic)?;
        let prepared = with_lease_holder(holder, || {
            binding.acquire_and_prepare_by(
                key,
                |lifecycle, locks, key, holder| {
                    locks.acquire_windows_recovering(
                        key,
                        holder,
                        |directory, old, supervisor, still_gone| {
                            capture_id.is_none()
                                && died_before_intent(
                                    journal,
                                    lifecycle.registry(),
                                    directory,
                                    old,
                                    supervisor,
                                    still_gone,
                                )
                        },
                    )
                },
                |lifecycle| match capture_id {
                    Some(id) => {
                        lifecycle.prepare_windows_capture(&invocation, &reservation, context, id)
                    }
                    None => lifecycle.prepare_context_open(&invocation, &reservation, context),
                },
            )
        })
        .map_err(|outcome| retain_on_cleanup_failure(state, outcome))?;
        let opened = binding
            .launch_windows_prepared(prepared, &commitment, attempt)
            .map_err(|outcome| retain_on_cleanup_failure(state, outcome))?;
        let Some(uuid) = lifecycle
            .current_open(context.conversation_key())
            .profile_uuid
        else {
            ProfileBoundLaunch::new(&mut lifecycle, &mut locks)
                .rollback_opened(opened)
                .map_err(|outcome| retain_on_cleanup_failure(state, outcome))?;
            return Err(internal_failure_reply("profile_uuid_lookup"));
        };
        Ok(ProfileCleanup {
            directory: opened.profile_directory().to_owned(),
            holder: opened.holder_id().as_str().to_owned(),
            supervisor,
            uuid,
            lifecycle,
            locks,
            held: Some(opened),
            rollback_failure: None,
            capture: capture_id.is_some(),
        })
    }
}

/// Whether the dead holder `old` of a profile started no browser: the journal has
/// no intent of it, and what it may have attached to the profile's record is
/// exactly its own and is released now.
fn died_before_intent(
    journal: &Journal,
    registry: &ProfileRegistry,
    directory: Option<&Path>,
    old: &HolderId,
    supervisor: SupervisorGeneration,
    still_gone: &dyn Fn() -> bool,
) -> bool {
    let before_intent = |attempt: Option<&str>| journal.windows_pre_intent(old.as_str(), attempt);
    before_intent(None)
        && directory.is_none_or(|directory| {
            registry
                .recover_windows_attachment(
                    directory,
                    old.as_str(),
                    supervisor,
                    |attempt| before_intent(Some(attempt)),
                    still_gone,
                )
                .is_ok()
        })
}

/// Take the profile of a Fonso that no longer exists from a holder that died
/// after it attached its browser to the record and before it wrote its intent.
/// A launch takes a profile with the same proof, but this Fonso never launches
/// again. No launch service is needed, only the journal beside the profiles.
pub(crate) fn take_from_holder_without_intent(
    registry: &ProfileRegistry,
    locks: &mut CustodyLocks,
    project: &str,
    holder: HolderId,
) -> Result<ProfileCustodyAcquisition, ProfileCustodyLockError> {
    super::writer::with_journal_beside(registry.root().canonical_path(), |journal| {
        let settled = journal
            .windows_has_unsettled_durable_profile(project)
            .is_ok_and(|unsettled| !unsettled);
        locks.acquire_windows_recovering(
            ProfileCustodyKey::durable(project),
            holder,
            |directory, old, supervisor, still_gone| {
                settled
                    && directory.is_some()
                    && died_before_intent(journal, registry, directory, old, supervisor, still_gone)
            },
        )
    })
    .unwrap_or(Err(ProfileCustodyLockError::SupervisorLivenessUnavailable))
}

fn retain_on_cleanup_failure(state: &LaunchState, outcome: BrowserLaunchOutcome) -> Value {
    if matches!(outcome, BrowserLaunchOutcome::CleanupFailure { .. }) {
        state.retain_scratch();
    }
    outcome.as_json()
}

pub(super) fn new_attempt_id() -> Result<String, Value> {
    use std::fmt::Write;
    let mut entropy = [0_u8; 16];
    getrandom::getrandom(&mut entropy)
        .map_err(|_| internal_failure_reply("custody_holder_mint"))?;
    let mut id = "windows-launch-".to_string();
    for byte in entropy {
        let _ = write!(id, "{byte:02x}");
    }
    Ok(id)
}

/// Before every Windows launch, refuse a profile that a same-user program has
/// seeded with links, then turn off password saving in it. Both run while the
/// profile is held and before the launch is prepared.
fn guard_profile(profile: &std::path::Path) -> Result<(), super::profile_guard::ProfileGuardError> {
    super::profile_guard::check_profile_reparse_points(profile)?;
    super::profile_guard::disable_password_saving(profile)
}

pub(super) fn discovery_refusal(error: DiscoveryError) -> Value {
    match error {
        DiscoveryError::ExplicitMissing { path } => {
            json!({"outcome": "executable_missing", "expected_path": path})
        }
        DiscoveryError::Exhausted { .. } => json!({"outcome": "executable_missing"}),
        _ => json!({"outcome": "identity_unverifiable"}),
    }
}

pub(super) fn check_automatic(automatic: Option<&AutomaticAttempt<'_>>) -> Result<(), Value> {
    automatic.map_or(Ok(()), |attempt| {
        attempt.policy.check().map_err(Refusal::as_json)
    })
}

fn automatic_launch_refusal(error: AttestedReadinessError, refusal: Option<Refusal>) -> Value {
    match error {
        AttestedReadinessError::AttestedLaunch(AttestedLaunchError::SpawnFailed) => {
            refusal.map_or_else(|| map_readiness_error(error), Refusal::as_json)
        }
        AttestedReadinessError::AttestedLaunch(
            AttestedLaunchError::ImageAttestationFailed { .. }
            | AttestedLaunchError::ExecutableIdentityMismatch { .. }
            | AttestedLaunchError::PlatformRefused {
                error: PlatformLaunchError::GenerationUnreadable,
            },
        ) => refusal.unwrap_or(Refusal::LateMismatch).as_json(),
        _ => map_readiness_error(error),
    }
}

pub(super) struct ProfileCleanup {
    directory: PathBuf,
    holder: String,
    supervisor: crate::profile_custody::SupervisorGeneration,
    uuid: String,
    lifecycle: ProfileLifecycle,
    locks: CustodyLocks,
    held: Option<HeldOpenedProfile>,
    rollback_failure: Option<CleanupStage>,
    capture: bool,
}

impl ProfileCleanup {
    pub(super) fn directory(&self) -> &std::path::Path {
        &self.directory
    }

    fn launch_input(
        &self,
        accepted: &AcceptedBindFacts,
        attempt: &str,
    ) -> Result<ProfileLaunchInput, PlatformLaunchError> {
        let path = checked_path_forms(self.directory.as_os_str())
            .map_err(|_| PlatformLaunchError::Spawn)?;
        Ok(ProfileLaunchInput {
            route: LaunchRouteIdentity {
                principal: accepted
                    .principal
                    .as_ref()
                    .map(|principal| format!("{principal:?}"))
                    .unwrap_or_default(),
                conversation_key: accepted.identity.conversation_key.clone(),
                agent_project_id: accepted.identity.agent_project_id.clone(),
                session_kind: accepted.identity.session_kind,
            },
            profile: LaunchProfileIdentity {
                profile_uuid: self.uuid.clone(),
                canonical_profile_path: Vec::new(),
                disposition: if self.capture {
                    LaunchProfile::Capture
                } else {
                    LaunchProfile::Registry(accepted.identity.profile_disposition)
                },
            },
            canonical_directory: self.directory.clone(),
            profile_directory: PathBuf::from(path.spawn()),
            attempt_id: attempt.to_owned(),
            holder_id: self.holder.clone(),
            supervisor: self.supervisor,
        })
    }

    fn rollback_or(&mut self, refusal: Value) -> Value {
        self.rollback_once().map_or_else(
            |stage| json!({"outcome": "cleanup_failure", "stage": stage.as_str()}),
            |()| refusal,
        )
    }

    fn rollback_once(&mut self) -> Result<(), CleanupStage> {
        if let Some(stage) = self.rollback_failure {
            return Err(stage);
        }
        let Some(held) = self.held.take() else {
            return Ok(());
        };
        let result = ProfileBoundLaunch::new(&mut self.lifecycle, &mut self.locks)
            .rollback_opened(held)
            .map_err(|outcome| match outcome {
                BrowserLaunchOutcome::CleanupFailure {
                    stage: LaunchCleanupStage::DisposableDelete,
                } => CleanupStage::DisposableDelete,
                BrowserLaunchOutcome::CleanupFailure {
                    stage: LaunchCleanupStage::RecordTerminalization,
                } => CleanupStage::RecordTerminalization,
                _ => CleanupStage::CustodyRelease,
            });
        self.rollback_failure = result.err();
        result
    }
}

impl FailedLaunchRollback for ProfileCleanup {
    fn rollback(&mut self, _: &ProfileStartupIndeterminate) -> Result<(), PlatformLaunchError> {
        self.rollback_once()
            .map_err(|_| PlatformLaunchError::ProcessControl)
    }

    fn rollback_attested(&mut self, _: &AttestedLaunchError) -> Result<(), PlatformLaunchError> {
        self.rollback_once()
            .map_err(|_| PlatformLaunchError::ProcessControl)
    }
}

pub(super) struct LiveCleanup {
    profile: ProfileCleanup,
    state: Arc<LaunchState>,
    commitment: SessionCommitment,
    outcome: Option<BrowserSessionTerminalOutcome>,
    result: Option<Result<SessionCleanupOutcome, CleanupStage>>,
    #[cfg(any(test, browser_fixtures))]
    trace: Option<Arc<crate::windows_launch::launch_trace::LaunchTrace>>,
}

pub(crate) fn reap_unpublished(mut browser: crate::browser_session::UnestablishedBrowser) -> Value {
    // No connection owner started. Prove the job drained before touching the
    // registry; if accounting fails, leave the durable claim for recovery.
    if browser.process.wait_until_reaped().is_err() {
        return json!({"outcome":"cleanup_failure", "stage":"reap"});
    }
    browser
        .cleanup
        .set_terminal_outcome(BrowserSessionTerminalOutcome::ConnectorFailure);
    match browser.cleanup.after_reap() {
        Ok(_) => json!({"outcome":"internal_failure"}),
        Err(stage) => json!({"outcome":"cleanup_failure", "stage":stage.as_str()}),
    }
}

impl SessionCleanup for LiveCleanup {
    fn custody_holder_id(&self) -> Option<&str> {
        Some(&self.profile.holder)
    }

    fn set_terminal_outcome(&mut self, outcome: BrowserSessionTerminalOutcome) {
        self.outcome = Some(outcome);
    }

    fn after_reap(&mut self) -> Result<SessionCleanupOutcome, CleanupStage> {
        if let Some(result) = self.result {
            return result;
        }
        let outcome = self.outcome.ok_or(CleanupStage::RecordTerminalization)?;
        let result = self
            .state
            .with_journal(|journal| {
                self.profile.rollback_once()?;
                journal
                    .finish_windows_session(&self.commitment, outcome)
                    .map_err(|_| CleanupStage::RecordTerminalization)?;
                #[cfg(any(test, browser_fixtures))]
                if let Some(trace) = &self.trace {
                    trace
                        .events
                        .lock()
                        .unwrap()
                        .push("custody and journal settled");
                }
                Ok(SessionCleanupOutcome::Complete)
            })
            .map_err(|_| CleanupStage::RecordTerminalization)?;
        self.result = Some(result);
        result
    }
}

impl Drop for LiveCleanup {
    fn drop(&mut self) {
        if self.profile.held.is_some() || self.profile.rollback_failure.is_some() {
            self.state.retain_scratch();
        }
    }
}

#[cfg(any(test, browser_fixtures))]
#[path = "live/fixtures.rs"]
pub(crate) mod fixtures;

#[cfg(test)]
#[path = "live/tests.rs"]
mod tests;
