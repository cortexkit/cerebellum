use std::io::ErrorKind;
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::Arc;

use cerebellum_core::identity::AcceptedBindFacts;
use cerebellum_macos::{ProcessControlError, ReleasedChild, SpawnError};
use serde_json::json;

use super::super::{
    capture_launch_refusal, map_readiness_error, path_bytes, NoCaptureRollback, SystemLaunchClock,
};
use super::{
    accepted, journal, run_approved_for_launch_test, Fixture, InMemoryJournalStorage, MARKER,
};
use crate::browser_launch::macos_process::{map_release_error, map_spawn_error};
use crate::browser_launch::{
    AttestedLaunchRequest, BarredLaunchProcess, BarredProcessLauncher, BrowserProcessGeneration,
    ExecutableIdentityChain, ExecutableIdentityClaim, ExecutableIdentityRecord, LaunchProfile,
    LaunchProfileIdentity, LaunchRouteIdentity, PlatformLaunchError, PreSpawnIdentityVerification,
    VerifiedExecutableIdentity,
};
use crate::browser_launch_readiness::{launch_attested_to_readiness_with_pipe, UnixCdpPipe};
use crate::login_capture::test_support::{self, Events, FakeEntry, FakeFs};
use crate::login_capture::{
    CaptureBrowser, CaptureLaunchRefusal, CaptureLauncher, CapturePlacement, CaptureScratch,
};

const SIGNING_ID: &str = "fixture.browser";
const CDHASH: &str = "1212121212121212121212121212121212121212";
const MARKER_CONTENT: &[u8] = b"synthetic";

enum NativeFailure {
    Spawn(SpawnError),
    Release(ProcessControlError),
}

struct CaptureFixtureLauncher {
    failure: NativeFailure,
    fs: Arc<FakeFs>,
    events: Events,
}

impl CaptureLauncher for CaptureFixtureLauncher {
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
        _: &dyn Fn() -> bool,
    ) -> Result<Box<dyn CaptureBrowser>, (CaptureLaunchRefusal, CaptureScratch)> {
        self.fs.plant(
            &placement.profile_directory().join(MARKER),
            FakeEntry::File(MARKER_CONTENT.to_vec()),
        );
        let request = AttestedLaunchRequest {
            launch_attempt_id: attempt.into(),
            holder_id: attempt.into(),
            route: LaunchRouteIdentity {
                principal: "direct:fixture".into(),
                conversation_key: accepted.identity.conversation_key.clone(),
                agent_project_id: accepted.identity.agent_project_id.clone(),
                session_kind: accepted.identity.session_kind,
            },
            profile: LaunchProfileIdentity {
                profile_uuid: placement
                    .creation_stamp()
                    .expect("fixture profile stamp")
                    .into(),
                canonical_profile_path: path_bytes(placement.profile_directory()),
                disposition: LaunchProfile::Capture,
            },
            executable: "/synthetic/Browser".into(),
            arguments: vec![],
            environment: vec![],
            verified_executable_identity: VerifiedExecutableIdentity::CodeSignedFile {
                signing_identifier: SIGNING_ID.into(),
                slice_code_hashes: [CDHASH.into()].into(),
            },
            pre_spawn_identity_verification: PreSpawnIdentityVerification::Established,
        };
        let result = launch_attested_to_readiness_with_pipe(
            &mut journal(InMemoryJournalStorage::new()),
            &mut NativeLauncher(self),
            &request,
            |_| -> UnixCdpPipe { panic!("a failed launch must not start a CDP handshake") },
            NonZeroU64::new(1_000).unwrap(),
            &mut SystemLaunchClock,
            &mut NoCaptureRollback,
        );
        let Err(error) = result else {
            panic!("a native launch failure must not yield a ready browser");
        };
        Err(capture_launch_refusal(&map_readiness_error(error)))
    }
}

/// Supply native outcomes and matching image facts without owning a child.
/// Failures use the explicit macOS launcher's native error conversions.
struct NativeLauncher<'a>(&'a CaptureFixtureLauncher);

impl<'a> BarredProcessLauncher for NativeLauncher<'a> {
    type Process = BarredFixture<'a>;

    fn spawn_barred(
        &mut self,
        request: &AttestedLaunchRequest,
    ) -> Result<Self::Process, PlatformLaunchError> {
        self.0.events.push("native_spawn");
        match &self.0.failure {
            NativeFailure::Spawn(error) => Err(map_spawn_error(error.clone())),
            NativeFailure::Release(error) => Ok(BarredFixture {
                executable: request.executable.clone(),
                error: error.clone(),
                events: &self.0.events,
            }),
        }
    }
}

struct BarredFixture<'a> {
    executable: PathBuf,
    error: ProcessControlError,
    events: &'a Events,
}

