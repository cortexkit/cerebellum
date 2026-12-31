use super::*;
use crate::browser_config::BrowserConfig;
use crate::browser_launch::WindowsRecoveryBasis;
use crate::browser_launch_readiness::{
    LaunchReadinessError, ProfileStartupIndeterminate, ReadinessCleanupStage, SystemHandshakeClock,
};
use crate::browser_launch_service::ProductionLaunchService;
use crate::browser_session::{
    BrowserSessionTerminalOutcome, CleanupStage, LaunchSlot, SessionCleanup, SessionCleanupOutcome,
};
use crate::launch_recovery::{
    ClearFailure, ClearPreview, ProcessReading, ProfileEvidence, SingletonLockReading,
};
use crate::profile_custody::{
    ProfileCustodyAcquisition, ProfileCustodyClaim, ProfileCustodyKey, ProfileCustodyRelease,
};
use crate::windows_launch::recovery::CustodyLocks;
use crate::windows_launch::teardown::test_hooks::{
    without_accounting, LiveTimeoutFixture, LIVE_TIMEOUT_FIXTURE, LIVE_TRACE,
};
use cerebellum_core::clock::{MonoInstant, MonotonicClock};
use cerebellum_core::journal::{LifecycleState, TerminalKind};
use cerebellum_windows::profile_fs::HeldProfile;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

const PROJECT: &str = "fixture-project";
const ATTEMPT: &str = "fixture-attempt";
const WAIT: Duration = Duration::from_secs(20);

type Journal = DurableLaunchJournal<FilesystemJournalStorage>;

fn open_journal(home: &Path) -> Journal {
    DurableLaunchJournal::open(
        launch_journal_config(),
        FilesystemJournalStorage::new(journal_path(home)),
    )
    .unwrap()
}

fn config(chrome: bool) -> BrowserConfig {
    let mut config = short_test_browser_config();
    config.launch_handshake_deadline_ms = 10_000;
    config.termination_grace_period_ms = 1_000;
    if chrome {
        config.executable_path = Some(
            std::env::var_os("CK_WINDOWS_BROWSER_CHROME")
                .expect("installed Chrome fixture")
                .into(),
        );
    }
    config
}

struct TestPlane {
    sessions: crate::browser_session::BrowserSessions,
    profiles: crate::profile::managed::Profiles,
}

fn open_plane(home: &Path, config: &BrowserConfig) -> (TestPlane, Arc<ProductionLaunchService>) {
    let service = Arc::new(
        ProductionLaunchService::open_test_root(
            config.clone(),
            home,
            DiscoveryRoots::new(None, None, None),
            std::env::vars_os().collect(),
        )
        .unwrap(),
    );
    let profiles = crate::profile::managed::Profiles::new().with_isolated_storage(true);
    service.publish_recovery(&profiles.launch_recovery_registry());
    (
        TestPlane {
            sessions: crate::browser_session::BrowserSessions::default(),
            profiles,
        },
        service,
    )
}

struct Reservation {
    locks: CustodyLocks,
    claim: ProfileCustodyClaim,
    profile: HeldProfile,
}

fn acquire(home: &Path) -> Reservation {
    let lifecycle = crate::windows_launch::data_root::open_at_data_home(home)
        .unwrap()
        .unwrap();
    let root = lifecycle.registry().root().canonical_path();
    let mut locks = CustodyLocks::open_filesystem(root).unwrap();
    let holder = locks.mint_holder().unwrap();
    let ProfileCustodyAcquisition::Acquired(mut claim) = locks
        .acquire_windows(ProfileCustodyKey::durable(PROJECT), holder, || {
            Ok(open_journal(home))
        })
        .unwrap()
    else {
        panic!("durable profile is not available")
    };
    let held_root = HeldRoot::open(root, false, |expected, actual| {
        expected
            .eq_ignore_ascii_case(actual)
            .then_some(())
            .ok_or(OpenError::Unstable)
    })
    .unwrap();
    let profile = if root.join("fixture-profile").exists() {
        held_root
            .open_profile(Path::new("fixture-profile"))
            .unwrap()
    } else {
        held_root
            .create_profile(Path::new("fixture-profile"))
            .unwrap()
    };
    locks
        .bind_profile_directory(&mut claim, profile.path())
        .unwrap();
    Reservation {
        locks,
        claim,
        profile,
    }
}

