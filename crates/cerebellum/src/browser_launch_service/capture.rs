use super::*;
use crate::browser_choice::{launch::not_configured, BrowserChoice};
use crate::login_capture::{
    CaptureBrowser, CaptureLaunchRefusal, CaptureLauncher, CapturePlacement, CapturePresentError,
    CaptureScratch,
};
use control_launch::Executable;

/// The launch composition for `browser.capture_login`, and only for it.
///
/// Verify the executable, start the child suspended until it is attested and
/// journaled, then wait for the Chrome DevTools Protocol (CDP) handshake. Unlike
/// a control launch, capture keeps its profile outside the registry, in the
/// backup-excluded capture directory admitted by `capture_user_data_dir_admitted`.
impl CaptureLauncher for ChosenLaunchService {
    fn launch_capture(
        &self,
        accepted: &AcceptedBindFacts,
        launch_attempt_id: &str,
        placement: &CapturePlacement,
    ) -> Result<Box<dyn CaptureBrowser>, CaptureLaunchRefusal> {
        self.launch_capture_cancellable(accepted, launch_attempt_id, placement, &|| false)
            .map_err(|(refusal, _)| refusal)
    }

    fn launch_capture_cancellable(
        &self,
        accepted: &AcceptedBindFacts,
        launch_attempt_id: &str,
        placement: &CapturePlacement,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Box<dyn CaptureBrowser>, (CaptureLaunchRefusal, CaptureScratch)> {
        self.service
            .launch_capture_browser(
                &self.choice,
                accepted,
                launch_attempt_id,
                placement,
                cancelled,
                #[cfg(test)]
                self.hooks.as_ref(),
            )
            .map_err(|refusal| {
                let scratch = if refusal["outcome"] == "cleanup_failure" {
                    self.scratch_on_unproven_cleanup()
                } else {
                    CaptureScratch::Dispose
                };
                let stage = refusal
                    .get("stage")
                    .or_else(|| refusal.get("outcome"))
                    .and_then(Value::as_str)
                    .unwrap_or("launch")
                    .to_owned();
                (CaptureLaunchRefusal { stage }, scratch)
            })
    }

    fn scratch_on_unproven_cleanup(&self) -> CaptureScratch {
        match self.choice {
            BrowserChoice::Automatic { .. } => CaptureScratch::Retain,
            _ => CaptureScratch::Dispose,
        }
    }
}

impl ProductionLaunchService {
    fn launch_capture_browser(
        &self,
        choice: &BrowserChoice,
        accepted: &AcceptedBindFacts,
        launch_attempt_id: &str,
        placement: &CapturePlacement,
        cancelled: &dyn Fn() -> bool,
        #[cfg(test)] hooks: Option<&automatic::Hooks>,
    ) -> Result<Box<dyn CaptureBrowser>, Value> {
        let executable = match choice {
            BrowserChoice::Disabled => return Err(not_configured()),
            BrowserChoice::Explicit(_) => {
                self.require_recovered_startup()?;
                self.capture_explicit_executable()?
            }
            BrowserChoice::Automatic { product } => {
                let attempt = automatic::Attempt::new(
                    &self.config,
                    cancelled,
                    #[cfg(test)]
                    hooks,
                );
                self.require_recovered_startup()?;
                let executable = attempt.resolve(product.clone())?;
                attempt.check()?;
                Executable::Automatic {
                    attempt,
                    executable,
                }
            }
        };

        let profile_directory = placement.profile_directory().to_path_buf();
        let crash_dumps_directory = profile_directory.join("crash-dumps");
        let arguments = browser_launch_arguments(&profile_directory, &crash_dumps_directory);
        let argument_text = arguments
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        if !crate::custody::capture_user_data_dir_admitted(
            &argument_text,
            placement.root(),
            &profile_directory,
        ) {
            return Err(json!({"outcome": "internal_failure", "stage": "capture_profile_path"}));
        }
        if !crate::custody::arguments_are_quarantinable(&argument_text) {
            return Err(json!({"outcome": "internal_failure", "stage": "argument_quarantine"}));
        }
        let (environment, crash_reports) = control_launch::prepare_launch_environment(
            &profile_directory,
            #[cfg(target_os = "macos")]
            executable.attempt(),
        )?;

        let (path, expected_identity, pre_spawn_identity_verification) = executable.evidence();
        let request = AttestedLaunchRequest {
            launch_attempt_id: launch_attempt_id.to_string(),
            holder_id: launch_attempt_id.to_string(),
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
                profile_uuid: launch_attempt_id.to_string(),
                canonical_profile_path: path_bytes(&profile_directory),
                disposition: LaunchProfile::Capture,
            },
            executable: path.to_owned(),
            arguments,
            environment,
            verified_executable_identity: expected_identity,
            pre_spawn_identity_verification,
        };
        let (command_parent, command_child) = pipe_pair("command")?;
        let (response_parent, response_child) = pipe_pair("response")?;
        let fds = automatic::ChildFds {
            command: command_child.as_raw_fd(),
            response: response_child.as_raw_fd(),
        };
        let pipe = UnixCdpPipe::new(command_parent, response_parent)
            .map_err(|_| json!({"outcome": "internal_failure", "stage": "spawn_preparation"}))?;
        let mut journal_guard = map_poisoned_mutex(self.journal.lock(), "launch_journal_lock")?;
        let journal = journal_guard
            .as_mut()
            .ok_or_else(|| json!({"outcome": "internal_failure", "stage": "launch_journal"}))?;
        // The capture owner disposes of its scratch once the launcher can
        // rule out a live child. Capture takes no registry profile custody.
        let ready = match executable {
            Executable::Explicit { .. } => {
                #[cfg(target_os = "macos")]
                let mut launcher = MacOsProcessLauncher::new(fds.command, fds.response);
                #[cfg(target_os = "linux")]
                let mut launcher = LinuxProcessLauncher::new(fds.command, fds.response);
                let handshake_deadline = NonZeroU64::new(self.config.launch_handshake_deadline_ms)
                    .ok_or_else(
                        || json!({"outcome": "internal_failure", "stage": "handshake_deadline"}),
                    )?;
                launch_attested_to_readiness_with(
                    journal,
                    &mut launcher,
                    &request,
                    pipe,
                    handshake_deadline,
                    &mut SystemLaunchClock,
                    &mut NoCaptureRollback,
                )
                .map_err(map_readiness_error)?
            }
            Executable::Automatic {
                attempt,
                executable,
            } => attempt.start(
                executable.as_ref(),
                journal,
                &request,
                fds,
                pipe,
                &mut NoCaptureRollback,
            )?,
        };
        drop(journal_guard);

