use super::*;
use crate::browser_choice::{launch::not_configured, BrowserChoice};
use crate::{
    browser_launch::PreSpawnIdentityVerification, browser_launch_shared::diagnose_readiness_error,
};

pub(crate) struct ChosenLaunchService {
    pub(crate) service: Arc<ProductionLaunchService>,
    pub(crate) choice: BrowserChoice,
    #[cfg(any(test, browser_fixtures))]
    pub(crate) hooks: Option<automatic::Hooks>,
    #[cfg(any(test, browser_fixtures))]
    pub(crate) block_native_launch: bool,
}

#[cfg(any(test, browser_fixtures))]
impl ChosenLaunchService {
    pub(super) fn assert_fixture_launcher(&self) {
        assert!(
            !self.block_native_launch
                || (matches!(self.choice, BrowserChoice::Automatic { .. })
                    && self
                        .hooks
                        .as_ref()
                        .is_some_and(automatic::Hooks::substitutes_launcher)),
            "a browser fixture must substitute the native launcher",
        );
    }
}

impl BrowserSessionLauncher for ChosenLaunchService {
    fn launch(
        &self,
        accepted: &AcceptedBindFacts,
        browser_session_id: &str,
    ) -> Result<LaunchedBrowser, Value> {
        self.launch_cancellable(accepted, browser_session_id, &|| false)
    }

    fn launch_cancellable(
        &self,
        accepted: &AcceptedBindFacts,
        browser_session_id: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<LaunchedBrowser, Value> {
        #[cfg(any(test, browser_fixtures))]
        self.assert_fixture_launcher();
        self.service
            .launch(
                &self.choice,
                accepted,
                browser_session_id,
                cancelled,
                #[cfg(any(test, browser_fixtures))]
                self.hooks.as_ref(),
            )
            .map(ReadyProductionBrowser::into_parts)
    }
}

impl ProductionLaunchService {
    pub(super) fn launch(
        &self,
        choice: &BrowserChoice,
        accepted: &AcceptedBindFacts,
        browser_session_id: &str,
        cancelled: &dyn Fn() -> bool,
        #[cfg(any(test, browser_fixtures))] hooks: Option<&automatic::Hooks>,
    ) -> Result<ReadyProductionBrowser, Value> {
        match choice {
            BrowserChoice::Explicit(_) => {
                if cancelled() {
                    return Err(automatic::Refusal::Cancelled.as_json());
                }
                self.launch_explicit(accepted, browser_session_id)
            }
            BrowserChoice::Disabled => Err(not_configured()),
            BrowserChoice::Automatic { product } => {
                let attempt = automatic::Attempt::new(
                    &self.config,
                    cancelled,
                    #[cfg(any(test, browser_fixtures))]
                    hooks,
                );
                self.require_recovered_startup()?;
                let executable = attempt.resolve(product.clone())?;
                attempt.check()?;
                self.launch_prepared(
                    accepted,
                    browser_session_id,
                    Executable::Automatic {
                        attempt,
                        executable,
                    },
                )
            }
        }
    }

    pub(super) fn launch_explicit(
        &self,
        accepted: &AcceptedBindFacts,
        browser_session_id: &str,
    ) -> Result<ReadyProductionBrowser, Value> {
        self.require_recovered_startup()?;
        let Some(executable) = self.config.executable_path.as_ref() else {
            return Err(json!({"outcome": "executable_missing"}));
        };
        if !executable.is_file() {
            return Err(json!({
                "outcome": "executable_missing",
                "expected_path": executable,
            }));
        }
        let expected = self.config.expected_identity.as_deref().ok_or_else(|| {
            json!({
                "outcome": "internal_failure",
                "stage": "expected_identity",
            })
        })?;
        let (expected_identity, pre_spawn_identity_verification) =
            verify_configured_executable(executable, expected)?;
        self.launch_prepared(
            accepted,
            browser_session_id,
            Executable::Explicit {
                path: executable,
                expected_identity,
                pre_spawn_identity_verification,
            },
        )
    }