fn prepare(
    service: &ProductionLaunchService,
    reservation: &Reservation,
    attempt: &str,
) -> PreparedWindowsLaunch {
    prepare_with_image(
        service,
        service.prepare_executable().unwrap(),
        reservation,
        attempt,
    )
}

fn prepare_with_image(
    service: &ProductionLaunchService,
    executable: PreparedExecutable,
    reservation: &Reservation,
    attempt: &str,
) -> PreparedWindowsLaunch {
    let path = reservation.profile.path();
    let forms = checked_path_forms(path.as_os_str()).unwrap();
    service
        .prepare_barred(
            executable,
            ProfileLaunchInput {
                route: LaunchRouteIdentity {
                    principal: "fixture".into(),
                    conversation_key: "fixture-conversation".into(),
                    agent_project_id: PROJECT.into(),
                    session_kind: SessionKind::Primary,
                },
                profile: LaunchProfileIdentity {
                    profile_uuid: "fixture-profile".into(),
                    canonical_profile_path: Vec::new(),
                    disposition: LaunchProfile::Registry(ProfileDisposition::Durable),
                },
                canonical_directory: path.to_path_buf(),
                profile_directory: PathBuf::from(forms.spawn()),
                attempt_id: attempt.into(),
                holder_id: reservation.claim.holder_id().as_str().into(),
                supervisor: current_supervisor_generation().unwrap(),
            },
        )
        .unwrap()
}

fn held_test_image(path: &Path) -> PreparedExecutable {
    use crate::windows_launch::discovery::VerifiedSignature;
    // Windows TEMP can contain an 8.3 alias. Use the test copy's final name so
    // the production identity walk can compare it without relaxing the check.
    let path = fs::canonicalize(path).expect("resolve the copied test executable's final path");
    let held = cerebellum_windows::identity::HeldExecutable::open(&path).unwrap();
    let image_id = cerebellum_windows::file_identity(held.image()).unwrap();
    // The fixture supplies the pre-spawn identity claim. The production
    // suspended launcher still reads the actual mapped image and compares it.
    PreparedExecutable {
        held,
        publisher: "test executable".into(),
        signature: VerifiedSignature {
            root_sha256: [0; 32],
            revocation: Revocation::Checked,
        },
        image_sha256: [0; 32],
        image_id,
        token_elevated: false,
        install_writable_by_user: InstallWritability::Unknown,
        machine_install_bypassed: false,
        skipped: Vec::new(),
    }
}

struct RetainedRollback<'a> {
    reservation: &'a mut Reservation,
    calls: usize,
}

impl FailedLaunchRollback for RetainedRollback<'_> {
    fn rollback(&mut self, _: &ProfileStartupIndeterminate) -> Result<(), PlatformLaunchError> {
        self.calls += 1;
        let result = self
            .reservation
            .locks
            .release_exact(&self.reservation.claim);
        assert!(matches!(result, Ok(ProfileCustodyRelease::Released)));
        Ok(())
    }

    fn rollback_attested(&mut self, _: &AttestedLaunchError) -> Result<(), PlatformLaunchError> {
        self.calls += 1;
        let result = self
            .reservation
            .locks
            .release_exact(&self.reservation.claim);
        assert!(matches!(result, Ok(ProfileCustodyRelease::Released)));
        Ok(())
    }
}

fn assert_pending(home: &Path, reservation: &Reservation) {
    reservation
        .locks
        .verify_exact_holder(&reservation.claim)
        .unwrap();
    let audit = open_journal(home).read_attempt(1).unwrap();
    assert!(matches!(
        audit.lifecycle,
        LifecycleState::Active | LifecycleState::Dispatched
    ));
    assert!(audit.terminal_kind.is_none());
    assert!(reservation.profile.path().is_dir());
    assert_eq!(
        fs::read(reservation.profile.path().join("pin-marker")).unwrap(),
        b"same profile"
    );
}

