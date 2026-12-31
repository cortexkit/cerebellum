use super::*;
use crate::browser_choice::{
    detection::{self, Detection, DetectionChoice, DetectionHooks},
    resolution::ResolutionWorkers,
    BrowserChoice, ConstructionHooks, PlaneInputs,
};
use crate::browser_launch::{
    AuthorizedLaunchIntent, DurableLaunchJournal, ExecutableIdentityCheckpoints,
    VerifiedExecutableIdentity,
};
use crate::browser_launch_service::{AutomaticHooks, ProductionLaunchService};
use crate::browser_session::{BrowserSessionTerminalOutcome, LaunchedBrowser};
use crate::windows_launch::{
    data_root, launcher::spawn_attempts_for_test, real_browser_tests::LaunchTrace,
};
use crate::{HealthState, JournalPersistence, Planes};
use cerebellum_core::{
    identity::{AcceptedBindFacts, ProfileDisposition, SessionKind},
    journal::{FilesystemJournalStorage, JournalError, LifecycleState},
};
use cerebellum_windows::identity::{
    native_pe_machine, HeldExecutable, SignatureSigner, SignatureStatus,
};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, OnceLock,
    },
    time::{Duration, Instant},
};

pub(crate) use super::super::resolution::TEST_LOCK as SERVICE_TESTS;

pub(crate) struct Fixture(pub(crate) PathBuf);

impl Fixture {
    pub(crate) fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "ck-detection-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        for root in ["machine", "machine-x86", "test-account"] {
            fs::create_dir(path.join(root)).unwrap();
        }
        Self(fs::canonicalize(path).unwrap())
    }

    pub(crate) fn roots(&self) -> DiscoveryRoots {
        DiscoveryRoots::new(
            Some(self.0.join("machine")),
            Some(self.0.join("machine-x86")),
            Some(self.0.join("test-account")),
        )
    }

    pub(crate) fn machine_image(&self) -> PathBuf {
        self.0.join(r"machine\Google\Chrome\Application\chrome.exe")
    }

    fn user_image(&self) -> PathBuf {
        self.0
            .join(r"test-account\Google\Chrome\Application\chrome.exe")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn install_header(path: &Path, machine: u16) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut bytes = [0; 512];
    bytes[..2].copy_from_slice(b"MZ");
    bytes[60] = 64;
    bytes[64..68].copy_from_slice(b"PE\0\0");
    bytes[68..70].copy_from_slice(&machine.to_le_bytes());
    fs::write(path, bytes).unwrap();
}

pub(crate) fn signature_reading(publisher: &str) -> SignatureStatus {
    SignatureStatus {
        provider_status: 0,
        chain_errors: Some(0),
        signer: Some(SignatureSigner {
            common_name: Some(publisher.into()),
            organization: Some(publisher.into()),
            code_signing_eku: true,
            root_sha256: Some([
                0x3e, 0x90, 0x99, 0xb5, 0x01, 0x5e, 0x8f, 0x48, 0x6c, 0x00, 0xbc, 0xea, 0x9d, 0x11,
                0x1e, 0xe7, 0x21, 0xfa, 0xba, 0x35, 0x5a, 0x89, 0xbc, 0xf1, 0xdf, 0x69, 0x56, 0x1e,
                0x3d, 0xc6, 0x32, 0x5c,
            ]),
        }),
    }
}

