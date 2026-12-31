//! Launch preparation and suspended-process attestation for Windows Chrome.

use std::cell::Cell;
#[cfg(test)]
use std::ffi::OsString;
use std::num::{NonZeroU64, NonZeroUsize};
use std::os::windows::io::AsHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use cerebellum_windows::identity::checked_path_forms;
use cerebellum_windows::spawn::{DevToolsProcess, LaunchEnvironment, PreparedSpawn};
use cerebellum_windows::{
    DevToolsPipeReader, OverlappedPipe, PreparedDevToolsPipe, ProcessStartTime,
};

use crate::browser_choice::attempt::Refusal;
use crate::browser_launch::{
    self, AttestedLaunchError, AttestedLaunchRequest, BarredLaunchProcess, BarredProcessLauncher,
    BrowserProcessGeneration, ExecutableIdentityChain, ExecutableIdentityClaim,
    ExecutableIdentityRecord, LaunchAttestationRecord, LaunchJournalPort, LaunchProfileIdentity,
    LaunchRouteIdentity, PlatformLaunchError, PreSpawnIdentityVerification,
    ReleasedAttestedBrowser, VerifiedExecutableIdentity, WindowsLaunchJournalInput,
    WindowsVerifiedExecutable,
};
use crate::browser_launch_readiness::{
    complete_pipe_handshake_until, launch_attested_to_readiness_with_pipe, AttestedReadinessError,
    FailedLaunchRollback, HandshakeClock, LaunchReadinessError, ReadinessCleanupStage,
    ReadyAttestedBrowser,
};
use crate::browser_launch_service::AutomaticAttempt;
use crate::browser_launch_shared::browser_launch_arguments;
use crate::cdp::WindowsCdpPipe;
use crate::profile_custody::SupervisorGeneration;

use super::discovery::{PreparedExecutable, Revocation};
#[path = "process_dacl.rs"]
mod process_dacl;
use super::teardown::{drain_failure, drain_job, Released};
use super::writability::{record_ready_install_writability, InstallWritability};
use process_dacl::browser_descriptors;

#[cfg(any(test, browser_fixtures))]
thread_local! {
    static SPAWN_ATTEMPTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static RESUMES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static BREAK_RELEASED_PIPE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    // The launch reply keeps only SpawnFailed; tests read the OS error here.
    static LAST_SPAWN_ERROR: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, browser_fixtures))]
pub(crate) fn spawn_attempts_for_test() -> usize {
    SPAWN_ATTEMPTS.get()
}

pub(crate) struct ProfileLaunchInput {
    pub route: LaunchRouteIdentity,
    pub profile: LaunchProfileIdentity,
    pub canonical_directory: PathBuf,
    pub profile_directory: PathBuf,
    pub attempt_id: String,
    pub holder_id: String,
    pub supervisor: SupervisorGeneration,
}

pub(crate) struct PreparedWindowsLaunch {
    request: AttestedLaunchRequest,
    launcher: WindowsLauncher,
}

impl PreparedWindowsLaunch {
    #[cfg(test)]
    pub(crate) fn intent_for_test(&self) -> crate::browser_launch::AuthorizedLaunchIntent {
        self.request.durable_intent()
    }