fn compound_failure(after_release: bool) {
    let home = TestHome::new();
    let (_, service) = open_plane(&home.0, &config(false));
    let mut reservation = acquire(&home.0);
    fs::write(
        reservation.profile.path().join("pin-marker"),
        b"same profile",
    )
    .unwrap();
    let image = cortexkit_test_support::ckdev_binary(std::env::current_exe().unwrap());
    let mut prepared = prepare_with_image(
        &service,
        held_test_image(image.as_ref()),
        &reservation,
        ATTEMPT,
    );
    if after_release {
        BREAK_RELEASED_PIPE.set(true);
    } else {
        let unrelated = File::create(home.0.join("not-the-image")).unwrap();
        prepared
            .launcher
            .prepared
            .as_mut()
            .unwrap()
            .executable
            .image_id = cerebellum_windows::file_identity(&unrelated).unwrap();
    }
    let mut journal = open_journal(&home.0);
    let mut rollback = RetainedRollback {
        reservation: &mut reservation,
        calls: 0,
    };
    let count = RESUMES.get();
    let spawns = SPAWN_ATTEMPTS.get();
    let metric_records = crate::windows_launch::writability::TEST_RECORDS.get();
    let result = without_accounting(|| {
        service.launch_prepared(
            prepared,
            &mut journal,
            &mut SystemHandshakeClock,
            &mut rollback,
        )
    });
    if after_release {
        assert!(matches!(
            result,
            Err(AttestedReadinessError::Readiness(
                LaunchReadinessError::CleanupFailed {
                    primary: Some(_),
                    stage: ReadinessCleanupStage::Reap,
                }
            ))
        ));
    } else {
        assert!(matches!(
            result,
            Err(AttestedReadinessError::AttestedLaunch(
                AttestedLaunchError::TerminationOrReapFailed
            ))
        ));
    }
    assert_eq!(rollback.calls, 0);
    assert_eq!(SPAWN_ATTEMPTS.get() - spawns, 1);
    assert_eq!(RESUMES.get() - count, usize::from(after_release));
    assert_eq!(
        crate::windows_launch::writability::TEST_RECORDS.get(),
        metric_records,
        "an attempted launch that never reached readiness must not count in health"
    );
    assert!(!BREAK_RELEASED_PIPE.get());
    assert_eq!(
        journal.read_attempt(1).unwrap().attachment_slots.len(),
        if after_release { 2 } else { 0 }
    );
    assert_pending(&home.0, &reservation);
    let (planes, second) = open_plane(&home.0, &config(false));
    let [pending] = second.pending_recovery() else {
        panic!("startup must keep the live holder's failed attempt pending");
    };
    assert_eq!(pending.launch_attempt_id, ATTEMPT);
    assert_clear_is_read_only(&home.0, &planes, pending);
}

#[test]
fn windows_before_release_failure_keeps_custody_when_job_drain_is_unproven() {
    compound_failure(false);
}

#[test]
fn windows_released_handshake_failure_keeps_custody_when_job_drain_is_unproven() {
    compound_failure(true);
}

#[test]
fn windows_job_drain_can_recover_from_an_expired_first_sample() {
    let home = TestHome::new();
    let (_, service) = open_plane(&home.0, &config(false));
    let reservation = acquire(&home.0);
    let image = cortexkit_test_support::ckdev_binary(std::env::current_exe().unwrap());
    let (barred, _) = prepare_with_image(
        &service,
        held_test_image(image.as_ref()),
        &reservation,
        ATTEMPT,
    )
    .commit_barred(&mut open_journal(&home.0))
    .unwrap();
    let result =
        crate::windows_launch::teardown::test_hooks::drain_after_expired_sample(&barred.process);
    assert!(
        result.is_ok(),
        "a fresh teardown must prove the job drained: {result:?}"
    );
}

struct TestClock;
impl MonotonicClock for TestClock {
    fn now(&self) -> MonoInstant {
        MonoInstant::from_nanos(0)
    }
}

struct DurableCleanup {
    root: PathBuf,
    claim: ProfileCustodyClaim,
    journal: Arc<Mutex<Journal>>,
    trace: Arc<Mutex<Vec<&'static str>>>,
    terminal: Option<BrowserSessionTerminalOutcome>,
    timeout_fixture: Option<Arc<LiveTimeoutFixture>>,
}

impl SessionCleanup for DurableCleanup {
    fn custody_holder_id(&self) -> Option<&str> {
        Some(self.claim.holder_id().as_str())
    }

    fn durable_profile_project(&self) -> Option<&str> {
        Some(PROJECT)
    }

    fn set_terminal_outcome(&mut self, outcome: BrowserSessionTerminalOutcome) {
        self.terminal = Some(outcome);
    }

    fn prove_profile_unused(&self) -> Result<(), String> {
        if self
            .timeout_fixture
            .as_ref()
            .is_some_and(|fixture| fixture.is_drained())
        {
            Ok(())
        } else {
            Err("test has not proved its job empty".into())
        }
    }