#[tokio::test]
async fn windows_detection_finds_machine_then_user_and_does_not_cache_absence() {
    static WORKERS: ResolutionWorkers = ResolutionWorkers::new();
    let fixture = Fixture::new();
    let roots = Arc::new(
        fixture
            .roots()
            .with_signature_reading(|_| signature_reading("Google LLC")),
    );
    let config = BrowserTiming::default().into_pathless_config();
    let observe = |expected: Option<PathBuf>| {
        let roots = Arc::clone(&roots);
        detection::detect(
            DetectionChoice::Automatic {
                product: BrowserProduct::ChromeStable,
            },
            &config,
            move |product, _| {
                let image = resolve(&roots, product)?;
                assert_eq!(
                    Some(Path::new(image.held.paths().stored())),
                    expected.as_deref()
                );
                Ok(image)
            },
            Some(DetectionHooks {
                supported: true,
                workers: &WORKERS,
            }),
        )
    };
    let assert_detected = |result| match result {
        Detection::Detected { name } => assert_eq!(name.as_str(), "Google Chrome"),
        other => panic!("expected a closed product name, got {other:?}"),
    };

    let machine = fixture.machine_image();
    let user = fixture.user_image();
    let native = native_pe_machine().unwrap();
    assert_eq!(observe(None).await, Detection::NotInstalled);
    WORKERS.wait_until_idle().await;
    install_header(&machine, native);
    assert_detected(observe(Some(machine.clone())).await);
    WORKERS.wait_until_idle().await;
    install_header(&user, native);
    assert_detected(observe(Some(machine.clone())).await);
    WORKERS.wait_until_idle().await;
    fs::remove_file(machine).unwrap();
    assert_detected(observe(Some(user.clone())).await);
    WORKERS.wait_until_idle().await;
    fs::remove_file(user).unwrap();
    assert_eq!(observe(None).await, Detection::NotInstalled);
    WORKERS.wait_until_idle().await;
}

fn wrong_machine_publisher(image: &HeldExecutable) -> SignatureStatus {
    let path = Path::new(image.paths().stored());
    let publisher = if path.ancestors().any(|parent| parent.ends_with("machine")) {
        "Another Publisher"
    } else {
        "Google LLC"
    };
    signature_reading(publisher)
}

#[test]
fn alternate_chrome_channels_do_not_mask_an_unreadable_stable_image() {
    use std::os::windows::fs::OpenOptionsExt;

    for channel in ["Beta", "Dev"] {
        let fixture = Fixture::new();
        let native = native_pe_machine().unwrap();
        install_header(
            &fixture.0.join(format!(
                r"machine\Google\Chrome {channel}\Application\chrome.exe"
            )),
            native,
        );
        let roots = fixture
            .roots()
            .with_signature_reading(|_| signature_reading("Google LLC"));
        assert!(matches!(
            resolve(&roots, BrowserProduct::ChromeStable),
            Err(ResolutionFailure::NotInstalled)
        ));
        let stable = fixture.machine_image();
        install_header(&stable, native);
        let _held = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(stable)
            .unwrap();
        assert!(matches!(
            resolve(&roots, BrowserProduct::ChromeStable),
            Err(ResolutionFailure::Unverified)
        ));
    }
}

#[test]
fn windows_wrong_signer_and_unsigned_images_are_unverified_without_fallthrough() {
    let fixture = Fixture::new();
    let machine = fixture.machine_image();
    let user = fixture.user_image();
    let native = native_pe_machine().unwrap();
    install_header(&machine, native);
    install_header(&user, native);

    let roots = fixture
        .roots()
        .with_signature_reading(wrong_machine_publisher);
    assert_eq!(
        resolve(&roots, BrowserProduct::ChromeStable).unwrap_err(),
        ResolutionFailure::Unverified
    );
    // The test headers really are unsigned when the native reader is used.
    assert_eq!(
        resolve(&fixture.roots(), BrowserProduct::ChromeStable).unwrap_err(),
        ResolutionFailure::Unverified
    );
    fs::remove_file(machine).unwrap();
    let image = resolve(&roots, BrowserProduct::ChromeStable).unwrap();
    assert_eq!(Path::new(image.held.paths().stored()), user);
}

