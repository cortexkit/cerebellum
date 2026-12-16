use std::future::Future;
use std::io::ErrorKind;
use std::num::NonZeroU64;
use std::os::raw::c_int;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{mpsc, Arc};

use cerebellum_core::identity::AcceptedBindFacts;
use cerebellum_macos::{ExecutedImageIdentity, ProcessControlError, ProcessGeneration, SpawnError};
use serde_json::json;

use super::super::{
    capture_launch_refusal, map_readiness_error, path_bytes, NoCaptureRollback, SystemLaunchClock,
};
use super::{
    accepted, journal, run_approved_for_launch_test, Fixture, InMemoryJournalStorage, MARKER,
};
use crate::browser_launch::macos_process::native_fixture::{NativeCall, NativeOutcome};
use crate::browser_launch::{
    AttestedLaunchRequest, LaunchProfile, LaunchProfileIdentity, LaunchRouteIdentity,
    MacOsProcessLauncher, PreSpawnIdentityVerification, VerifiedExecutableIdentity,
};
use crate::browser_launch_readiness::{launch_attested_to_readiness_with_pipe, UnixCdpPipe};
use crate::login_capture::test_support::{self, Events, FakeEntry, FakeFs};
use crate::login_capture::{
    CaptureBrowser, CaptureLaunchRefusal, CaptureLauncher, CapturePlacement, CaptureScratch,
};
use crate::test_support::HANG_GUARD;

const SIGNING_ID: &str = "fixture.browser";
const CDHASH: &str = "1212121212121212121212121212121212121212";
const MARKER_CONTENT: &[u8] = b"synthetic";
/// `ENOENT` on macOS, as a spawn that found no executable reports it.
const SYNTHETIC_SPAWN_ENOENT: c_int = 2;

/// Runs every capture through the production macOS launcher, whose platform
/// calls answer with `outcome` for a synthetic child and report themselves to
/// the fixture's event log as `native_<call>`.
struct CaptureFixtureLauncher {
    outcome: NativeOutcome,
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
        let events = self.events.clone();
        let mut launcher = MacOsProcessLauncher::with_native_outcome(
            self.outcome.clone(),
            Arc::new(move |call: NativeCall| {
                events.push(match call {
                    NativeCall::Spawn => "native_spawn",
                    NativeCall::Release => "native_release",
                    NativeCall::Terminate => "native_terminate",
                })
            }),
        );
        let result = launch_attested_to_readiness_with_pipe(
            &mut journal(InMemoryJournalStorage::new()),
            &mut launcher,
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

fn fixture_with_outcome(outcome: NativeOutcome) -> Fixture {
    let fixture = test_support::fixture();
    fixture
        .module
        .set_launcher(Arc::new(CaptureFixtureLauncher {
            outcome,
            fs: fixture.fs.clone(),
            events: fixture.events.clone(),
        }));
    fixture
}

/// A suspended child whose image matches the request, so the launch reaches
/// release, and whose release then fails with `release_error`.
fn release_fails(release_error: ProcessControlError) -> NativeOutcome {
    NativeOutcome::ReleaseFails {
        generation: ProcessGeneration {
            pid: 123,
            start_time_micros: 1,
        },
        image: ExecutedImageIdentity {
            signing_identifier: SIGNING_ID.into(),
            unique_code_hash: CDHASH.into(),
        },
        release_error,
    }
}

/// Run a whole test, retries included, on its own thread and runtime, and fail
/// it if it has not finished within `HANG_GUARD` of real time. A body that
/// overruns is abandoned, not joined, and its runtime is dropped on its own
/// thread, so a stuck launch cannot hang the test while the runtime shuts down.
fn with_watchdog<F, Fut>(body: F)
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = ()>,
{
    let (report, finished) = mpsc::channel();
    std::thread::Builder::new()
        .name("capture-native-failure-test".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build the test runtime");
            let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| runtime.block_on(body())));
            let _ = report.send(outcome);
        })
        .expect("start the test thread");
    match finished.recv_timeout(HANG_GUARD) {
        Ok(Ok(())) => {}
        Ok(Err(panic)) => std::panic::resume_unwind(panic),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            panic!("the capture test did not finish within {HANG_GUARD:?}")
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("the capture test thread ended without reporting")
        }
    }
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

async fn assert_profile_retained(outcome: NativeOutcome, native_actions: &[&str]) {
    let fixture = fixture_with_outcome(outcome);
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

#[test]
fn native_spawn_cleanup_unproven_keeps_capture_scratch() {
    with_watchdog(|| {
        assert_profile_retained(
            NativeOutcome::SpawnFails(SpawnError::TerminationUnproven),
            &["native_spawn"],
        )
    });
}

#[test]
fn native_release_reap_timeout_keeps_capture_scratch() {
    with_watchdog(|| {
        assert_profile_retained(
            release_fails(ProcessControlError::Reap(ErrorKind::TimedOut)),
            &["native_spawn", "native_release"],
        )
    });
}

#[test]
fn ordinary_native_spawn_failure_disposes_capture_scratch() {
    with_watchdog(|| async {
        let fixture = fixture_with_outcome(NativeOutcome::SpawnFails(SpawnError::Spawn(
            SYNTHETIC_SPAWN_ENOENT,
        )));
        let capture = run_approved_for_launch_test(&fixture.module, &accepted(), || false).await;
        assert_eq!(capture.reply["outcome"], "capture_launch_failed");
        assert_eq!(capture.reply["stage"], "readiness_error_mapping");
        assert_eq!(capture.journal.outcome, "refused:capture_launch_failed");
        assert_eq!(capture.journal.deletion_succeeded, Some(true));
        assert_eq!(fixture.fs.profile_delete_attempts.load(SeqCst), 1);
        assert!(fixture.fs.contents().is_empty());
        assert_no_follow_on_actions(&fixture, &["native_spawn"]);
    });
}