    pub(crate) fn prepare(
        executable: PreparedExecutable,
        input: ProfileLaunchInput,
        environment: LaunchEnvironment,
    ) -> Result<Self, PlatformLaunchError> {
        check_profile_directory(&input.canonical_directory, &input.profile_directory)?;
        let crash_dumps = input.profile_directory.join("crash-dumps");
        checked_path_forms(crash_dumps.as_os_str()).map_err(|_| PlatformLaunchError::Spawn)?;

        let pipe = PreparedDevToolsPipe::new().map_err(|_| PlatformLaunchError::Spawn)?;
        let mut arguments = browser_launch_arguments(&input.profile_directory, &crash_dumps);
        arguments.push(pipe.handle_argument());
        #[cfg(any(test, browser_fixtures))]
        let headful_ci = crate::test_browser::windows_headful_ci();
        #[cfg(any(test, browser_fixtures))]
        if !headful_ci {
            arguments.push("--headless=new".into());
            super::launch_trace::append_startup_logging(&mut arguments, &input.attempt_id);
        }
        let exact_text = arguments
            .iter()
            .map(|arg| arg.to_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .ok_or(PlatformLaunchError::Spawn)?;
        if !crate::custody::arguments_are_quarantinable(&exact_text) {
            return Err(PlatformLaunchError::Spawn);
        }
        if input.profile.disposition == crate::browser_launch::LaunchProfile::Capture {
            let expected = input
                .profile_directory
                .to_str()
                .ok_or(PlatformLaunchError::Spawn)?;
            let mut directories = exact_text.iter().filter_map(|arg| {
                arg.strip_prefix("--user-data-dir=")
                    .or_else(|| (arg == "--user-data-dir").then_some(""))
            });
            if (directories.next(), directories.next()) != (Some(expected), None) {
                return Err(PlatformLaunchError::Spawn);
            }
        }

        let entries = environment.entries().to_vec();
        let image = Path::new(executable.held.paths().spawn());
        let application = image.parent().ok_or(PlatformLaunchError::Spawn)?;
        let spawn = PreparedSpawn::new(image, &arguments, application, environment)
            .map_err(|_| PlatformLaunchError::Spawn)?;
        let (process_dacl, thread_dacl) = browser_descriptors()?;
        let spawn = spawn.with_security(process_dacl, thread_dacl);
        #[cfg(any(test, browser_fixtures))]
        super::launch_trace::observe_invocation(
            &input.canonical_directory,
            Path::new(&spawn.working_directory()),
            spawn.command_line(),
            &entries,
        );
        let canonical_image_path = PathBuf::from(executable.held.paths().stored());
        let request = AttestedLaunchRequest {
            launch_attempt_id: input.attempt_id,
            holder_id: input.holder_id,
            route: input.route,
            profile: input.profile,
            executable: canonical_image_path.clone(),
            arguments,
            environment: entries,
            verified_executable_identity: VerifiedExecutableIdentity::WindowsImage(
                WindowsVerifiedExecutable {
                    canonical_image_path,
                    publisher: executable.publisher.clone(),
                    root_certificate_sha256: executable.signature.root_sha256,
                    image_sha256: executable.image_sha256,
                    volume_serial_number: executable.image_id.volume_serial_number(),
                    file_id: executable.image_id.file_id(),
                    revocation_checked: executable.signature.revocation == Revocation::Checked,
                    token_elevated: executable.token_elevated,
                    skipped_candidates: executable.skipped.clone(),
                    install_writable_by_user: match executable.install_writable_by_user {
                        InstallWritability::Writable => Some(true),
                        InstallWritability::NotWritable => Some(false),
                        InstallWritability::Unknown => None,
                    },
                    machine_install_bypassed: executable.machine_install_bypassed,
                },
            ),
            pre_spawn_identity_verification: PreSpawnIdentityVerification::Established,
            windows_journal: Some(WindowsLaunchJournalInput {
                supervisor: input.supervisor,
                canonical_profile_path: input.canonical_directory,
                command_line: spawn.command_line().to_vec(),
            }),
        };
        Ok(Self {
            request,
            launcher: WindowsLauncher {
                #[cfg(any(test, browser_fixtures))]
                block_native_launch: false,
                prepared: Some(Prepared {
                    spawn,
                    pipe,
                    executable,
                }),
                #[cfg(any(test, browser_fixtures))]
                headful_ci,
                #[cfg(test)]
                quarantined: exact_text,
            },
        })
    }

    #[cfg(any(test, browser_fixtures))]
    pub(crate) fn block_native_launch(mut self, blocked: bool) -> Self {
        self.launcher.block_native_launch = blocked;
        self
    }

    #[allow(
        dead_code,
        reason = "the live path needs bounded CDP before committing a barred launch"
    )]
    pub(crate) fn commit_barred(
        mut self,
        journal: &mut impl LaunchJournalPort,
    ) -> Result<(WindowsBarredProcess, LaunchAttestationRecord), AttestedLaunchError> {
        browser_launch::commit_barred(journal, &mut self.launcher, &self.request)
    }

    pub(crate) fn launch_to_readiness(
        mut self,
        journal: &mut impl LaunchJournalPort,
        deadline_ms: NonZeroU64,
        clock: &mut impl HandshakeClock,
        rollback: &mut impl FailedLaunchRollback,
    ) -> Result<ReadyAttestedBrowser<Released, WindowsCdpPipe>, AttestedReadinessError> {
        let ready = launch_attested_to_readiness_with_pipe(
            journal,
            &mut self.launcher,
            &self.request,
            |released| {
                released
                    .pipe
                    .take()
                    .expect("released browser owns its pipe")
            },
            deadline_ms,
            clock,
            rollback,
        )?;
        self.record_ready_writability();
        Ok(ready)
    }

    pub(crate) fn launch_automatic(
        mut self,
        journal: &mut impl LaunchJournalPort,
        attempt: &AutomaticAttempt<'_>,
        rollback: &mut impl FailedLaunchRollback,
        refusal: &Cell<Option<Refusal>>,
    ) -> Result<ReadyAttestedBrowser<Released, WindowsCdpPipe>, AttestedReadinessError> {
        let mut guarded = GuardedLauncher {
            launcher: &mut self.launcher,
            attempt,
            refusal,
        };
        let (barred, attestation) =
            browser_launch::commit_barred(journal, &mut guarded, &self.request)
                .map_err(|error| rollback_failed_launch(rollback, error))?;

        let policy = &attempt.policy;
        #[cfg(any(test, browser_fixtures))]
        if let Some(gate) = attempt.hooks.and_then(|hooks| hooks.before_resume.as_ref()) {
            gate();
        }
        // Check the held image again after journal work, while the child is
        // still suspended. This compares file identity, not a discovery result.
        let verified = policy.check().and_then(|()| {
            barred
                .executable
                .compare_spawn_image(
                    barred.process.process().as_handle(),
                    #[cfg(any(test, browser_fixtures))]
                    |observed| {
                        attempt
                            .hooks
                            .and_then(|hooks| hooks.map_final_image_id.as_deref())
                            .map_or(observed, |map| map(&barred.process, observed))
                    },
                )
                .map_err(|_| Refusal::LateMismatch)?;
            policy.check()
        });
        if let Err(reason) = verified {
            refusal.set(Some(reason));
            let error = if barred.terminate_and_reap().is_ok() {
                AttestedLaunchError::ImageAttestationFailed {
                    expected_identity: self.request.verified_executable_identity.display_identity(),
                }
            } else {
                AttestedLaunchError::TerminationOrReapFailed
            };
            return Err(rollback_failed_launch(rollback, error));
        }
        let mut process = barred.release().map_err(|_| {
            AttestedReadinessError::AttestedLaunch(AttestedLaunchError::TerminationOrReapFailed)
        })?;
        let released_at = policy.now();
        let pipe = process.pipe.take().expect("released browser owns its pipe");
        let released = ReleasedAttestedBrowser {
            observed_executable_identity_chain: attestation.executable_identity_chain.clone(),
            attestation,
            process,
            released_at,
        };
        let result = complete_pipe_handshake_until(
            released,
            pipe,
            policy.deadline(),
            &mut policy.handshake_clock(),
            rollback,
            &|| policy.cancelled(),
        );
        if let Err(LaunchReadinessError::ProfileStartupIndeterminate(failure)) = &result {
            if journal
                .finalize_startup_failure(&self.request.launch_attempt_id, failure)
                .is_err()
            {
                return Err(AttestedReadinessError::Readiness(
                    LaunchReadinessError::CleanupFailed {
                        primary: Some(failure.clone()),
                        stage: ReadinessCleanupStage::JournalFinalization,
                    },
                ));
            }
        }
        let ready = result.map_err(AttestedReadinessError::Readiness)?;
        self.record_ready_writability();
        Ok(ready)
    }

    fn record_ready_writability(&self) {
        if let VerifiedExecutableIdentity::WindowsImage(image) =
            &self.request.verified_executable_identity
        {
            record_ready_install_writability(
                image.install_writable_by_user,
                image.machine_install_bypassed,
            );
        }
    }
}