#[test]
fn windows_exhaustion_with_incomplete_roots_or_wrong_machine_is_not_absence() {
    let fixture = Fixture::new();
    let incomplete = DiscoveryRoots::new(Some(fixture.0.join("machine")), None, None);
    assert_eq!(
        resolve(&incomplete, BrowserProduct::ChromeStable).unwrap_err(),
        ResolutionFailure::Unverified
    );

    let machine = fixture.machine_image();
    let user = fixture.user_image();
    install_header(&machine, 0x014c);
    let roots = fixture
        .roots()
        .with_signature_reading(|_| signature_reading("Google LLC"));
    assert_eq!(
        resolve(&roots, BrowserProduct::ChromeStable).unwrap_err(),
        ResolutionFailure::Unverified
    );
    install_header(&user, native_pe_machine().unwrap());
    let image = resolve(&roots, BrowserProduct::ChromeStable).unwrap();
    assert_eq!(Path::new(image.held.paths().stored()), user);
}

pub(crate) fn automatic_choice() -> BrowserChoice {
    BrowserChoice::Automatic {
        product: BrowserProduct::ChromeStable,
    }
}

pub(crate) fn service_fixture(
    home: &Path,
    roots: DiscoveryRoots,
    choice: BrowserChoice,
    hooks: AutomaticHooks,
    active_override: Option<bool>,
) -> (Planes, Arc<ProductionLaunchService>, Arc<LaunchTrace>) {
    let config = match &choice {
        BrowserChoice::Explicit(crate::BrowserSurface::Available(config)) => config.clone(),
        BrowserChoice::Automatic { .. } => BrowserTiming::default().into_pathless_config(),
        _ => panic!("choose a launchable fixture mode"),
    };
    let mut environment: Vec<_> = std::env::vars_os().collect();
    environment.push((
        "LOCALAPPDATA".into(),
        cerebellum_windows::current_local_app_data_path()
            .unwrap()
            .into_os_string(),
    ));
    let service = Arc::new(
        ProductionLaunchService::open_test_root(config, home, roots, environment).unwrap(),
    );
    *service._test_session_active.lock().unwrap() = active_override;
    let trace = Arc::new(LaunchTrace::default());
    *service._test_trace.lock().unwrap() = Some(trace.clone());
    let fixture = service.clone();
    let planes = Planes::with_browser_state_impl(
        Arc::new(HealthState::new()),
        JournalPersistence::Isolated,
        None,
        None,
        PlaneInputs {
            choice,
            timing: BrowserTiming::default(),
            real_module: true,
            hooks: Some(ConstructionHooks {
                windows_automatic: Some(hooks),
                open_launch: Some(Box::new(move |_, _, registry| {
                    fixture.publish_recovery(registry);
                    fixture
                })),
            }),
        },
    );
    (planes, service, trace)
}

fn accepted() -> AcceptedBindFacts {
    let mut facts = AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("windows-fixture", "windows-route"),
        None,
        None,
        None,
        &subc_protocol::RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    );
    facts.identity.conversation_key = "windows-route".into();
    facts.identity.agent_project_id = "test-project".into();
    facts.identity.profile_disposition = ProfileDisposition::Disposable;
    facts.identity.session_kind = SessionKind::Subagent;
    facts.principal = Some(subc_protocol::Principal::Reserved {
        module_id: "prefrontal".into(),
    });
    facts.agent_project_id_attested = true;
    facts.session_kind_attested = true;
    facts.acts_as_agent = true;
    facts
}

fn open_journal(home: &Path) -> DurableLaunchJournal<FilesystemJournalStorage> {
    DurableLaunchJournal::open(
        crate::browser_launch_service::launch_journal_config(),
        FilesystemJournalStorage::new(
            data_root::launch_journal_dir(home)
                .join(crate::browser_launch::LAUNCH_JOURNAL_FILE_NAME),
        ),
    )
    .unwrap()
}

fn journal_intent(home: &Path, sequence: u64) -> AuthorizedLaunchIntent {
    let audit = open_journal(home).read_attempt(sequence).unwrap();
    serde_json::from_slice(&audit.descriptor_bytes).unwrap()
}