    fn launch_prepared(
        &self,
        accepted: &AcceptedBindFacts,
        browser_session_id: &str,
        executable: Executable<'_>,
    ) -> Result<ReadyProductionBrowser, Value> {
        let HeldLaunchProfile {
            profile_directory,
            holder_id,
            profile_uuid,
            mut arguments,
            rollback,
        } = self.take_launch_profile_checked(
            accepted,
            browser_session_id,
            || match &executable {
                Executable::Explicit { .. } => Ok(()),
                Executable::Automatic { attempt, .. } => attempt.check(),
            },
            #[cfg(any(test, browser_fixtures))]
            |fresh, root, profile, holder| {
                if let Executable::Automatic { attempt, .. } = &executable {
                    attempt.acquired(fresh, root, profile, holder);
                }
            },
        )?;
        let route = LaunchRouteIdentity {
            principal: accepted
                .principal
                .as_ref()
                .map(|principal| format!("{principal:?}"))
                .unwrap_or_default(),
            conversation_key: accepted.identity.conversation_key.clone(),
            agent_project_id: accepted.identity.agent_project_id.clone(),
            session_kind: accepted.identity.session_kind,
        };
        let (environment, crash_reports) =
            match prepare_launch(&profile_directory, executable.attempt(), &mut arguments) {
                Ok(prepared) => prepared,
                Err(refusal) => return Err(cleanup_before_spawn(rollback.clone(), refusal)),
            };
        let (path, verified_executable_identity, pre_spawn_identity_verification) =
            executable.evidence();
        let request = AttestedLaunchRequest {
            launch_attempt_id: browser_session_id.to_string(),
            holder_id,
            route,
            profile: LaunchProfileIdentity {
                profile_uuid,
                canonical_profile_path: path_bytes(&profile_directory),
                disposition: LaunchProfile::Registry(accepted.identity.profile_disposition),
            },
            executable: path.to_owned(),
            arguments,
            environment,
            verified_executable_identity,
            pre_spawn_identity_verification,
        };
        let (command_parent, command_child) = match pipe_pair("command") {
            Ok(pair) => pair,
            Err(outcome) => return Err(cleanup_before_spawn(rollback.clone(), outcome)),
        };
        let (response_parent, response_child) = match pipe_pair("response") {
            Ok(pair) => pair,
            Err(outcome) => return Err(cleanup_before_spawn(rollback.clone(), outcome)),
        };
        let child_fds = automatic::ChildFds {
            command: command_child.as_raw_fd(),
            response: response_child.as_raw_fd(),
        };
        let pipe = match UnixCdpPipe::new(command_parent, response_parent) {
            Ok(pipe) => pipe,
            Err(_) => {
                return Err(cleanup_before_spawn(
                    rollback.clone(),
                    json!({
                        "outcome": "internal_failure",
                        "stage": "spawn_preparation",
                        "pipe": "cdp",
                    }),
                ))
            }
        };
        let mut journal_guard = self.journal.lock().map_err(|_| {
            cleanup_before_spawn(
                rollback.clone(),
                crate::browser_session::internal_failure_reply("launch_journal_lock"),
            )
        })?;
        let journal = journal_guard.as_mut().ok_or_else(|| {
            let refusal = json!({
                "outcome": "internal_failure",
                "stage": "launch_journal",
            });
            match &executable {
                Executable::Explicit { .. } => refusal,
                Executable::Automatic { .. } => cleanup_before_spawn(rollback.clone(), refusal),
            }
        })?;
        let launch_started_at = SystemTime::now();
        let ready = match executable {
            Executable::Explicit { .. } => {
                #[cfg(target_os = "macos")]
                let mut launcher = MacOsProcessLauncher::new(child_fds.command, child_fds.response);
                #[cfg(target_os = "linux")]
                let mut launcher = LinuxProcessLauncher::new(child_fds.command, child_fds.response);
                launch_attested_to_readiness_with(
                    journal,
                    &mut launcher,
                    &request,
                    pipe,
                    NonZeroU64::new(self.config.launch_handshake_deadline_ms)
                        .expect("validated browser duration is positive"),
                    &mut SystemLaunchClock,
                    &mut rollback.clone(),
                )
                .map_err(diagnose_readiness_error)?
            }
            Executable::Automatic {
                attempt,
                executable,
            } => attempt.start(
                executable.as_ref(),
                journal,
                &request,
                child_fds,
                pipe,
                &mut rollback.clone(),
            )?,
        };
        drop(journal_guard);

        Ok(ReadyProductionBrowser {
            attestation: ready.attestation,
            process: Some(ready.process),
            pipe: Some(ready.pipe),
            transport: Some(ready.transport),
            decoder: Some(ready.decoder),
            cleanup: Some(ProductionSessionCleanup {
                reap_recovery: Some(SessionRecovery {
                    evidence: Arc::clone(&self.recovery),
                    durable_project: (accepted.identity.profile_disposition
                        == ProfileDisposition::Durable)
                        .then(|| accepted.identity.agent_project_id.clone()),
                    journal_settled: false,
                    cleanup_result: None,
                }),
                journal: Arc::clone(&self.journal),
                launch_attempt_id: browser_session_id.to_string(),
                terminal_outcome: None,
                persistence: ProfilePersistenceCheck {
                    disposition: accepted.identity.profile_disposition,
                    profile_directory,
                    launch_started_at,
                },
                profile: rollback,
                crash_reports,
            }),
        })
    }
}

/// A launch's environment, and the crash-report directory it names (macOS
/// only), which the launch's session cleanup deletes.
type PreparedLaunchEnvironment = (Vec<(OsString, OsString)>, Option<CrashReportDirectory>);

/// The last step on the held profile before a browser starts in it, for every
/// launch. Refuses the launch if password saving can't be turned off.
#[cfg_attr(
    target_os = "macos",
    allow(
        clippy::ptr_arg,
        reason = "Linux adds the argument that names the screen"
    )
)]
pub(super) fn prepare_launch(
    profile_directory: &Path,
    automatic: Option<&automatic::Attempt<'_>>,
    arguments: &mut Vec<OsString>,
) -> Result<PreparedLaunchEnvironment, Value> {
    let prepared = prepare_launch_environment(profile_directory, automatic, arguments)?;
    crate::browser_launch_shared::password_saving::turn_off(profile_directory).map_err(|_| {
        BrowserLaunchOutcome::ProfileStorageUnavailable {
            reason_code: "profile_opened_directory_unavailable",
        }
        .as_json()
    })?;
    Ok(prepared)
}