    fn after_reap(&mut self) -> Result<SessionCleanupOutcome, CleanupStage> {
        assert_eq!(
            self.trace.lock().unwrap().last(),
            Some(&"connection dropped")
        );
        self.journal
            .lock()
            .unwrap()
            .finalize_session(ATTEMPT, self.terminal.unwrap())
            .unwrap();
        let release = CustodyLocks::open_filesystem(&self.root)
            .unwrap()
            .release_exact(&self.claim);
        assert!(matches!(release, Ok(ProfileCustodyRelease::Released)));
        self.trace.lock().unwrap().push("custody settled");
        Ok(SessionCleanupOutcome::Complete)
    }
}

fn live_close(suppress_accounting: bool) {
    let home = TestHome::new();
    let mut config = config(true);
    // Both cases test teardown, not startup speed. Allow the same startup time
    // as the other real Chrome fixtures so a slow CI start can reach teardown.
    config.launch_handshake_deadline_ms = 20_000;
    let (planes, service) = open_plane(&home.0, &config);
    let mut reservation = acquire(&home.0);
    fs::write(
        reservation.profile.path().join("pin-marker"),
        b"same profile",
    )
    .unwrap();
    let prepared = prepare(&service, &reservation, ATTEMPT);
    let journal = Arc::new(Mutex::new(open_journal(&home.0)));
    let ready = service
        .launch_prepared(
            prepared,
            &mut *journal.lock().unwrap(),
            &mut SystemHandshakeClock,
            &mut RetainedRollback {
                reservation: &mut reservation,
                calls: 0,
            },
        )
        .unwrap();
    let trace = Arc::new(Mutex::new(Vec::new()));
    LIVE_TRACE.set(Some(Arc::clone(&trace)));
    let timeout_fixture = suppress_accounting.then(|| Arc::new(LiveTimeoutFixture::default()));
    LIVE_TIMEOUT_FIXTURE.set(timeout_fixture.clone());
    let cleanup = Box::new(DurableCleanup {
        root: reservation.profile.path().parent().unwrap().to_owned(),
        claim: reservation.claim.clone(),
        journal: Arc::clone(&journal),
        trace: Arc::clone(&trace),
        terminal: None,
        timeout_fixture: timeout_fixture.clone(),
    });
    let live = if suppress_accounting {
        without_accounting(|| ProductionLaunchService::live_session(ready, cleanup))
    } else {
        ProductionLaunchService::live_session(ready, cleanup)
    };
    assert!(matches!(
        planes.sessions.acquire_launch_slot(PROJECT),
        LaunchSlot::Acquired { .. }
    ));
    let (id, _, _) = planes
        .sessions
        .establish_ready(
            PROJECT,
            ProfileDisposition::Durable,
            &config,
            &TestClock,
            live.process,
            live.cleanup,
        )
        .unwrap();
    let started = Instant::now();
    let result = planes.sessions.close(PROJECT, &id, &config);
    assert!(started.elapsed() < WAIT);
    if let Some(timeout_fixture) = &timeout_fixture {
        assert_eq!(result["outcome"], "cleanup_failure", "{result}");
        assert_eq!(result["stage"], "reap");
        let status = planes.sessions.status(PROJECT, &TestClock, UNIX_EPOCH);
        assert_eq!(status["outcome"], "cleanup_failure", "{status}");
        assert_eq!(status["stage"], "reap");
        assert!(!trace.lock().unwrap().contains(&"custody settled"));
        assert_pending(&home.0, &reservation);

        timeout_fixture
            .terminate_and_drain()
            .expect("drain the retained test job");
        let retry = planes.sessions.close(PROJECT, &id, &config);
        assert_eq!(retry["outcome"], "closed", "{retry}");
        assert!(trace.lock().unwrap().ends_with(&[
            "job zero active",
            "connection dropped",
            "custody settled"
        ]));
    } else {
        assert_eq!(result["outcome"], "closed", "{result}");
        assert_eq!(
            *trace.lock().unwrap(),
            [
                "Browser.close",
                "root wait",
                "job terminate",
                "job zero active",
                "connection dropped",
                "custody settled"
            ]
        );
    }
    let audit = open_journal(&home.0).read_attempt(1).unwrap();
    assert_eq!(audit.terminal_kind, Some(TerminalKind::FinalizedCommitted));
    assert!(reservation
        .locks
        .verify_exact_holder(&reservation.claim)
        .is_err());
    let scratch = home.0.clone();
    drop((planes, service, reservation, journal, timeout_fixture));
    drop(home);
    assert!(!scratch.exists(), "test home was not removed");
}