fn rollback_failed_launch(
    rollback: &mut impl FailedLaunchRollback,
    primary: AttestedLaunchError,
) -> AttestedReadinessError {
    if !matches!(primary, AttestedLaunchError::TerminationOrReapFailed)
        && rollback.rollback_attested(&primary).is_err()
    {
        AttestedReadinessError::CleanupFailed {
            primary,
            stage: ReadinessCleanupStage::Rollback,
        }
    } else {
        AttestedReadinessError::AttestedLaunch(primary)
    }
}

fn check_profile_directory(canonical: &Path, profile: &Path) -> Result<(), PlatformLaunchError> {
    let forms =
        checked_path_forms(canonical.as_os_str()).map_err(|_| PlatformLaunchError::Spawn)?;
    if canonical.as_os_str() != forms.stored() || profile.as_os_str() != forms.spawn() {
        return Err(PlatformLaunchError::Spawn);
    }
    Ok(())
}

struct Prepared {
    spawn: PreparedSpawn,
    pipe: PreparedDevToolsPipe,
    executable: PreparedExecutable,
}

struct WindowsLauncher {
    #[cfg(any(test, browser_fixtures))]
    block_native_launch: bool,
    prepared: Option<Prepared>,
    #[cfg(any(test, browser_fixtures))]
    headful_ci: bool,
    #[cfg(test)]
    quarantined: Vec<String>,
}