impl BarredLaunchProcess for BarredFixture<'_> {
    type Released = ReleasedChild;

    fn generation(&self) -> BrowserProcessGeneration {
        BrowserProcessGeneration {
            pid: 123,
            start_time_micros: 1,
            boot_id: None,
        }
    }

    fn executed_image_identity(&self) -> Result<ExecutableIdentityChain, PlatformLaunchError> {
        Ok(ExecutableIdentityChain::NoWalkPerformed {
            attestation: ExecutableIdentityRecord {
                claim: ExecutableIdentityClaim::CodeSigned {
                    signing_identifier: SIGNING_ID.into(),
                    unique_code_hash: CDHASH.into(),
                },
                path: Some(self.executable.clone()),
            },
        })
    }

    fn terminate_and_reap(self) -> Result<(), PlatformLaunchError> {
        panic!("the matching fixture image must reach release, not terminate")
    }

    fn release(self) -> Result<Self::Released, PlatformLaunchError> {
        self.events.push("native_release");
        Err(map_release_error(self.error))
    }
}

fn fixture_with_failure(failure: NativeFailure) -> Fixture {
    let fixture = test_support::fixture();
    fixture
        .module
        .set_launcher(Arc::new(CaptureFixtureLauncher {
            failure,
            fs: fixture.fs.clone(),
            events: fixture.events.clone(),
        }));
    fixture
}

fn assert_no_follow_on_actions(fixture: &Fixture, native_actions: &[&str]) {
    let events = fixture.events.snapshot();
    assert_eq!(
        events
            .iter()
            .map(String::as_str)
            .filter(|event| event.starts_with("native_"))
            .collect::<Vec<_>>(),
        native_actions
    );
    for action in [
        "navigate:",
        "present",
        "cookie_",
        "verify:",
        "browser_closed",
    ] {
        assert!(!fixture.events.contains_prefix(action), "{events:?}");
    }
    assert_eq!(fixture.vault.opens.load(SeqCst), 0);
    assert_eq!(fixture.vault.calls(), 0);
}

async fn assert_profile_retained(failure: NativeFailure, native_actions: &[&str]) {
    let fixture = fixture_with_failure(failure);
    let facts = accepted();
    let capture = run_approved_for_launch_test(&fixture.module, &facts, || false).await;
    assert_eq!(capture.reply["outcome"], "capture_launch_failed");
    assert_eq!(capture.reply["stage"], "reap", "{}", capture.reply);
    assert_eq!(capture.journal.outcome, "refused:capture_launch_failed");
    assert_eq!(capture.journal.deletion_succeeded, Some(false));
    assert_eq!(fixture.fs.profile_delete_attempts.load(SeqCst), 0);
    assert_no_follow_on_actions(&fixture, native_actions);

    let files = fixture.fs.files();
    let [(marker, bytes)] = files.as_slice() else {
        panic!("expected one retained marker, got {files:?}");
    };
    assert_eq!(marker.file_name().unwrap(), MARKER);
    assert_eq!(bytes.as_slice(), MARKER_CONTENT);
    let directory = marker.parent().unwrap();

    // The retry must acquire the slot and read evidence for the retained
    // profile, but unreadable evidence cannot establish that it is unused.
    assert!(fixture.evidence.use_reads.lock().unwrap().is_empty());
    *fixture.evidence.profile_use.lock().unwrap() = None;
    let retry = run_approved_for_launch_test(&fixture.module, &facts, || false).await;
    assert_eq!(
        retry.reply,
        json!({
            "outcome": "capture_residue_present",
            "path": directory.display().to_string(),
            "remedy": "The previous sign-in may still be open. Close its Chrome window before trying again.",
        })
    );
    assert_eq!(
        *fixture.evidence.use_reads.lock().unwrap(),
        [directory.to_path_buf()]
    );
    assert_eq!(fixture.fs.profile_delete_attempts.load(SeqCst), 0);
    assert_eq!(fixture.fs.files(), files);
    assert_no_follow_on_actions(&fixture, native_actions);
}

#[tokio::test]
async fn native_spawn_cleanup_unproven_keeps_capture_scratch() {
    assert_profile_retained(
        NativeFailure::Spawn(SpawnError::TerminationUnproven),
        &["native_spawn"],
    )
    .await;
}

#[tokio::test]
async fn native_release_reap_timeout_keeps_capture_scratch() {
    assert_profile_retained(
        NativeFailure::Release(ProcessControlError::Reap(ErrorKind::TimedOut)),
        &["native_spawn", "native_release"],
    )
    .await;
}

#[tokio::test]
async fn ordinary_native_spawn_failure_disposes_capture_scratch() {
    let fixture = fixture_with_failure(NativeFailure::Spawn(SpawnError::Spawn(libc::ENOENT)));
    let capture = run_approved_for_launch_test(&fixture.module, &accepted(), || false).await;
    assert_eq!(capture.reply["outcome"], "capture_launch_failed");
    assert_eq!(capture.reply["stage"], "readiness_error_mapping");
    assert_eq!(capture.journal.outcome, "refused:capture_launch_failed");
    assert_eq!(capture.journal.deletion_succeeded, Some(true));
    assert_eq!(fixture.fs.profile_delete_attempts.load(SeqCst), 1);
    assert!(fixture.fs.contents().is_empty());
    assert_no_follow_on_actions(&fixture, &["native_spawn"]);
}