        Ok(Box::new(ProductionCaptureBrowser {
            process: ProductionProcess {
                process: Some(ready.process),
                driver: Some(CdpNavigationDriver::new(
                    ready.pipe,
                    ready.transport,
                    ready.decoder,
                )),
                reaped: false,
                shutdown_kill: Arc::default(),
            },
            journal: Arc::clone(&self.journal),
            launch_attempt_id: launch_attempt_id.to_string(),
            grace_period: Duration::from_millis(self.config.termination_grace_period_ms),
            closed: false,
            crash_reports,
        }))
    }

    fn capture_explicit_executable(&self) -> Result<Executable<'_>, Value> {
        let Some(path) = self
            .config
            .executable_path
            .as_ref()
            .filter(|path| path.is_file())
        else {
            return Err(json!({"outcome": "executable_missing"}));
        };
        let expected =
            self.config.expected_identity.as_deref().ok_or_else(
                || json!({"outcome": "internal_failure", "stage": "expected_identity"}),
            )?;
        let (expected_identity, pre_spawn_identity_verification) =
            verify_configured_executable(path, expected)?;
        Ok(Executable::Explicit {
            path,
            expected_identity,
            pre_spawn_identity_verification,
        })
    }
}

struct NoCaptureRollback;

impl automatic::LaunchRollback for NoCaptureRollback {
    fn after_reap(&mut self) -> Result<(), CleanupStage> {
        Ok(())
    }
}

impl crate::browser_launch_readiness::FailedLaunchRollback for NoCaptureRollback {
    fn rollback(
        &mut self,
        _failure: &crate::browser_launch_readiness::ProfileStartupIndeterminate,
    ) -> Result<(), crate::browser_launch::PlatformLaunchError> {
        Ok(())
    }
}

/// Identify the capture browser's single page in the DevTools driver.
const CAPTURE_CONTEXT_KEY: &str = "browser.capture_login";

struct ProductionCaptureBrowser {
    process: ProductionProcess,
    journal: SharedLaunchJournal,
    launch_attempt_id: String,
    grace_period: Duration,
    closed: bool,
    /// Deleted when the capture browser is closed; see [`CrashReportDirectory`].
    crash_reports: Option<CrashReportDirectory>,
}

fn capture_drive<T>(
    result: Result<T, NavigationDriveError>,
) -> Result<T, crate::login_capture::CaptureDriveError> {
    result.map_err(|_| crate::login_capture::CaptureDriveError)
}