#[tokio::test]
async fn windows_automatic_checks_deadline_and_cancellation_before_creation() {
    let _serial = SERVICE_TESTS.lock().await;
    let launch_ms = BrowserTiming::default()
        .into_pathless_config()
        .launch_handshake_deadline_ms;
    assert_eq!(launch_ms, 20_000);
    assert!(launch_ms <= crate::budgets::BROWSER_LAUNCH_MS);
    for (cancel_at_gate, expected) in [
        (
            true,
            json!({"outcome":"launch_cancelled", "stage":"before_spawn"}),
        ),
        (
            false,
            json!({"outcome":"identity_unverifiable", "reason_code":"deadline_expired", "stage":"before_spawn",
                "remedy":"Try starting the browser again. If it still times out, ask an operator to check Browser and Computer Use health."}),
        ),
    ] {
        let fixture = Fixture::new();
        install_header(&fixture.machine_image(), native_pe_machine().unwrap());
        let at_creation = Arc::new(AtomicBool::new(false));
        let start = Instant::now();
        let hooks = AutomaticHooks {
            before_creation: Some(Arc::new({
                let at_creation = at_creation.clone();
                move || {
                    crate::windows_launch::real_browser_tests::mark("before creation");
                    at_creation.store(true, Ordering::SeqCst);
                }
            })),
            now: Some(Arc::new({
                let at_creation = at_creation.clone();
                move || {
                    if !cancel_at_gate && at_creation.load(Ordering::SeqCst) {
                        start + Duration::from_millis(launch_ms)
                    } else {
                        start
                    }
                }
            })),
            ..AutomaticHooks::default()
        };
        let (planes, _, trace) = service_fixture(
            &fixture.0,
            fixture
                .roots()
                .with_signature_reading(|_| signature_reading(CHROME_PUBLISHER)),
            automatic_choice(),
            hooks,
            Some(true),
        );
        let launch = planes.launch_service.as_ref().unwrap();
        let before = spawn_attempts_for_test();
        let result = launch.launch_cancellable(&accepted(), "attempt", &|| {
            cancel_at_gate && at_creation.load(Ordering::SeqCst)
        });
        assert_eq!(result.err(), Some(expected));
        assert!(at_creation.load(Ordering::SeqCst));
        assert_eq!(spawn_attempts_for_test(), before);
        // The journal reserves the launch before entering the platform
        // launcher. Cancellation here must retire that reservation, not skip it.
        assert_eq!(
            *trace.events.lock().unwrap(),
            [
                "discovered",
                "custody acquired",
                "durable intent",
                "before creation"
            ]
        );
        let intent = journal_intent(&fixture.0, 1);
        assert!(
            !crate::windows_launch::recovery::canonical_profile_path(&intent)
                .unwrap()
                .exists()
        );
        assert!(open_journal(&fixture.0)
            .active_launch_record(1)
            .unwrap()
            .is_none());
    }
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

#[tokio::test]
async fn windows_explicit_fixture_uses_its_path_without_automatic_resolution() {
    let _serial = SERVICE_TESTS.lock().await;
    let home = Fixture::new();
    let mut config = BrowserTiming::default().into_pathless_config();
    let missing = home.0.join("no-fixture-browser.exe");
    config.executable_path = Some(missing.clone());
    config.expected_identity = Some(CHROME_PUBLISHER.into());
    let reads = Arc::new(AtomicUsize::new(0));
    let hooks = AutomaticHooks {
        before_discovery: Some(Arc::new({
            let reads = reads.clone();
            move || {
                reads.fetch_add(1, Ordering::SeqCst);
            }
        })),
        ..AutomaticHooks::default()
    };
    let (planes, _, _) = service_fixture(
        &home.0,
        home.roots(),
        BrowserChoice::Explicit(crate::BrowserSurface::Available(config)),
        hooks,
        Some(true),
    );
    let refusal = planes
        .launch_service
        .as_ref()
        .unwrap()
        .launch(&accepted(), "missing-fixture")
        .err()
        .expect("there is no fixture image");
    assert_eq!(
        refusal,
        json!({"outcome":"executable_missing", "expected_path":missing})
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    ResolutionWorkers::shared().wait_until_idle().await;
}

#[tokio::test]
async fn windows_automatic_control_and_capture_each_resolve_pathless_once() {
    use crate::login_capture::test_support::{fixture as vault_fixture, SharedFakeVault};
    use crate::management_dispatch::browser_detect::tests as detection;
    use crate::tests::{bind_identity_for_test, capture_initial_reply, ScriptedConsent};
    let _serial = SERVICE_TESTS.lock().await;
    let fixture = Fixture::new();
    let reads = Arc::new(AtomicUsize::new(0));
    let roots = fixture
        .roots()
        .with_signature_reading(wrong_machine_publisher);
    let (mut planes, service, trace) = service_fixture(
        &fixture.0,
        roots.clone(),
        automatic_choice(),
        AutomaticHooks {
            before_discovery: Some(Arc::new({
                let reads = reads.clone();
                move || {
                    reads.fetch_add(1, Ordering::SeqCst);
                }
            })),
            ..AutomaticHooks::default()
        },
        Some(true),
    );
    let detector_roots = fixture
        .roots()
        .with_signature_reading(|_| signature_reading("Google LLC"));
    planes
        .routes
        .insert(detection::CHANNEL, 1, detection::desktop());
    detection::inject(&mut planes, true, move |product, _| {
        let candidate = detector_roots.clone();
        resolve(&candidate, product).map(drop)
    });
    assert_eq!(
        detection::body(&detection::query_reply(&planes).await),
        detection::status("not_installed")
    );
    let native = native_pe_machine().unwrap();
    install_header(&fixture.machine_image(), native);
    assert_eq!(
        detection::body(&detection::query_reply(&planes).await),
        detection::status("detected")
    );
    fs::remove_file(fixture.machine_image()).unwrap();
    let launch = planes.launch_service.as_ref().unwrap();
    assert_eq!(
        launch.launch(&accepted(), "attempt").err(),
        Some(json!({"outcome":"executable_missing"}))
    );
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    install_header(&fixture.machine_image(), native);
    install_header(&fixture.user_image(), native);
    assert_eq!(
        launch.launch(&accepted(), "attempt").err(),
        Some(json!({"outcome":"identity_unverifiable", "reason_code":"executable_probe_failed"})),
    );
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    detection::inject(&mut planes, true, move |product, _| {
        resolve(&roots, product).map(drop)
    });
    assert_eq!(
        detection::body(&detection::query_reply(&planes).await),
        detection::status("unverified")
    );

    let consent = ScriptedConsent::new();
    consent
        .raises("el_windows_automatic_capture")
        .answered_in_call("el_windows_automatic_capture", "allow");
    planes.routes.insert_for_test(4, 1, AcceptedBindFacts::from_bind(
        &bind_identity_for_test(),
        crate::session_caller_principal_for_test(),
        Some(&json!({"agentProjectId":"test-project", "sessionKind":"primary", "effectiveCapabilityScope":["*"], "browserControlOperations":["browser.capture_login"]})),
        None,
        &subc_protocol::RouteTarget::ToolProvider { module_id: "cerebellum".into() },
    ));
    let planes = consent.wire(planes, 4, 1);
    let vault = vault_fixture().vault;
    planes
        .capture
        .set_vault(Arc::new(SharedFakeVault(vault.clone())));
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let reply = capture_initial_reply(
        &planes,
        &tx,
        &mut rx,
        501,
        json!({
            "browser":"own", "credential_domain":"127.0.0.1", "account":"synthetic",
            "login_url":"https://127.0.0.1/login", "fetch_url":"https://127.0.0.1/fetch",
        }),
    )
    .await;
    assert_eq!(reply["outcome"], "capture_launch_failed", "{reply}");
    assert_eq!(reply["stage"], "identity_unverifiable", "{reply}");
    assert_eq!(reads.load(Ordering::SeqCst), 3);
    assert!(trace.events.lock().unwrap().is_empty());
    assert_eq!(vault.calls(), 0);
    assert_eq!(
        fs::read_dir(service.capture_root().unwrap().join("profiles"))
            .unwrap()
            .count(),
        0
    );
    assert!(open_journal(&fixture.0).read_attempt(1).is_err());
    crate::browser_choice::resolution::ResolutionWorkers::shared()
        .wait_until_idle()
        .await;
}

fn copy_application(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let destination = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_application(&entry.path(), &destination);
        } else {
            fs::copy(entry.path(), destination).unwrap();
        }
    }
}

