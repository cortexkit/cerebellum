//! Windows login capture uses a private temporary registry, never the route registry.

use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use cerebellum_core::identity::AcceptedBindFacts;
use cerebellum_windows::profile_fs::private_directory_descriptor;

use crate::{
    browser::Tracker,
    browser_launch::{
        AuthorizedLaunchIntent, BrowserProcessGeneration, BrowserProcessLiveness, LaunchProfile,
        OrphanProfileCustodyFailure,
    },
    browser_launch_shared::stamped_context,
    browser_session::{
        internal_failure_reply, BrowserSessionTerminalOutcome, NavigationDriveError,
        NavigationWait, OwnedBrowserProcess, SessionCleanup,
    },
    login_capture::{
        CaptureBrowser, CaptureDriveError, CaptureEnv, CaptureFs, CaptureLaunchRefusal,
        CaptureLauncher, CaptureNavigateError, CapturePlacement, CaptureScratch, CookieHeader,
        CookieHeaderError, HostFs, ResidueEntry, SessionProbe, SignInWindow,
    },
    profile::{HeldManagedRoot, ProfileLifecycle, RootError},
    profile_custody::{GenerationObservation, ProfileCustodyKey, SupervisorGeneration},
    windows_launch::{
        data_root,
        recovery::{canonical_profile_path, CustodyLocks, WindowsOrphanProcessControl},
        teardown::{LiveProcess, WindowPresentationError},
    },
};
use serde_json::Value;

use super::{
    live::{check_automatic, LiveCleanup, ProfileScope},
    AutomaticAttempt, ChosenLaunchService, ProductionLaunchService,
};

const CONTEXT: &str = "browser.capture_login";

pub(crate) fn capture_env(deadline_ms: u64, root: Option<PathBuf>) -> CaptureEnv {
    let mut env = CaptureEnv::production_with_root(deadline_ms, root);
    env.platform_supported = true;
    env.fs = Arc::new(WindowsCaptureFs);
    env
}

pub(super) fn open_lifecycle(root: &Path) -> io::Result<ProfileLifecycle> {
    let held = checked_root(root)?;
    data_root::open_profile_root(held)
        .map(ProfileLifecycle::retain_capture_attachment_until_delete)
        .map_err(|error| io::Error::other(format!("{error:?}")))
}

fn checked_root(root: &Path) -> io::Result<HeldManagedRoot> {
    open_checked_root(root, false)
}

/// Keep the kind Windows gave a failed read or write, because a refused
/// capture tells a full disk from a missing permission by it. The other
/// variants describe what is at the path (a link, a file, another kind of
/// volume), and none of them is a missing permission.
fn root_error(error: RootError) -> io::Error {
    match error {
        RootError::Io(error) => error,
        other => io::Error::other(other),
    }
}

fn open_checked_root(root: &Path, create_missing: bool) -> io::Result<HeldManagedRoot> {
    let held = HeldManagedRoot::open_windows_for_security_read(root, create_missing)
        .map_err(root_error)?;
    let actual = held.windows_owner_and_dacl().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("read the owner and access list: {error}"),
        )
    })?;
    let expected = private_directory_descriptor()?;
    use crate::profile::windows_rebind::descriptor_parts;
    if descriptor_parts(&actual) != descriptor_parts(&expected) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(held)
}

struct WindowsCaptureFs;

#[cfg(any(test, browser_fixtures))]
pub(super) fn prepare_root_for_test(root: &Path) -> io::Result<()> {
    WindowsCaptureFs.prepare_root(root)
}

impl CaptureFs for WindowsCaptureFs {
    fn registry_manages_profile(&self) -> bool {
        true
    }

    fn prepare_root(&self, root: &Path) -> io::Result<()> {
        fn at(stage: &str, error: io::Error) -> io::Error {
            io::Error::new(error.kind(), format!("{stage}: {error}"))
        }
        let temp = root.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let temp = HeldManagedRoot::open_windows(temp, false)
            .map_err(|error| at("open the temporary parent", root_error(error)))?;
        let root = temp
            .canonical_path()
            .join(root.file_name().ok_or(io::ErrorKind::InvalidInput)?);
        // The temporary parent is already pinned. The handle-relative creator
        // gives a missing leaf the required owner and SYSTEM access list at
        // creation, without changing the access list of an existing directory.
        let held = open_checked_root(&root, true)
            .map_err(|error| at("prepare the private capture root", error))?;
        let profiles = held.canonical_path().join("profiles");
        open_checked_root(&profiles, true)
            .map_err(|error| at("prepare the private profiles directory", error))?;
        Ok(())
    }