impl crate::login_capture::CaptureBrowser for ProductionCaptureBrowser {
    fn navigate(
        &mut self,
        url: &str,
        deadline_ms: u64,
    ) -> Result<(), crate::login_capture::CaptureDriveError> {
        capture_drive(self.process.navigate(
            CAPTURE_CONTEXT_KEY,
            url,
            NavigationWait::None,
            deadline_ms,
            &mut Tracker::default(),
        ))
    }

    fn present(&mut self, deadline_ms: u64) -> Result<(), CapturePresentError> {
        capture_drive(self.process.present(CAPTURE_CONTEXT_KEY, deadline_ms)).map_err(Into::into)
    }

    fn main_frame_url(
        &mut self,
        deadline_ms: u64,
    ) -> Result<String, crate::login_capture::CaptureDriveError> {
        capture_drive(
            self.process
                .main_frame_url(CAPTURE_CONTEXT_KEY, deadline_ms),
        )
    }

    fn has_credential_field(
        &mut self,
        deadline_ms: u64,
    ) -> Result<bool, crate::login_capture::CaptureDriveError> {
        capture_drive(
            self.process
                .has_credential_field(CAPTURE_CONTEXT_KEY, deadline_ms),
        )
    }

    fn cookie_names_for_origin(
        &mut self,
        origin: &str,
        deadline_ms: u64,
    ) -> Result<std::collections::BTreeSet<String>, crate::login_capture::CaptureDriveError> {
        capture_drive(self.process.cookie_names_for_origin(
            CAPTURE_CONTEXT_KEY,
            origin,
            deadline_ms,
        ))
    }

    fn cookie_request_header(
        &mut self,
        url: &str,
        deadline_ms: u64,
    ) -> Result<
        Result<crate::login_capture::CookieHeader, crate::login_capture::CookieHeaderError>,
        crate::login_capture::CaptureDriveError,
    > {
        let driver = self
            .process
            .driver
            .as_mut()
            .ok_or(crate::login_capture::CaptureDriveError)?;
        capture_drive(driver.cookie_request_header_for_url(CAPTURE_CONTEXT_KEY, url, deadline_ms))
    }

    fn verify_session(
        &mut self,
        url: &str,
        deadline_ms: u64,
    ) -> Result<crate::login_capture::SessionProbe, crate::login_capture::CaptureDriveError> {
        let driver = self
            .process
            .driver
            .as_mut()
            .ok_or(crate::login_capture::CaptureDriveError)?;
        capture_drive(driver.load_in_background_tab(url, deadline_ms))
    }

    fn liveness(&mut self) -> crate::browser_launch::BrowserProcessLiveness {
        match self.process.process.as_ref() {
            Some(process) => {
                platform_generation_liveness(BrowserProcessGeneration::from(process.generation()))
            }
            // The child was already reaped, so it has certainly gone.
            None => crate::browser_launch::BrowserProcessLiveness::Gone,
        }
    }

    fn close(&mut self) -> Result<(), crate::login_capture::CaptureDriveError> {
        if self.closed {
            return Ok(());
        }
        let reaped = match self
            .process
            .request_graceful_termination_with_budget(self.grace_period)
            .and_then(|remaining| self.process.wait_for_exit(remaining))
        {
            Ok(true) => self.process.wait_until_reaped(),
            _ => self.process.force_terminate(),
        };
        // The launch record is closed whatever the reap did, so a failed reap
        // is not also reported as a launch nobody finished.
        let recorded = ProductionSessionCleanup::finalize_journal(
            &self.journal,
            &self.launch_attempt_id,
            &mut Some(BrowserSessionTerminalOutcome::Closed),
        );
        // The crash-report directory is deleted whether or not the reap
        // succeeded, and a failure to delete it is reported with the others
        // rather than dropped.
        let crash_reports_deleted = self
            .crash_reports
            .take()
            .map_or(Ok(()), CrashReportDirectory::remove);
        self.closed = true;
        match (reaped, recorded, crash_reports_deleted) {
            (Ok(()), Ok(()), Ok(())) => Ok(()),
            _ => Err(crate::login_capture::CaptureDriveError),
        }
    }
}

impl Drop for ProductionCaptureBrowser {
    /// A capture that ends without closing its browser (a panicked task) must
    /// not leave the browser running with a live session in it.
    fn drop(&mut self) {
        let _ = crate::login_capture::CaptureBrowser::close(self);
    }
}