async fn windows_automatic_completes_with_held_file(swap_before_creation: bool) {
    let _serial = SERVICE_TESTS.lock().await;
    let provisioned = PathBuf::from(
        std::env::var_os("CK_WINDOWS_BROWSER_CHROME").expect("provisioned Chrome Stable"),
    );
    let fixture = Fixture::new();
    let selected = fixture.machine_image();
    copy_application(provisioned.parent().unwrap(), selected.parent().unwrap());
    let replacement = selected.with_file_name("replacement.exe");
    fs::copy(&provisioned, &replacement).unwrap();
    let file_id =
        |path: &Path| cerebellum_windows::file_identity(&fs::File::open(path).unwrap()).unwrap();
    let original_id = file_id(&selected);
    let replacement_id = file_id(&replacement);
    assert_ne!(original_id, replacement_id);
    let parked = selected.with_file_name("parked.exe");
    let swaps = Arc::new(AtomicUsize::new(0));
    let gate: Arc<dyn Fn() + Send + Sync> = Arc::new({
        let (selected, parked, replacement, swaps) = (
            selected.clone(),
            parked.clone(),
            replacement.clone(),
            swaps.clone(),
        );
        move || {
            if swaps.fetch_add(1, Ordering::SeqCst) == 0 {
                fs::rename(&selected, &parked)
                    .expect_err("the launcher must hold the original image");
                assert_eq!(file_id(&selected), original_id);
                assert_eq!(file_id(&replacement), replacement_id);
            }
        }
    });
    let reads = Arc::new(AtomicUsize::new(0));
    let hooks = AutomaticHooks {
        before_creation: swap_before_creation.then(|| gate.clone()),
        before_resume: (!swap_before_creation).then_some(gate),
        before_discovery: Some(Arc::new({
            let reads = reads.clone();
            move || {
                reads.fetch_add(1, Ordering::SeqCst);
            }
        })),
        ..AutomaticHooks::default()
    };
    let (planes, _, trace) =
        service_fixture(&fixture.0, fixture.roots(), automatic_choice(), hooks, None);
    let launch = planes.launch_service.as_ref().unwrap();
    for (sequence, expected_id) in [(1, original_id), (2, replacement_id)] {
        let before = spawn_attempts_for_test();
        let LaunchedBrowser {
            mut process,
            mut cleanup,
            executable_identity_checkpoints,
        } = launch
            .launch(&accepted(), "attempt")
            .unwrap_or_else(|refusal| panic!("launch refusal: {refusal}"));
        assert_eq!(
            executable_identity_checkpoints,
            ExecutableIdentityCheckpoints::BeforeSpawnAndAfterExec
        );
        assert_eq!(spawn_attempts_for_test(), before + 1);
        assert_eq!(reads.load(Ordering::SeqCst), sequence as usize);
        assert_eq!(swaps.load(Ordering::SeqCst), sequence as usize);
        assert_eq!(
            trace
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|&&event| event == "resumed")
                .count(),
            sequence as usize
        );
        let VerifiedExecutableIdentity::WindowsImage(image) =
            journal_intent(&fixture.0, sequence).verified_executable_identity
        else {
            panic!("expected a Windows image in the launch journal");
        };
        assert_eq!(image.file_id, expected_id.file_id());
        assert_eq!(
            image.volume_serial_number,
            expected_id.volume_serial_number()
        );
        process.wait_until_reaped().unwrap();
        drop(process);
        cleanup.set_terminal_outcome(BrowserSessionTerminalOutcome::Closed);
        cleanup.after_reap().unwrap();
        if sequence == 1 {
            fs::rename(&selected, &parked).unwrap();
            fs::rename(&replacement, &selected).unwrap();
        }
    }
    ResolutionWorkers::shared().wait_until_idle().await;
}

