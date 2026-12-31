use super::*;
use crate::browser_choice::{launch::not_configured, BrowserChoice};
use crate::login_capture::{
    CaptureBrowser, CaptureLaunchRefusal, CaptureLauncher, CapturePlacement, CaptureScratch,
    SignInWindow,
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
        #[cfg(any(test, browser_fixtures))]
        self.assert_fixture_launcher();
        self.service
            .launch_capture_browser(
                &self.choice,
                accepted,
                launch_attempt_id,
                placement,
                cancelled,
                #[cfg(any(test, browser_fixtures))]
                self.hooks.as_ref(),
            )
            .map_err(|refusal| capture_launch_refusal(&refusal))
    }

    fn scratch_on_unproven_cleanup(&self) -> CaptureScratch {
        UNPROVEN_CAPTURE_SCRATCH
    }
}

// A cleanup failure leaves a browser possibly running, regardless of which
// browser was chosen.
const UNPROVEN_CAPTURE_SCRATCH: CaptureScratch = CaptureScratch::Retain;

/// Translate the launch refusal and decide whether the capture scratch can be
/// removed. Only a cleanup failure leaves open the possibility of a live browser.
fn capture_launch_refusal(refusal: &Value) -> (CaptureLaunchRefusal, CaptureScratch) {
    let scratch = if refusal["outcome"] == "cleanup_failure" {
        UNPROVEN_CAPTURE_SCRATCH
    } else {
        CaptureScratch::Dispose
    };
    (CaptureLaunchRefusal::from_launch(refusal), scratch)
}

/// What the capture directory's checked cleanup reads from this service:
/// the launch journal's capture intents, and the process and lock readings
/// launch recovery takes before it releases a profile. Without a configured
/// executable (an automatic or path-free service) any Chrome or Chromium
/// process counts as a browser.
struct CaptureScratchEvidence {
    journal: SharedLaunchJournal,
    configured_executable: Option<PathBuf>,
    process_table: Arc<dyn crate::launch_recovery::ProcessTable + Send + Sync>,
}

impl crate::login_capture::ScratchEvidence for CaptureScratchEvidence {
    fn recorded_captures(
        &self,
        candidates: &std::collections::BTreeMap<String, crate::login_capture::CaptureCandidate>,
    ) -> std::collections::BTreeSet<String> {
        let wanted = candidates
            .iter()
            .map(|(attempt, candidate)| {
                (
                    attempt.clone(),
                    (path_bytes(&candidate.directory), candidate.stamp.clone()),
                )
            })
            .collect();
        // The lookup reads the journal's memory; nothing here touches the
        // disk or the process table while the lock is held.
        match self.journal.lock() {
            Ok(journal) => journal.as_ref().map_or_else(Default::default, |journal| {
                journal.recorded_capture_attempts(&wanted)
            }),
            Err(_) => Default::default(),
        }
    }

    fn profile_use(
        &self,
        directory: &std::path::Path,
    ) -> Option<crate::launch_recovery::ProfileEvidence> {
        Some(crate::launch_recovery::read_profile_evidence(
            directory,
            self.configured_executable.as_deref(),
            self.process_table.as_ref(),
        ))
    }
}

impl ProductionLaunchService {
    #[doc(hidden)]
    pub fn install_capture_scratch_reader(&self, capture: &crate::login_capture::CaptureModule) {
        capture.set_scratch_evidence(self.capture_scratch_evidence());
    }