#[test]
#[ignore = "ci: requires installed native Chrome in headless mode"]
fn windows_browser_real_live_holder_closes_drains_and_joins_before_settling_custody() {
    live_close(false);
}

#[test]
#[ignore = "ci: requires installed native Chrome in headless mode"]
fn windows_browser_real_status_reports_reap_failure_and_timeout_keeps_the_reservation() {
    live_close(true);
}

const HELPER_ROOT: &str = "CK_TEST_WINDOWS_TEARDOWN_HELPER_ROOT";
const HELPER_CUT: &str = "CK_TEST_WINDOWS_TEARDOWN_HELPER_CUT";
const HELPER_TEST: &str = "windows_launch::launcher::tests::teardown::windows_parent_death_helper";

#[test]
#[ignore = "helper: child process of the installed-Chrome parent death case"]
fn windows_parent_death_helper() {
    let Some(home) = std::env::var_os(HELPER_ROOT).map(PathBuf::from) else {
        return;
    };
    if std::env::var(HELPER_CUT).as_deref() == Ok("orphan-control") {
        fs::write(home.join("ready"), std::process::id().to_string()).unwrap();
        loop {
            std::thread::park();
        }
    }
    let (_, service) = open_plane(&home, &config(true));
    let reservation = acquire(&home);
    let mut journal = open_journal(&home);
    let (barred, _) = prepare(&service, &reservation, ATTEMPT)
        .commit_barred(&mut journal)
        .unwrap();
    let pid = barred.process.pid();
    let hold = if std::env::var(HELPER_CUT).as_deref() == Ok("released") {
        Err(barred.release().expect("release the barred Chrome"))
    } else {
        Ok(barred)
    };
    let _hold = hold;
    fs::write(home.join("ready"), pid.to_string()).unwrap();
    loop {
        std::thread::park();
    }
}