#[tokio::test]
#[ignore = "ci: requires provisioned native Chrome Stable on Windows"]
async fn windows_browser_real_automatic_holds_verified_image_before_creation() {
    windows_automatic_completes_with_held_file(true).await;
}

#[tokio::test]
#[ignore = "ci: requires provisioned native Chrome Stable on Windows"]
async fn windows_browser_real_automatic_holds_verified_image_until_resume() {
    windows_automatic_completes_with_held_file(false).await;
}

#[tokio::test]
#[ignore = "ci: requires provisioned native Chrome Stable on Windows"]
async fn windows_browser_real_automatic_refuses_final_image_mismatch_before_resume() {
    assert!(!crate::test_browser::windows_headful_ci());
    let _serial = SERVICE_TESTS.lock().await;
    let provisioned = PathBuf::from(
        std::env::var_os("CK_WINDOWS_BROWSER_CHROME").expect("provisioned Chrome Stable"),
    );
    let fixture = Fixture::new();
    let selected = fixture.machine_image();
    copy_application(provisioned.parent().unwrap(), selected.parent().unwrap());
    let file_id =
        |path: &Path| cerebellum_windows::file_identity(&fs::File::open(path).unwrap()).unwrap();
    let held_id = file_id(&selected);
    let different_id = file_id(&provisioned);
    assert_ne!(held_id, different_id);

    let child = Arc::new(OnceLock::new());
    let hooks = AutomaticHooks {
        map_final_image_id: Some(Arc::new({
            let child = child.clone();
            move |process, observed| {
                assert_eq!(observed, held_id, "expected a native read of the held file");
                let root = process.retain_job_member(process.pid()).unwrap();
                assert!(!root.exit_signaled().unwrap());
                child.set(root).expect("final image read must occur once");
                crate::windows_launch::real_browser_tests::mark("final image reading");
                // Change only the observed ID so the real comparison refuses.
                different_id
            }
        })),
        ..AutomaticHooks::default()
    };
    let (planes, _, trace) =
        service_fixture(&fixture.0, fixture.roots(), automatic_choice(), hooks, None);
    let launch = planes.launch_service.as_ref().unwrap();
    let before = spawn_attempts_for_test();
    let refusal = match launch.launch(&accepted(), "attempt") {
        Err(refusal) => refusal,
        Ok(LaunchedBrowser {
            mut process,
            mut cleanup,
            ..
        }) => {
            process.wait_until_reaped().unwrap();
            drop(process);
            cleanup.set_terminal_outcome(BrowserSessionTerminalOutcome::Closed);
            cleanup.after_reap().unwrap();
            panic!("the final comparison let Chrome resume with a different image ID");
        }
    };
    assert_eq!(
        refusal,
        json!({"outcome": "identity_unverifiable", "reason_code": "final_image_mismatch_undisclosed", "stage": "verify_image"})
    );
    assert_eq!(spawn_attempts_for_test(), before + 1);
    assert_eq!(
        *trace.events.lock().unwrap(),
        [
            "discovered",
            "custody acquired",
            "durable intent",
            "barred commitment",
            "final image reading",
        ]
    );
    let child = child
        .get()
        .expect("final comparison must read the live child");
    assert!(
        child.exit_signaled().unwrap(),
        "child must be reaped before refusal"
    );

    let journal = open_journal(&fixture.0);
    let audit = journal.read_attempt(1).unwrap();
    assert_eq!(audit.lifecycle, LifecycleState::Finalized);
    assert!(!audit.recovery_supplied_terminal);
    assert!(journal.active_launch_record(1).unwrap().is_none());
    assert!(matches!(
        journal.read_attempt(2),
        Err(JournalError::ObligationUnknown)
    ));
    let intent = serde_json::from_slice(&audit.descriptor_bytes).unwrap();
    let profile = crate::windows_launch::recovery::canonical_profile_path(&intent).unwrap();
    assert!(
        !profile.try_exists().unwrap(),
        "disposable profile must be removed"
    );
    ResolutionWorkers::shared().wait_until_idle().await;
}