    fn residue(&self, root: &Path) -> io::Result<Vec<ResidueEntry>> {
        let root = match checked_root(root) {
            Ok(root) => root,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let profiles = root.canonical_path().join("profiles");
        match checked_root(&profiles) {
            Ok(pinned) => HostFs.residue(pinned.canonical_path()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }

    fn create_profile_dir(&self, _: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn remove_file(&self, _: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn remove_dir_all(&self, _: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

pub(super) fn capture_id(attempt: &str) -> Option<&str> {
    let id = attempt.strip_prefix("capture-")?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')).then_some(id)
}

pub(super) fn profile_directory(root: &Path, id: &str) -> PathBuf {
    root.join("profiles").join(format!("profile-{id}"))
}

pub(super) fn count_stranded_records(
    root: Option<&Path>,
    pending: &[AuthorizedLaunchIntent],
) -> usize {
    let mut placements = pending
        .iter()
        .filter_map(|intent| {
            if intent.profile.disposition != LaunchProfile::Capture {
                return None;
            }
            let id = capture_id(&intent.launch_attempt_id)?;
            Some((id, canonical_profile_path(intent).ok()?))
        })
        .peekable();
    if placements.peek().is_none() {
        return 0;
    }
    // Only the current root is inspected. A journal path is evidence to
    // compare, never a path for the diagnostic to open.
    let root = root.and_then(|path| checked_root(path).ok());
    placements
        .filter(|(id, directory)| {
            root.as_ref()
                .is_none_or(|root| profile_directory(root.canonical_path(), id) != *directory)
        })
        .count()
}

pub(super) fn custody_key(project: &str, conversation: &str, attempt: &str) -> ProfileCustodyKey {
    // The key is installed only under the capture registry's private root.
    ProfileCustodyKey::disposable_route(project, conversation, attempt)
}

struct RecoveryTarget {
    lifecycle: ProfileLifecycle,
    locks: CustodyLocks,
    directory: PathBuf,
    key: ProfileCustodyKey,
    supervisor: SupervisorGeneration,
}

fn recovery_target(
    root: Option<&Path>,
    intent: &AuthorizedLaunchIntent,
) -> Result<RecoveryTarget, OrphanProfileCustodyFailure> {
    let id = capture_id(&intent.launch_attempt_id).ok_or(OrphanProfileCustodyFailure)?;
    let lifecycle = open_lifecycle(root.ok_or(OrphanProfileCustodyFailure)?)
        .map_err(|_| OrphanProfileCustodyFailure)?;
    let root = lifecycle.registry().root().canonical_path();
    let directory = canonical_profile_path(intent)?;
    if profile_directory(root, id) != directory {
        return Err(OrphanProfileCustodyFailure);
    }
    let locks = CustodyLocks::open_filesystem(root).map_err(|_| OrphanProfileCustodyFailure)?;
    let key = custody_key(
        &intent.route.agent_project_id,
        &intent.route.conversation_key,
        &intent.launch_attempt_id,
    );
    Ok(RecoveryTarget {
        lifecycle,
        locks,
        directory,
        key,
        supervisor: intent
            .supervisor_generation
            .ok_or(OrphanProfileCustodyFailure)?,
    })
}

pub(super) fn recover_process(
    root: Option<&Path>,
    intent: &AuthorizedLaunchIntent,
    generation: BrowserProcessGeneration,
    control: &WindowsOrphanProcessControl,
) -> bool {
    match control.observe_generation(generation) {
        GenerationObservation::Absent => return true,
        GenerationObservation::StartTime { .. } => {}
        _ => return false,
    }
    let Ok(target) = recovery_target(root, intent) else {
        return false;
    };
    target
        .locks
        .with_dead_windows_holder(
            &target.key,
            &intent.holder_id,
            target.supervisor,
            &target.directory,
            || {
                control
                    .terminate_and_reap(&intent.verified_executable_identity, generation)
                    .is_ok()
            },
        )
        .unwrap_or(false)
}

pub(super) fn recover_profile(
    root: Option<&Path>,
    intent: &AuthorizedLaunchIntent,
) -> Result<(), OrphanProfileCustodyFailure> {
    let mut target = recovery_target(root, intent)?;
    target
        .locks
        .release_recovered_windows_with(
            &target.key,
            &intent.holder_id,
            target.supervisor,
            &target.directory,
            |still_gone| {
                target
                    .lifecycle
                    .delete_recovered_windows_capture(
                        &target.directory,
                        &intent.profile.profile_uuid,
                        &intent.holder_id,
                        &intent.launch_attempt_id,
                        target.supervisor,
                        still_gone,
                    )
                    .is_ok()
            },
        )
        .map_err(|_| OrphanProfileCustodyFailure)?;
    // A missing claim is idempotent only if the profile is already absent.
    match fs::symlink_metadata(&target.directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(OrphanProfileCustodyFailure),
    }
}

impl CaptureLauncher for ProductionLaunchService {
    fn preflight_capture(&self) -> Result<(), Value> {
        self.require_launch_session().map_err(|refusal| {
            // Capture's reply schema names the same refusal reason `reason`,
            // while ordinary launch calls it `reason_code`.
            serde_json::json!({"reason": refusal["reason_code"], "remedy": refusal["remedy"]})
        })
    }

    fn launch_capture(
        &self,
        accepted: &AcceptedBindFacts,
        attempt: &str,
        placement: &CapturePlacement,
    ) -> Result<Box<dyn CaptureBrowser>, CaptureLaunchRefusal> {
        self.start_capture(accepted, attempt, placement, None)
            .map_err(|refusal| CaptureLaunchRefusal::from_launch(&refusal))
    }
}

impl CaptureLauncher for ChosenLaunchService {
    fn preflight_capture(&self) -> Result<(), Value> {
        self.service.preflight_capture()
    }

    fn launch_capture(
        &self,
        accepted: &AcceptedBindFacts,
        attempt: &str,
        placement: &CapturePlacement,
    ) -> Result<Box<dyn CaptureBrowser>, CaptureLaunchRefusal> {
        self.launch_capture_cancellable(accepted, attempt, placement, &|| false)
            .map_err(|(refusal, _)| refusal)
    }

    fn launch_capture_cancellable(
        &self,
        accepted: &AcceptedBindFacts,
        attempt: &str,
        placement: &CapturePlacement,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Box<dyn CaptureBrowser>, (CaptureLaunchRefusal, CaptureScratch)> {
        self.service
            .start_capture(
                accepted,
                attempt,
                placement,
                self.attempt(cancelled).as_ref(),
            )
            .map_err(|refusal| {
                let scratch = if refusal["outcome"] == "cleanup_failure" {
                    self.scratch_on_unproven_cleanup()
                } else {
                    CaptureScratch::Dispose
                };
                (CaptureLaunchRefusal::from_launch(&refusal), scratch)
            })
    }

    fn scratch_on_unproven_cleanup(&self) -> CaptureScratch {
        if matches!(
            self.choice,
            crate::browser_choice::BrowserChoice::Automatic { .. }
        ) {
            CaptureScratch::Retain
        } else {
            CaptureScratch::Dispose
        }
    }
}

impl ProductionLaunchService {
    pub(crate) fn capture_root(&self) -> Option<PathBuf> {
        self.capture_root.clone()
    }

    fn start_capture(
        &self,
        accepted: &AcceptedBindFacts,
        attempt: &str,
        placement: &CapturePlacement,
        automatic: Option<&AutomaticAttempt<'_>>,
    ) -> Result<Box<dyn CaptureBrowser>, Value> {
        #[cfg(any(test, browser_fixtures))]
        let _trace = crate::windows_launch::launch_trace::setup_trace(
            self._test_trace.lock().unwrap().clone(),
        );
        let invalid = || internal_failure_reply("capture_profile_path");
        let id = capture_id(attempt).ok_or_else(invalid)?;
        let root = self.capture_root.as_deref().ok_or_else(invalid)?;
        if root != placement.root() || profile_directory(root, id) != placement.profile_directory()
        {
            return Err(invalid());
        }
        let state = self
            .startup
            .as_ref()
            .map_err(|_| internal_failure_reply("startup_recovery"))?;
        let image = self.resolve_executable(automatic)?;
        let context = stamped_context(accepted)
            .map_err(|_| internal_failure_reply("capture_profile_path"))?;
        state
            .with_journal(|journal| {
                check_automatic(automatic)?;
                let lifecycle = open_lifecycle(root).map_err(|_| invalid())?;
                let _held_parent = checked_root(
                    &lifecycle
                        .registry()
                        .root()
                        .canonical_path()
                        .join("profiles"),
                )
                .map_err(|_| invalid())?;
                let expected = profile_directory(lifecycle.registry().root().canonical_path(), id);
                let key = custody_key(
                    context.agent_project_id(),
                    context.conversation_key(),
                    attempt,
                );
                let profile = self.take_bound_profile(
                    state,
                    journal,
                    accepted,
                    attempt,
                    ProfileScope {
                        lifecycle,
                        key,
                        context: &context,
                        capture_id: Some(id),
                        automatic,
                    },
                )?;
                if profile.directory() != expected {
                    return Err(self.rollback_before_ready(state, profile, invalid()));
                }
                let (ready, cleanup) =
                    self.launch_held(state, journal, image, accepted, attempt, profile)?;
                Ok(Box::new(WindowsCaptureBrowser {
                    process: Some(LiveProcess::new(ready)),
                    cleanup: Some(cleanup),
                    grace: Duration::from_millis(self.config.termination_grace_period_ms),
                }) as Box<dyn CaptureBrowser>)
            })
            .map_err(|_| internal_failure_reply("launch_journal"))?
    }
}

fn drive<T>(result: Result<T, NavigationDriveError>) -> Result<T, CaptureDriveError> {
    result.map_err(Into::into)
}

struct WindowsCaptureBrowser {
    process: Option<LiveProcess>,
    cleanup: Option<LiveCleanup>,
    grace: Duration,
}

impl WindowsCaptureBrowser {
    fn process(&mut self) -> Result<&mut LiveProcess, CaptureDriveError> {
        self.process.as_mut().ok_or(CaptureDriveError::BrowserEnded)
    }
}

impl CaptureBrowser for WindowsCaptureBrowser {
    fn navigate(&mut self, url: &str, deadline_ms: u64) -> Result<(), CaptureNavigateError> {
        self.process
            .as_mut()
            .ok_or(CaptureNavigateError::BrowserEnded)?
            .navigate(
                CONTEXT,
                url,
                NavigationWait::None,
                deadline_ms,
                &mut Tracker::default(),
            )
            .map_err(Into::into)
    }

    fn present(&mut self, deadline_ms: u64) -> Result<SignInWindow, CaptureDriveError> {
        match self.process()?.present_window(CONTEXT, deadline_ms) {
            Ok(()) => Ok(SignInWindow::InFront),
            Err(WindowPresentationError::ForegroundDenied) => Ok(SignInWindow::BehindOtherWindows),
            Err(WindowPresentationError::Navigation(error)) => Err(error.into()),
        }
    }

    fn main_frame_url(&mut self, deadline_ms: u64) -> Result<String, CaptureDriveError> {
        drive(self.process()?.main_frame_url(CONTEXT, deadline_ms))
    }

    fn has_credential_field(&mut self, deadline_ms: u64) -> Result<bool, CaptureDriveError> {
        drive(self.process()?.has_credential_field(CONTEXT, deadline_ms))
    }

    fn cookie_names_for_origin(
        &mut self,
        origin: &str,
        deadline_ms: u64,
    ) -> Result<BTreeSet<String>, CaptureDriveError> {
        drive(
            self.process()?
                .cookie_names_for_origin(CONTEXT, origin, deadline_ms),
        )
    }

    fn cookie_request_header(
        &mut self,
        url: &str,
        deadline_ms: u64,
    ) -> Result<Result<CookieHeader, CookieHeaderError>, CaptureDriveError> {
        drive(
            self.process()?
                .capture_driver()
                .cookie_request_header_for_url(CONTEXT, url, deadline_ms),
        )
    }

    fn verify_session(
        &mut self,
        url: &str,
        deadline_ms: u64,
    ) -> Result<SessionProbe, CaptureDriveError> {
        drive(
            self.process()?
                .capture_driver()
                .load_in_background_tab(url, deadline_ms),
        )
    }

    fn has_open_tab(&mut self, deadline_ms: u64) -> Result<bool, CaptureDriveError> {
        drive(self.process()?.capture_driver().has_open_tab(deadline_ms))
    }

    fn liveness(&mut self) -> BrowserProcessLiveness {
        match &self.process {
            None => BrowserProcessLiveness::Gone,
            Some(process) if process.generation_gone() => BrowserProcessLiveness::Gone,
            Some(process) if process.generation_matches() => BrowserProcessLiveness::Live,
            Some(_) => BrowserProcessLiveness::Unreadable,
        }
    }

    fn close(&mut self) -> Result<(), CaptureDriveError> {
        let Some(mut process) = self.process.take() else {
            return if self.cleanup.is_none() {
                Ok(())
            } else {
                Err(CaptureDriveError::StepFailed)
            };
        };
        if let Ok(remaining) = process.request_graceful_termination_with_budget(self.grace) {
            let _ = process.wait_for_exit(remaining);
        }
        process
            .wait_until_reaped()
            .map_err(|_| CaptureDriveError::StepFailed)?;
        // The capture itself is the sole CDP owner. Closing both pipe ends
        // here is its completion boundary, before releasing the profile.
        drop(process);
        let cleanup = self.cleanup.as_mut().ok_or(CaptureDriveError::StepFailed)?;
        cleanup.set_terminal_outcome(BrowserSessionTerminalOutcome::Closed);
        cleanup
            .after_reap()
            .map_err(|_| CaptureDriveError::StepFailed)?;
        self.cleanup = None;
        Ok(())
    }
}

impl Drop for WindowsCaptureBrowser {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
#[path = "capture/recovery_tests.rs"]
mod recovery_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_capture_temp_root_refuses_inherited_acl_and_reparse_parent() {
        let scratch = cortexkit_test_support::ScratchDir::new("windows-capture-root");
        let temp = scratch.join("Temp");
        fs::create_dir(&temp).unwrap();
        let root = temp.join(crate::login_capture::CAPTURE_ROOT_NAME);
        fs::create_dir(&root).unwrap();
        assert!(
            WindowsCaptureFs.prepare_root(&root).is_err(),
            "an existing root needs an explicit protected DACL"
        );
        fs::remove_dir(&root).unwrap();
        let canonical_root = fs::canonicalize(&temp)
            .unwrap()
            .join(crate::login_capture::CAPTURE_ROOT_NAME);
        cerebellum_core::private_fs::create_dir(&canonical_root)
            .expect("create a protected user-only fixture without a SYSTEM entry");
        assert!(
            WindowsCaptureFs.prepare_root(&root).is_err(),
            "a protected access list without the SYSTEM entry is not the capture access list"
        );
        fs::remove_dir(&root).unwrap();
        WindowsCaptureFs
            .prepare_root(&root)
            .expect("create and validate the protected capture layout");
        let lifecycle = open_lifecycle(&root).expect("open the protected capture registry");
        assert_eq!(
            lifecycle.registry().root().canonical_path(),
            fs::canonicalize(&root).unwrap()
        );
        drop(lifecycle);
        let profiles = root.join("profiles");
        fs::remove_dir(&profiles).unwrap();
        fs::create_dir(&profiles).unwrap();
        assert!(
            WindowsCaptureFs.prepare_root(&root).is_err(),
            "an existing profiles parent must also be private"
        );
        let redirected = scratch.join("redirected");
        std::os::windows::fs::symlink_dir(&temp, &redirected).unwrap();
        assert!(WindowsCaptureFs
            .prepare_root(&redirected.join("never-created"))
            .is_err());
        assert!(!temp.join("never-created").exists());
        fs::remove_dir(&redirected).unwrap();
    }
}