fn attempt_key() -> Result<NonZeroUsize, PlatformLaunchError> {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
        next.checked_add(1)
    })
    .ok()
    .and_then(NonZeroUsize::new)
    .ok_or(PlatformLaunchError::Spawn)
}

impl BarredProcessLauncher for WindowsLauncher {
    type Process = WindowsBarredProcess;

    fn spawn_barred(
        &mut self,
        request: &AttestedLaunchRequest,
    ) -> Result<Self::Process, PlatformLaunchError> {
        self.spawn(request, None)
    }
}

struct GuardedLauncher<'a> {
    launcher: &'a mut WindowsLauncher,
    attempt: &'a AutomaticAttempt<'a>,
    refusal: &'a Cell<Option<Refusal>>,
}

impl BarredProcessLauncher for GuardedLauncher<'_> {
    type Process = WindowsBarredProcess;

    fn spawn_barred(
        &mut self,
        request: &AttestedLaunchRequest,
    ) -> Result<Self::Process, PlatformLaunchError> {
        self.launcher
            .spawn(request, Some((self.attempt, self.refusal)))
    }
}

impl WindowsLauncher {
    fn spawn(
        &mut self,
        _request: &AttestedLaunchRequest,
        automatic: Option<(&AutomaticAttempt<'_>, &Cell<Option<Refusal>>)>,
    ) -> Result<WindowsBarredProcess, PlatformLaunchError> {
        let Prepared {
            spawn,
            pipe,
            executable,
        } = self.prepared.take().ok_or(PlatformLaunchError::Spawn)?;
        let attempt = attempt_key()?;
        if let Some((automatic, refusal)) = automatic {
            #[cfg(any(test, browser_fixtures))]
            if let Some(gate) = automatic
                .hooks
                .and_then(|hooks| hooks.before_creation.as_ref())
            {
                gate();
            }
            if let Err(reason) = automatic.policy.check() {
                refusal.set(Some(reason));
                return Err(PlatformLaunchError::Spawn);
            }
        }
        #[cfg(not(any(test, browser_fixtures)))]
        let spawn_result = spawn.spawn(pipe, attempt);
        #[cfg(any(test, browser_fixtures))]
        let spawn_result = {
            // Refusal fixtures still exercise preparation and cancellation,
            // but only hosted tests may cross the native creation boundary.
            assert!(
                !self.block_native_launch,
                "a browser fixture may not start native Chrome"
            );
            SPAWN_ATTEMPTS.with(|count| count.set(count.get() + 1));
            crate::test_browser::spawn_windows_barred(
                spawn,
                pipe,
                attempt,
                &_request.arguments,
                self.headful_ci,
            )
            .inspect_err(|error| {
                LAST_SPAWN_ERROR.set(Some(format!("{error} ({error:?})")));
            })
        };
        let (process, command, response) = spawn_result.map_err(|_| PlatformLaunchError::Spawn)?;
        let generation = match process.process().creation_time() {
            ProcessStartTime::Started(ticks) => {
                BrowserProcessGeneration::from_windows_filetime(process.pid(), ticks)
            }
            _ => {
                return Err(drain_failure(
                    &process,
                    PlatformLaunchError::GenerationUnreadable,
                ))
            }
        };
        let image = executable
            .compare_spawn_image(
                process.process().as_handle(),
                #[cfg(any(test, browser_fixtures))]
                std::convert::identity,
            )
            .map_err(|_| drain_failure(&process, PlatformLaunchError::WindowsImageMismatch))?;
        if let Some((automatic, refusal)) = automatic {
            if let Err(reason) = automatic.policy.check() {
                refusal.set(Some(reason));
                return Err(drain_failure(
                    &process,
                    PlatformLaunchError::WindowsImageMismatch,
                ));
            }
        }
        let chain = ExecutableIdentityChain::NoWalkPerformed {
            attestation: ExecutableIdentityRecord {
                claim: ExecutableIdentityClaim::WindowsImage {
                    publisher: executable.publisher.clone(),
                    image_sha256: executable.image_sha256,
                    volume_serial_number: image.volume_serial_number(),
                    file_id: image.file_id(),
                },
                path: Some(executable.held.paths().stored().into()),
            },
        };
        Ok(WindowsBarredProcess {
            process,
            generation,
            chain,
            executable,
            command,
            response,
        })
    }
}

pub(crate) struct WindowsBarredProcess {
    process: DevToolsProcess,
    generation: BrowserProcessGeneration,
    chain: ExecutableIdentityChain,
    executable: PreparedExecutable,
    command: OverlappedPipe,
    response: DevToolsPipeReader,
}

impl BarredLaunchProcess for WindowsBarredProcess {
    type Released = Released;