pub(super) struct KillHelper(std::process::Child);
impl Drop for KillHelper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) fn start_helper(home: &Path, cut: &str) -> (KillHelper, u32) {
    let binary = cortexkit_test_support::ckdev_binary(std::env::current_exe().unwrap());
    // A child test harness must not interrupt the parent's libtest result line.
    let log_path = home.join("helper.log");
    let log = File::create(&log_path).unwrap();
    let mut command = std::process::Command::new(&binary);
    command
        .args(["--exact", HELPER_TEST, "--ignored"])
        .env(HELPER_ROOT, home)
        .env(HELPER_CUT, cut)
        .stdout(log.try_clone().unwrap())
        .stderr(log);
    let mut helper = KillHelper(cerebellum_windows::spawn::spawn_command(&mut command).unwrap());
    let started = Instant::now();
    loop {
        if let Ok(text) = fs::read_to_string(home.join("ready")) {
            if let Ok(pid) = text.parse::<u32>() {
                return (helper, pid);
            }
        }
        assert!(
            helper.0.try_wait().unwrap().is_none(),
            "helper exited at {cut}: {}",
            fs::read_to_string(&log_path).unwrap_or_default()
        );
        assert!(
            started.elapsed() < WAIT,
            "helper did not reach {cut}: {}",
            fs::read_to_string(&log_path).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn windows_orphan_termination_leaves_a_different_generation_alive() {
    use crate::windows_launch::recovery::WindowsOrphanProcessControl;

    let home = TestHome::new();
    let (_helper, pid) = start_helper(&home.0, "orphan-control");
    let observed = cerebellum_windows::retain_process_handle_for_image(pid).unwrap();
    let ProcessStartTime::Started(ticks) = observed.creation_time() else {
        panic!("fixture generation could not be read");
    };
    let control = WindowsOrphanProcessControl {
        reap_deadline: WAIT,
    };
    let expected = orphan_fixture_identity(&observed);
    control
        .terminate_and_reap(
            &VerifiedExecutableIdentity::WindowsImage(expected.clone()),
            BrowserProcessGeneration::from_windows_filetime(pid, ticks + 1),
        )
        .unwrap();
    assert!(!observed.exit_signaled().unwrap());
    control
        .terminate_and_reap_with_elevation(
            &VerifiedExecutableIdentity::WindowsImage(expected),
            BrowserProcessGeneration::from_windows_filetime(pid, ticks),
            Some(false),
            Some([None; 3]),
        )
        .unwrap();
    assert!(observed.exit_signaled().unwrap());
}

#[test]
fn windows_orphan_termination_refuses_a_matching_generation_with_the_wrong_image() {
    use crate::windows_launch::recovery::WindowsOrphanProcessControl;

    let home = TestHome::new();
    let (_helper, pid) = start_helper(&home.0, "orphan-control");
    let observed = cerebellum_windows::retain_process_handle_for_image(pid).unwrap();
    let ProcessStartTime::Started(ticks) = observed.creation_time() else {
        panic!("fixture generation could not be read");
    };
    let mut expected = orphan_fixture_identity(&observed);
    expected.file_id[0] ^= 1;
    assert!(WindowsOrphanProcessControl {
        reap_deadline: WAIT
    }
    .terminate_and_reap_with_elevation(
        &VerifiedExecutableIdentity::WindowsImage(expected),
        BrowserProcessGeneration::from_windows_filetime(pid, ticks),
        Some(false),
        Some([None; 3]),
    )
    .is_err());
    assert!(!observed.exit_signaled().unwrap());
}

#[test]
fn windows_orphan_termination_refuses_journal_evidence_when_elevated() {
    use crate::windows_launch::recovery::WindowsOrphanProcessControl;

    let home = TestHome::new();
    let (_helper, pid) = start_helper(&home.0, "orphan-control");
    let observed = cerebellum_windows::retain_process_handle_for_image(pid).unwrap();
    let ProcessStartTime::Started(ticks) = observed.creation_time() else {
        panic!("fixture generation could not be read");
    };
    let expected = VerifiedExecutableIdentity::WindowsImage(orphan_fixture_identity(&observed));
    for elevation in [Some(true), None] {
        assert!(WindowsOrphanProcessControl {
            reap_deadline: WAIT
        }
        .terminate_and_reap_with_elevation(
            &expected,
            BrowserProcessGeneration::from_windows_filetime(pid, ticks),
            elevation,
            Some([None; 3]),
        )
        .is_err());
        assert!(!observed.exit_signaled().unwrap());
    }
}

#[test]
fn windows_orphan_termination_refuses_enabled_privileges_on_a_non_elevated_token() {
    use crate::windows_launch::recovery::WindowsOrphanProcessControl;

    let home = TestHome::new();
    let (_helper, pid) = start_helper(&home.0, "orphan-control");
    let observed = cerebellum_windows::retain_process_handle_for_image(pid).unwrap();
    let ProcessStartTime::Started(ticks) = observed.creation_time() else {
        panic!("fixture generation could not be read");
    };
    let expected = VerifiedExecutableIdentity::WindowsImage(orphan_fixture_identity(&observed));
    let generation = BrowserProcessGeneration::from_windows_filetime(pid, ticks);
    let control = WindowsOrphanProcessControl {
        reap_deadline: WAIT,
    };
    for privileges in [
        None,
        Some([Some(true), None, None]),
        Some([None, Some(true), None]),
        Some([None, None, Some(true)]),
    ] {
        assert!(control
            .terminate_and_reap_with_elevation(&expected, generation, Some(false), privileges)
            .is_err());
        assert!(!observed.exit_signaled().unwrap());
    }
    control
        .terminate_and_reap_with_elevation(
            &expected,
            generation,
            Some(false),
            Some([Some(false); 3]),
        )
        .unwrap();
    assert!(observed.exit_signaled().unwrap());
}

fn orphan_fixture_identity(
    process: &cerebellum_windows::RetainedProcessHandle,
) -> WindowsVerifiedExecutable {
    let image = cerebellum_windows::identity::read_process_image_identity(process.as_handle())
        .expect("read helper image from its retained process handle");
    WindowsVerifiedExecutable {
        canonical_image_path: PathBuf::from(r"\\?\C:\fixture\chrome.exe"),
        publisher: "Google LLC".into(),
        root_certificate_sha256: [1; 32],
        image_sha256: [2; 32],
        volume_serial_number: image.volume_serial_number(),
        file_id: image.file_id(),
        revocation_checked: true,
        token_elevated: false,
        skipped_candidates: Vec::new(),
        install_writable_by_user: Some(false),
        machine_install_bypassed: false,
    }
}

#[test]
#[ignore = "ci: requires installed native Chrome in headless mode"]
fn windows_browser_real_parent_death_at_barrier_and_release_recovers_for_the_second_owner() {
    for cut in ["barred", "released"] {
        let home = TestHome::new();
        let (mut helper, pid) = start_helper(&home.0, cut);
        let browser = cerebellum_windows::retain_process_handle_for_image(pid).unwrap();
        let (first_read, observing) = open_plane(&home.0, &config(false));
        let [pending] = observing.pending_recovery() else {
            panic!("live holder must stay pending at {cut}");
        };
        assert_eq!(pending.launch_attempt_id, ATTEMPT);
        assert!(!browser.exit_signaled().unwrap());
        assert_clear_is_read_only(&home.0, &first_read, pending);
        drop((first_read, observing));

        let started = Instant::now();
        helper.0.kill().unwrap();
        helper.0.wait().unwrap();
        let remaining = WAIT.saturating_sub(started.elapsed()).as_millis() as u32;
        assert!(
            browser.wait_for_exit_signal(remaining).unwrap(),
            "Chrome survived holder death at {cut}"
        );
        assert!(started.elapsed() < WAIT);
        let (_, second) = open_plane(&home.0, &config(true));
        assert!(second.pending_recovery().is_empty());
        let mut journal = open_journal(&home.0);
        let recovered = journal.read_attempt(1).unwrap();
        assert_eq!(
            recovered.terminal_kind,
            Some(TerminalKind::RecoveryDispatchFinalized)
        );
        let proof = recovered
            .attachment_slots
            .iter()
            .find(|slot| slot.slot == "browser.launch.recovery_clear")
            .unwrap();
        let proof: serde_json::Value = serde_json::from_slice(&proof.opaque_bytes).unwrap();
        assert_eq!(
            proof["basis"],
            serde_json::to_value(WindowsRecoveryBasis::GenerationsGone).unwrap()
        );
        let keys: std::collections::BTreeSet<_> = proof
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "basis",
                "format_version",
                "holder_id",
                "launch_attempt_id",
                "sequence"
            ]
            .into_iter()
            .collect()
        );

        let next = acquire(&home.0);
        let (barred, new) = prepare(&second, &next, "second-attempt")
            .commit_barred(&mut journal)
            .unwrap();
        assert_eq!(
            new.generation.intent.profile.canonical_profile_path,
            pending_profile_path(&recovered)
        );
        assert_ne!(
            new.generation.intent.holder_id,
            proof["holder_id"].as_str().unwrap()
        );
        barred.terminate_and_reap().unwrap();
    }
}

fn pending_profile_path(audit: &cerebellum_core::journal::ObligationAuditRecord) -> Vec<u8> {
    serde_json::from_slice::<AuthorizedLaunchIntent>(&audit.descriptor_bytes)
        .unwrap()
        .profile
        .canonical_profile_path
}

fn assert_clear_is_read_only(home: &Path, planes: &TestPlane, pending: &AuthorizedLaunchIntent) {
    let lifecycle = crate::windows_launch::data_root::open_at_data_home(home)
        .unwrap()
        .unwrap();
    let root = lifecycle.registry().root().canonical_path();
    let read = || {
        (
            fs::read(journal_path(home)).unwrap(),
            snapshot(&root.join(".ck-browser-profile-custody")),
        )
    };
    let before = read();
    let registry = planes.profiles.launch_recovery_registry();
    let reason = registry.preview(PROJECT, Some(1)).unwrap_err();
    assert_eq!(reason.reason_code(), "process_table_unreadable");
    let preview = ClearPreview {
        agent_project_id: PROJECT.into(),
        profile_uuid: pending.profile.profile_uuid.clone(),
        sequence: 1,
        reason: crate::browser_launch::RecoveryPendingReason::GenerationUnobservable,
        launched_at: None,
        evidence: ProfileEvidence {
            processes: ProcessReading::NoneNamesDirectory { examined: 0 },
            singleton_lock: SingletonLockReading::Absent,
        },
    };
    assert!(matches!(
        registry.clear(&preview, "fixture-answer"),
        Err(ClearFailure::Refused(ClearRefusal::ProcessTableUnreadable))
    ));
    assert_eq!(read(), before);
}