/// Refuse the launch if no directory safe from backup could be made. The
/// directory is deleted when the returned value is dropped, so a launch that
/// fails after this does not leave it behind.
#[cfg(target_os = "macos")]
fn prepare_launch_environment(
    profile_directory: &Path,
    automatic: Option<&automatic::Attempt<'_>>,
    _arguments: &mut [OsString],
) -> Result<PreparedLaunchEnvironment, Value> {
    let crash_reports = match automatic {
        Some(attempt) => attempt.crash_reports()?,
        None => CrashReportDirectory::create()
            .map_err(crate::browser_crash_reports::CrashReportRefusal::launch_refusal)?,
    };
    Ok((
        browser_launch_environment(profile_directory, &crash_reports),
        Some(crash_reports),
    ))
}

/// Refuse the launch if this account can open no screen, and add the argument
/// that names the screen, which is known only now. Linux needs no
/// crash-report directory of its own; see its [`browser_launch_environment`].
#[cfg(target_os = "linux")]
fn prepare_launch_environment(
    profile_directory: &Path,
    automatic: Option<&automatic::Attempt<'_>>,
    arguments: &mut Vec<OsString>,
) -> Result<PreparedLaunchEnvironment, Value> {
    let screen = automatic
        .map_or_else(|| BrowserScreen::read(None), automatic::Attempt::screen)
        .ok_or_else(screen::no_desktop_refusal)?;
    arguments.push(screen.argument());
    Ok((browser_launch_environment(profile_directory, &screen), None))
}

pub(super) enum Executable<'a> {
    Explicit {
        path: &'a Path,
        expected_identity: crate::browser_launch::VerifiedExecutableIdentity,
        pre_spawn_identity_verification: PreSpawnIdentityVerification,
    },
    Automatic {
        attempt: automatic::Attempt<'a>,
        executable: Box<dyn automatic::VerifiedLauncher>,
    },
}

impl Executable<'_> {
    pub(super) fn attempt(&self) -> Option<&automatic::Attempt<'_>> {
        match self {
            Self::Explicit { .. } => None,
            Self::Automatic { attempt, .. } => Some(attempt),
        }
    }

    pub(super) fn evidence(
        &self,
    ) -> (
        &Path,
        crate::browser_launch::VerifiedExecutableIdentity,
        PreSpawnIdentityVerification,
    ) {
        match self {
            Self::Explicit {
                path,
                expected_identity,
                pre_spawn_identity_verification,
            } => (
                path,
                expected_identity.clone(),
                *pre_spawn_identity_verification,
            ),
            Self::Automatic { executable, .. } => (
                executable.path(),
                executable.identity().clone(),
                PreSpawnIdentityVerification::Established,
            ),
        }
    }
}