    fn generation(&self) -> BrowserProcessGeneration {
        self.generation
    }

    fn executed_image_identity(&self) -> Result<ExecutableIdentityChain, PlatformLaunchError> {
        Ok(self.chain.clone())
    }

    fn terminate_and_reap(self) -> Result<(), PlatformLaunchError> {
        drain_job(&self.process)
    }

    fn release(self) -> Result<Self::Released, PlatformLaunchError> {
        let Self {
            mut process,
            executable,
            command,
            response,
            ..
        } = self;
        #[cfg(any(test, browser_fixtures))]
        let primary_tid = process.barred_primary_thread_id().ok();
        process
            .resume()
            .map_err(|_| drain_failure(&process, PlatformLaunchError::ProcessControl))?;
        drop(executable);
        #[cfg(any(test, browser_fixtures))]
        let (command, response) = {
            RESUMES.with(|count| count.set(count.get() + 1));
            super::launch_trace::mark("resumed");
            super::launch_trace::observe_root(&process, primary_tid);
            if BREAK_RELEASED_PIPE.replace(false) {
                let (broken_command, broken_response, reader, writer) = PreparedDevToolsPipe::new()
                    .expect("private pipe for the released failure fixture")
                    .into_local_test_ends();
                drop((reader, writer));
                (broken_command, broken_response)
            } else {
                (command, response)
            }
        };
        Ok(Released {
            process,
            pipe: Some(WindowsCdpPipe::new(command, response)),
        })
    }
}

#[cfg(test)]
mod tests;