    /// The checked cleanup's evidence, read from this service's journal and
    /// recovery readers. Published whether or not a launcher is.
    pub(crate) fn capture_scratch_evidence(
        &self,
    ) -> Arc<dyn crate::login_capture::ScratchEvidence> {
        Arc::new(CaptureScratchEvidence {
            journal: Arc::clone(&self.journal),
            configured_executable: self.recovery.configured_executable.clone(),
            process_table: Arc::clone(&self.recovery.process_table),
        })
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
        #[cfg(any(test, browser_fixtures))] hooks: Option<&automatic::Hooks>,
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
                    #[cfg(any(test, browser_fixtures))]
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
        let mut arguments = browser_launch_arguments(&profile_directory, &crash_dumps_directory);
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
        let (environment, crash_reports) = control_launch::prepare_launch(
            &profile_directory,
            executable.attempt(),
            &mut arguments,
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
                // A stamped capture records the identities its directory had
                // when it was created, so the capture cleanup can tell that
                // directory from one put at the same path later.
                profile_uuid: placement
                    .creation_stamp()
                    .map_or_else(|| launch_attempt_id.to_string(), str::to_owned),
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
                .map_err(crate::browser_launch_shared::diagnose_readiness_error)?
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
            progress: CloseProgress::default(),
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
    progress: CloseProgress,
    /// Deleted when the capture browser is closed; see [`CrashReportDirectory`].
    crash_reports: Option<CrashReportDirectory>,
}

/// What closing a capture browser has achieved so far. Each step runs at
/// most once and its result sticks, so calling close again never turns a
/// failed step into success.
#[derive(Default)]
struct CloseProgress {
    reaped: Option<bool>,
    record_closed: Option<bool>,
    crash_reports_removed: Option<bool>,
}

impl CloseProgress {
    /// Run the steps not yet run and report whether all of them succeeded.
    ///
    /// The launch record is closed only after the browser was reaped. A
    /// browser whose reap failed may still be running, and its active
    /// record is what startup recovery uses to find and stop it; the failed
    /// reap also consumed the child handle, so nothing here can prove it
    /// gone later. The crash-report directory is removed either way.
    fn attempt(
        &mut self,
        reap: impl FnOnce() -> bool,
        close_record: impl FnOnce() -> bool,
        remove_crash_reports: impl FnOnce() -> bool,
    ) -> bool {
        let reaped = *self.reaped.get_or_insert_with(reap);
        let record_closed = reaped && *self.record_closed.get_or_insert_with(close_record);
        let crash_reports_removed = *self
            .crash_reports_removed
            .get_or_insert_with(remove_crash_reports);
        reaped && record_closed && crash_reports_removed
    }

    fn reap_failed(&self) -> bool {
        self.reaped == Some(false)
    }
}

fn capture_drive<T>(
    result: Result<T, NavigationDriveError>,
) -> Result<T, crate::login_capture::CaptureDriveError> {
    result.map_err(Into::into)
}

impl crate::login_capture::CaptureBrowser for ProductionCaptureBrowser {
    fn navigate(
        &mut self,
        url: &str,
        deadline_ms: u64,
    ) -> Result<(), crate::login_capture::CaptureNavigateError> {
        self.process
            .navigate(
                CAPTURE_CONTEXT_KEY,
                url,
                NavigationWait::None,
                deadline_ms,
                &mut Tracker::default(),
            )
            .map_err(Into::into)
    }

    fn present(
        &mut self,
        deadline_ms: u64,
    ) -> Result<SignInWindow, crate::login_capture::CaptureDriveError> {
        capture_drive(self.process.present(CAPTURE_CONTEXT_KEY, deadline_ms))
            .map(|()| SignInWindow::InFront)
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
            .ok_or(crate::login_capture::CaptureDriveError::BrowserEnded)?;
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
            .ok_or(crate::login_capture::CaptureDriveError::BrowserEnded)?;
        capture_drive(driver.load_in_background_tab(url, deadline_ms))
    }

    fn has_open_tab(
        &mut self,
        deadline_ms: u64,
    ) -> Result<bool, crate::login_capture::CaptureDriveError> {
        let driver = self
            .process
            .driver
            .as_mut()
            .ok_or(crate::login_capture::CaptureDriveError::BrowserEnded)?;
        capture_drive(driver.has_open_tab(deadline_ms))
    }

    fn liveness(&mut self) -> crate::browser_launch::BrowserProcessLiveness {
        // A failed reap consumed the child handle without proving the
        // browser gone, so its absence below says nothing.
        if self.progress.reap_failed() {
            return crate::browser_launch::BrowserProcessLiveness::Unreadable;
        }
        match self.process.process.as_ref() {
            Some(process) => {
                platform_generation_liveness(BrowserProcessGeneration::from(process.generation()))
            }
            // The child was already reaped, so it has certainly gone.
            None => crate::browser_launch::BrowserProcessLiveness::Gone,
        }
    }

    fn close(&mut self) -> Result<(), crate::login_capture::CaptureDriveError> {
        let (process, grace_period) = (&mut self.process, self.grace_period);
        let (journal, launch_attempt_id) = (&self.journal, &self.launch_attempt_id);
        let crash_reports = &mut self.crash_reports;
        let closed = self.progress.attempt(
            || {
                match process
                    .request_graceful_termination_with_budget(grace_period)
                    .and_then(|remaining| process.wait_for_exit(remaining))
                {
                    Ok(true) => process.wait_until_reaped(),
                    _ => process.force_terminate(),
                }
                .is_ok()
            },
            || {
                ProductionSessionCleanup::finalize_journal(
                    journal,
                    launch_attempt_id,
                    &mut Some(BrowserSessionTerminalOutcome::Closed),
                )
                .is_ok()
            },
            || {
                crash_reports
                    .take()
                    .map_or(Ok(()), CrashReportDirectory::remove)
                    .is_ok()
            },
        );
        if closed {
            Ok(())
        } else {
            Err(crate::login_capture::CaptureDriveError::StepFailed)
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

#[cfg(test)]
mod launch_refusal_tests {
    use super::{capture_launch_refusal, map_readiness_error};
    use crate::browser_launch::AttestedLaunchError;
    use crate::browser_launch_readiness::AttestedReadinessError;
    use crate::login_capture::CaptureScratch;

    fn capture_refusal(error: AttestedLaunchError) -> (String, CaptureScratch) {
        let refusal = map_readiness_error(AttestedReadinessError::AttestedLaunch(error));
        let (refusal, scratch) = capture_launch_refusal(&refusal);
        (refusal.stage, scratch)
    }

    /// A launch whose barred browser could not be shown killed and reaped,
    /// such as one whose cleanup wait ran out of time, keeps the capture
    /// scratch: the browser may still be using it.
    #[test]
    fn unproven_termination_keeps_the_capture_scratch() {
        let (stage, scratch) = capture_refusal(AttestedLaunchError::TerminationOrReapFailed);
        assert_eq!(stage, "reap");
        assert!(matches!(scratch, CaptureScratch::Retain));
    }

    /// A spawn reported as a plain failure started nothing, so the scratch is
    /// disposed of.
    #[test]
    fn a_plain_spawn_failure_disposes_of_the_capture_scratch() {
        let (_, scratch) = capture_refusal(AttestedLaunchError::SpawnFailed);
        assert!(matches!(scratch, CaptureScratch::Dispose));
    }
}

#[cfg(test)]
mod close_progress_tests {
    use super::CloseProgress;
    use std::cell::Cell;

    /// A failed reap never becomes a successful close on a later call, and
    /// the launch record startup recovery needs is never closed for it.
    #[test]
    fn a_failed_reap_stays_failed_and_keeps_the_launch_record() {
        let (reaps, records, crash) = (Cell::new(0), Cell::new(0), Cell::new(0));
        let mut progress = CloseProgress::default();
        for _ in 0..3 {
            let closed = progress.attempt(
                || {
                    reaps.set(reaps.get() + 1);
                    false
                },
                || {
                    records.set(records.get() + 1);
                    true
                },
                || {
                    crash.set(crash.get() + 1);
                    true
                },
            );
            assert!(!closed, "a retry reported a failed reap as closed");
        }
        assert!(progress.reap_failed());
        assert_eq!(reaps.get(), 1, "the consumed child cannot be reaped again");
        assert_eq!(records.get(), 0, "the launch record was closed");
        assert_eq!(crash.get(), 1);
    }

    #[test]
    fn a_reaped_browser_closes_its_record_once_and_stays_closed() {
        let records = Cell::new(0);
        let mut progress = CloseProgress::default();
        for _ in 0..2 {
            assert!(progress.attempt(
                || true,
                || {
                    records.set(records.get() + 1);
                    true
                },
                || true,
            ));
        }
        assert_eq!(records.get(), 1);
        assert!(!progress.reap_failed());
    }

    #[test]
    fn a_failed_record_close_is_not_reported_closed_on_retry() {
        let mut progress = CloseProgress::default();
        assert!(!progress.attempt(|| true, || false, || true));
        assert!(!progress.attempt(|| true, || true, || true));
    }
}

#[cfg(test)]
mod scratch_evidence_tests {
    #[cfg(target_os = "macos")]
    mod macos_failure_tests;

    use std::ffi::OsString;

    use cerebellum_core::journal::InMemoryJournalStorage;

    use super::*;
    use crate::browser_launch::{
        AttestedLaunchRequest, AuthorizedLaunchIntent, DurableLaunchJournal, LaunchProfile,
        LaunchProfileIdentity, LaunchRouteIdentity, PreSpawnIdentityVerification,
        VerifiedExecutableIdentity,
    };
    use crate::launch_recovery::{ProcessFact, ProcessTable, ProcessUsers, Unreadable};
    use crate::login_capture::test_support::{fixture_with, Fixture, PrivateTree, MARKER};
    use crate::login_capture::{capture_stamp, run_approved_for_launch_test, CaptureFs, HostFs};

    /// A process table in which no process runs, read in full: no browser
    /// uses any directory, and Chrome's lock (absent here) names nobody.
    struct NoBrowsers;

    impl ProcessTable for NoBrowsers {
        fn this_user(&self) -> Option<u32> {
            Some(501)
        }
        fn process_ids(&self) -> Result<Vec<u32>, Unreadable> {
            Ok(Vec::new())
        }
        fn users(&self, _: u32) -> ProcessFact<ProcessUsers> {
            ProcessFact::Gone
        }
        fn arguments(&self, _: u32) -> ProcessFact<Vec<OsString>> {
            ProcessFact::Gone
        }
        fn executable(&self, _: u32) -> Result<Option<PathBuf>, Unreadable> {
            Ok(None)
        }
        fn host_name(&self) -> Option<String> {
            Some("synthetic-host".into())
        }
    }

    /// The intent `launch_capture_browser` writes for `directory`, with
    /// `profile_uuid` as its profile uuid.
    fn capture_intent(directory: &std::path::Path, profile_uuid: &str) -> AuthorizedLaunchIntent {
        let attempt = attempt_of(directory);
        AttestedLaunchRequest {
            launch_attempt_id: attempt.clone(),
            holder_id: attempt,
            route: LaunchRouteIdentity {
                principal: "direct:agent".into(),
                conversation_key: "conversation-1".into(),
                agent_project_id: "project-1".into(),
                session_kind: cerebellum_core::identity::SessionKind::Primary,
            },
            profile: LaunchProfileIdentity {
                profile_uuid: profile_uuid.into(),
                canonical_profile_path: path_bytes(directory),
                disposition: LaunchProfile::Capture,
            },
            executable: PathBuf::from("/synthetic/Browser"),
            arguments: vec![OsString::from("--remote-debugging-pipe")],
            environment: vec![],
            verified_executable_identity: VerifiedExecutableIdentity::ImageDigest {
                sha256: "a1b2".into(),
            },
            pre_spawn_identity_verification: PreSpawnIdentityVerification::Established,
        }
        .durable_intent()
    }

    fn attempt_of(directory: &std::path::Path) -> String {
        let name = directory.file_name().unwrap().to_str().unwrap();
        format!("capture-{}", name.strip_prefix("profile-").unwrap())
    }

    /// Create `name` in the tree's root as a capture does, and return it with
    /// the stamp that capture's launch records.
    fn created_with_stamp(tree: &PrivateTree, name: &str) -> (PathBuf, String) {
        let created = HostFs
            .create_profile(&tree.root, std::ffi::OsStr::new(name))
            .unwrap();
        let directory = tree.root.join(name);
        let (root, profile) = created
            .stable
            .expect("the test host reads stable identities");
        let stamp = capture_stamp(&attempt_of(&directory), &directory, &root, &profile);
        std::fs::write(directory.join(MARKER), b"synthetic").unwrap();
        (directory, stamp)
    }

    fn journal(storage: InMemoryJournalStorage) -> ProductionLaunchJournal {
        DurableLaunchJournal::open(
            launch_journal_config(),
            cerebellum_core::journal::PlaneJournalStorage::InMemory(storage),
        )
        .unwrap()
    }

    /// Record each intent as a launch before a restart, then reopen the
    /// journal and consume each record as startup recovery does once the
    /// browser is proven gone.
    fn recovered_journal(intents: &[AuthorizedLaunchIntent]) -> ProductionLaunchJournal {
        let storage = InMemoryJournalStorage::new();
        let mut before_restart = journal(storage.clone());
        let sequences: Vec<u64> = intents
            .iter()
            .map(|intent| {
                crate::browser_launch::capture_ownership::record_dispatched_for_test(
                    &mut before_restart,
                    intent,
                )
            })
            .collect();
        drop(before_restart);
        let mut recovered = journal(storage);
        for sequence in sequences {
            assert!(recovered.terminalize_recovered(sequence).is_some());
        }
        recovered
    }

    /// A module just started over `tree`: nothing in memory about earlier
    /// captures, and the production evidence over `journal` with process
    /// readings that show no browser.
    fn restarted_module(tree: &PrivateTree, journal: ProductionLaunchJournal) -> Fixture {
        let root = tree.root.clone();
        let fixture = fixture_with(move |env| {
            env.fs = Arc::new(HostFs);
            env.root = Some(root);
        });
        fixture
            .module
            .set_scratch_evidence(Arc::new(CaptureScratchEvidence {
                journal: Arc::new(Mutex::new(Some(journal))),
                configured_executable: None,
                process_table: Arc::new(NoBrowsers),
            }));
        fixture
    }

    fn accepted() -> AcceptedBindFacts {
        let mut facts = AcceptedBindFacts::from_bind(
            &subc_protocol::BindIdentity::new("test", "test-session".to_string()),
            Some(subc_protocol::Principal::Direct),
            None,
            None,
            &subc_protocol::RouteTarget::ManagementSurface {
                module_id: "cerebellum".to_string(),
            },
        );
        facts.identity.witness = cerebellum_core::dispatch_witness::DispatchWitness::armed();
        facts
    }

    /// After a restart, the cleanup removes the profile whose recovered
    /// intent carries the stamp rederived from it. A profile whose intent has
    /// no stamp (written before stamps existed) and one with no intent stay,
    /// and the next sign-in starts no browser.
    #[tokio::test]
    async fn only_a_profile_whose_recovered_intent_carries_its_stamp_is_removed() {
        let tree = PrivateTree::create();
        let (stamped, stamp) = created_with_stamp(&tree, "profile-18f3a2b4c5d6e7f8-1a2b-3");
        let (legacy, _) = created_with_stamp(&tree, "profile-18f3a2b4c5d6e7f8-1a2b-4");
        let (unrecorded, _) = created_with_stamp(&tree, "profile-18f3a2b4c5d6e7f8-1a2b-5");
        let journal = recovered_journal(&[
            capture_intent(&stamped, &stamp),
            capture_intent(&legacy, &attempt_of(&legacy)),
        ]);
        let fixture = restarted_module(&tree, journal);

        fixture.module.sweep_at_startup();
        assert!(!stamped.exists());
        assert!(legacy.join(MARKER).exists());
        assert!(unrecorded.join(MARKER).exists());
        let capture = run_approved_for_launch_test(&fixture.module, &accepted(), || false).await;
        assert_eq!(capture.reply["outcome"], "capture_residue_present");
        assert_eq!(fixture.launcher.launches.load(Ordering::SeqCst), 0);
        assert_eq!(tree.entries(), vec![legacy, unrecorded]);
    }

    #[derive(Clone, Copy, Debug)]
    enum Swapped {
        Directory,
        Root,
    }

    /// A directory, or the capture root holding it, replaced by another
    /// before the restart keeps its place even though the journal kept the
    /// original's stamped intent for the same path: the stamp rederived from
    /// what is there now differs. Nothing is deleted, the original survives
    /// where it was moved, and the next sign-in starts no browser.
    #[tokio::test]
    async fn a_directory_swapped_before_a_restart_is_kept_despite_its_intent() {
        for swapped in [Swapped::Directory, Swapped::Root] {
            let tree = PrivateTree::create();
            let (directory, stamp) = created_with_stamp(&tree, "profile-18f3a2b4c5d6e7f8-1a2b-3");
            let moved = tree.base.join("moved");
            match swapped {
                Swapped::Directory => std::fs::rename(&directory, &moved).unwrap(),
                Swapped::Root => {
                    std::fs::rename(&tree.root, &moved).unwrap();
                    cerebellum_core::private_fs::create_dir(&tree.root).unwrap();
                }
            }
            PrivateTree::directory(&directory);
            let journal = recovered_journal(&[capture_intent(&directory, &stamp)]);
            let fixture = restarted_module(&tree, journal);

            fixture.module.sweep_at_startup();
            assert!(directory.join(MARKER).exists(), "{swapped:?}");
            let capture =
                run_approved_for_launch_test(&fixture.module, &accepted(), || false).await;
            assert_eq!(
                capture.reply["outcome"], "capture_residue_present",
                "{swapped:?}"
            );
            assert_eq!(fixture.launcher.launches.load(Ordering::SeqCst), 0);
            assert!(directory.join(MARKER).exists(), "{swapped:?}");
            let original = match swapped {
                Swapped::Directory => moved,
                Swapped::Root => moved.join("profile-18f3a2b4c5d6e7f8-1a2b-3"),
            };
            assert!(original.join(MARKER).exists(), "{swapped:?}");
        }
    }
}
