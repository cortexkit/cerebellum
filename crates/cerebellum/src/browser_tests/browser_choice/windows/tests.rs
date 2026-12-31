use crate::browser_choice::{
    BrowserChoice, BrowserProduct, BrowserSettings, BrowserTiming, PlaneInputs,
};
use crate::browser_launch::{
    AuthorizedLaunchIntent, DurableLaunchJournal, ExecutableIdentityCheckpoints,
    VerifiedExecutableIdentity,
};
use crate::browser_launch_service::ProductionLaunchService;
use crate::browser_session::{BrowserSessionTerminalOutcome, LaunchedBrowser};
use crate::windows_launch::{
    data_root,
    discovery::{DiscoveryRoots, CHROME_PUBLISHER},
};
use crate::{HealthState, JournalPersistence, Planes};
use cerebellum_browser::for_tests::resolution::{ResolutionWorkers, TEST_LOCK as SERVICE_TESTS};
use cerebellum_browser::for_tests::windows::{
    creation_clock, discovery_count, hold_install_during_launch, install_trace,
    mismatch_final_image, open_test_root, publish_recovery, set_session_active, signed_roots,
    spawn_attempts as spawn_attempts_for_test, wrong_machine_signature, AutomaticHooks,
    LaunchTrace,
};
use cerebellum_browser::for_tests::{set_hooks, ConstructionHooks};
use cerebellum_core::{
    identity::{AcceptedBindFacts, ProfileDisposition, SessionKind},
    journal::{FilesystemJournalStorage, JournalError, LifecycleState},
};
use cerebellum_windows::identity::native_pe_machine;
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

use cerebellum_browser::for_tests::windows::{install_header, Fixture};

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
    let service = Arc::new(open_test_root(config, home, roots, environment).unwrap());
    set_session_active(&service, active_override);
    let trace = Arc::new(LaunchTrace::default());
    install_trace(&service, trace.clone());
    let fixture = service.clone();
    let mut input = PlaneInputs::new(
        BrowserSettings {
            choice,
            timing: BrowserTiming::default(),
        },
        true,
    );
    set_hooks(
        &mut input,
        ConstructionHooks {
            windows_automatic: Some(hooks),
            open_launch: Some(Box::new(move |_, _, registry| {
                publish_recovery(&fixture, registry);
                fixture
            })),
        },
    );
    let planes = Planes::with_browser_state_impl(
        Arc::new(HealthState::new()),
        JournalPersistence::Isolated,
        None,
        None,
        input,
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
        let hooks = creation_clock(at_creation.clone(), start, cancel_at_gate, launch_ms);
        let (planes, _, trace) = service_fixture(
            &fixture.0,
            signed_roots(fixture.roots()),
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
            trace.events(),
            [
                "discovered",
                "custody acquired",
                "durable intent",
                "before creation"
            ]
        );
        let intent = journal_intent(&fixture.0, 1);
        assert!(
            !cerebellum_browser::for_tests::windows::recorded_profile_path(&intent)
                .unwrap()
                .exists()
        );
        assert!(open_journal(&fixture.0)
            .active_launch_record(1)
            .unwrap()
            .is_none());
    }
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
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
    let hooks = discovery_count(reads.clone());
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
    use crate::management_dispatch::browser_detect::tests as detection;
    use crate::tests::{bind_identity_for_test, capture_initial_reply, ScriptedConsent};
    use cerebellum_browser::for_tests::capture_fixture::{
        fixture as vault_fixture, SharedFakeVault,
    };
    let _serial = SERVICE_TESTS.lock().await;
    let fixture = Fixture::new();
    let reads = Arc::new(AtomicUsize::new(0));
    let roots = wrong_machine_signature(fixture.roots());
    let (mut planes, service, trace) = service_fixture(
        &fixture.0,
        roots.clone(),
        automatic_choice(),
        discovery_count(reads.clone()),
        Some(true),
    );
    let detector_roots = signed_roots(fixture.roots());
    planes
        .routes
        .insert(detection::CHANNEL, 1, detection::desktop());
    detection::inject(&mut planes, true, move |product, _| {
        let candidate = detector_roots.clone();
        cerebellum_browser::for_tests::windows::detect_candidate(&candidate, product)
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
        cerebellum_browser::for_tests::windows::detect_candidate(&roots, product)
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
    assert!(trace.events().is_empty());
    assert_eq!(vault.calls(), 0);
    assert_eq!(
        fs::read_dir(
            cerebellum_browser::for_tests::windows::capture_root(&service)
                .unwrap()
                .join("profiles")
        )
        .unwrap()
        .count(),
        0
    );
    assert!(open_journal(&fixture.0).read_attempt(1).is_err());
    cerebellum_browser::for_tests::resolution::ResolutionWorkers::shared()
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
    let reads = Arc::new(AtomicUsize::new(0));
    let hooks = hold_install_during_launch(
        selected.clone(),
        parked.clone(),
        replacement.clone(),
        original_id,
        replacement_id,
        swaps.clone(),
        reads.clone(),
        swap_before_creation,
    );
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
                .events()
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
    let hooks = mismatch_final_image(child.clone(), held_id, different_id);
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
        trace.events(),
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
    let profile = cerebellum_browser::for_tests::windows::recorded_profile_path(&intent).unwrap();
    assert!(
        !profile.try_exists().unwrap(),
        "disposable profile must be removed"
    );
    ResolutionWorkers::shared().wait_until_idle().await;
}
