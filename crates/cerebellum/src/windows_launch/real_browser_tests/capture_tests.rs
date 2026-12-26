use std::{fs::OpenOptions, time::Duration};

use super::present_tests::{browser_generation, is_browser_foreground};
use super::*;
use crate::{
    browser_config::BrowserConfig,
    browser_launch::LaunchProfile,
    browser_launch_service::ProductionLaunchService,
    cingulate_client::{self, Reply},
    login_capture::test_support::{fixture as vault_fixture, SharedFakeVault},
    tests::{bind_identity_for_test, capture_initial_reply, capture_late, ScriptedConsent},
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires the hosted Windows headful phase, native Chrome and the isolated HTTPS fixture"]
async fn windows_browser_headful_capture_login_settles_a_synthetic_session() {
    assert!(crate::test_browser::windows_headful_ci());
    assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    let arch = std::env::var("RUNNER_ARCH").unwrap();
    assert!(matches!(arch.as_str(), "X64" | "ARM64"), "{arch}");
    let sign_in = PathBuf::from(std::env::var_os("CK_WINDOWS_CAPTURE_SIGN_IN").unwrap());
    assert!(sign_in.with_file_name("ready").is_file());
    assert!(!sign_in.exists());

    let home = TestHome::new();
    let cingulate = approving_consent();
    let (planes, service, trace, vault) = capture_fixture(
        &home,
        explicit_config(),
        std::env::vars_os().collect(),
        &cingulate,
    );
    let reply = capture_reply(&planes).await;
    if arch == "ARM64" {
        assert_eq!(reply["outcome"], "capture_launch_failed", "{reply}");
        assert_eq!(reply["stage"], "present", "{reply}");
        assert_eq!(
            reply["message"],
            "Windows kept the browser window behind other windows; its taskbar button is flashing"
        );
        assert!(trace
            .events
            .lock()
            .unwrap()
            .contains(&"browser taskbar flash requested"));
        assert_eq!(vault.calls(), 0);
        let record = open_journal(&home.0).read_attempt(1).unwrap();
        assert_ne!(record.lifecycle, LifecycleState::Dispatched);
        let intent: AuthorizedLaunchIntent =
            serde_json::from_slice(&record.descriptor_bytes).unwrap();
        assert!(!profile_path(&intent).exists());
        return;
    }
    assert_eq!(reply["outcome"], "capture_pending", "{reply}");
    assert!(
        is_browser_foreground(browser_generation(&home.0)),
        "capture reported a handover without owning the foreground"
    );
    let record = open_journal(&home.0).read_attempt(1).unwrap();
    assert_eq!(record.lifecycle, LifecycleState::Dispatched);
    let intent: AuthorizedLaunchIntent = serde_json::from_slice(&record.descriptor_bytes).unwrap();
    assert_eq!(intent.profile.disposition, LaunchProfile::Capture);
    let profile = profile_path(&intent);
    assert!(profile.starts_with(service.capture_root().unwrap().join("profiles")));
    assert!(profile.is_dir());
    assert_eq!(vault.calls(), 0);
    // Let the first poll observe the fixture's credential field before the
    // synthetic page completes sign-in. No keyboard or person's login is used.
    tokio::time::sleep(Duration::from_millis(
        2 * crate::browser_session::HANDOFF_POLL_INTERVAL_MS,
    ))
    .await;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&sign_in)
        .unwrap();
    let late = capture_late(&planes, 501).await;
    assert_eq!(late["result"]["outcome"], "captured", "{late}");
    assert_eq!(vault.calls(), 1);
    assert_eq!(
        vault.request_params()[0]["cookie"],
        "ck_fixture=synthetic-capture-login"
    );
    assert_eq!(
        vault.request_params()[0]["consent_ref"],
        "el_windows_capture_fixture"
    );
    assert!(!late.to_string().contains("synthetic-capture-login"));
    assert!(!profile.exists(), "the deposit must follow disposal");
    assert_ne!(
        open_journal(&home.0).read_attempt(1).unwrap().lifecycle,
        LifecycleState::Dispatched
    );
    let events = trace.events.lock().unwrap();
    let at = |name| events.iter().position(|event| *event == name).unwrap();
    assert!(at("job zero active") < at("connection dropped"));
    assert!(at("connection dropped") < at("custody and journal settled"));
    std::fs::remove_file(sign_in).unwrap();
}

/// Chrome runs without a window here: the capture is refused before it would
/// show one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires native installed Chrome; runs headless under the Windows CI real-browser phase"]
async fn windows_browser_real_capture_tells_a_silent_page_from_a_hung_browser() {
    use crate::login_capture::real_browser_tests as capture;

    assert!(!crate::test_browser::windows_headful_ci());
    let home = TestHome::new();
    let mut config = explicit_config();
    // The capture takes this as the deadline of each single browser step.
    config.navigation_settle_deadline_ms = capture::LOAD_DEADLINE_MS;
    let (planes, _service, _trace, vault) = capture_fixture(
        &home,
        config,
        std::env::vars_os().collect(),
        &approving_consent(),
    );
    let accepted = planes.routes.get(4, 1).expect("the fixture binds a route");
    capture::a_page_that_never_answers_is_slow_and_not_a_hung_browser(&planes.capture, &accepted)
        .await;
    assert_eq!(vault.calls(), 0);
}

const ELICITATION: &str = "el_windows_capture_fixture";
const INACTIVE_REMEDY: &str = "The browser can't start: CortexKit isn't running in a signed-in Windows session. Sign in to Windows on this computer, then start CortexKit from that session.";

fn approving_consent() -> ScriptedConsent {
    let cingulate = ScriptedConsent::new();
    cingulate
        .raises(ELICITATION)
        .answered_in_call(ELICITATION, "allow");
    cingulate
}

fn capture_fixture(
    home: &TestHome,
    config: BrowserConfig,
    environment: Vec<(OsString, OsString)>,
    cingulate: &ScriptedConsent,
) -> (
    Planes,
    Arc<ProductionLaunchService>,
    Arc<LaunchTrace>,
    Arc<crate::login_capture::test_support::FakeVault>,
) {
    let (planes, service) = Planes::with_windows_browser_test_root(
        Arc::new(HealthState::new()),
        config,
        &home.0,
        DiscoveryRoots::new(None, None, None),
        environment,
    )
    .unwrap();
    let trace = Arc::new(LaunchTrace::default());
    *service._test_trace.lock().unwrap() = Some(Arc::clone(&trace));
    planes.routes.insert_for_test(
        4,
        1,
        AcceptedBindFacts::from_bind(
            &bind_identity_for_test(),
            crate::session_caller_principal_for_test(),
            Some(&json!({
                "agentProjectId":"test-project", "sessionKind":"primary",
                "effectiveCapabilityScope":["*"], "browserControlOperations":["browser.capture_login"],
            })),
            None,
            &RouteTarget::ToolProvider { module_id: "cerebellum".into() },
        ),
    );
    let planes = cingulate.wire(planes, 4, 1);
    let vault = vault_fixture().vault;
    planes
        .capture
        .set_vault(Arc::new(SharedFakeVault(Arc::clone(&vault))));
    (planes, service, trace, vault)
}

async fn capture_reply(planes: &Planes) -> Value {
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    capture_initial_reply(
        planes,
        &tx,
        &mut rx,
        501,
        json!({
            "browser":"own", "credential_domain":"127.0.0.1", "account":"synthetic",
            "login_url":"https://127.0.0.1/login", "fetch_url":"https://127.0.0.1/fetch",
        }),
    )
    .await
}

async fn refuses_before_capture_effects(active: bool, expected_remedy: &str) {
    let home = TestHome::new();
    let mut config = Planes::short_test_browser_config();
    config.executable_path = Some(home.0.join("not-chrome.exe"));
    let environment = std::env::vars_os()
        .filter(|(name, _)| !active || !name.eq_ignore_ascii_case("LOCALAPPDATA"))
        .collect();
    let cingulate = approving_consent();
    let (planes, service, trace, vault) = capture_fixture(&home, config, environment, &cingulate);
    *service._test_session_active.lock().unwrap() = Some(active);
    let root = service.capture_root().unwrap();
    assert!(!root.exists());

    let reply = capture_reply(&planes).await;
    assert_eq!(reply["outcome"], "capture_launch_failed", "{reply}");
    assert_eq!(reply["reason"], "windows_session_unavailable", "{reply}");
    assert_eq!(reply["remedy"], expected_remedy, "{reply}");
    assert!(
        !root.exists(),
        "the preflight must precede profile placement"
    );
    assert!(trace.events.lock().unwrap().is_empty());
    assert_eq!(vault.calls(), 0);
}

#[tokio::test]
async fn windows_capture_refuses_inactive_session_before_effects() {
    refuses_before_capture_effects(false, INACTIVE_REMEDY).await;
}

#[tokio::test]
async fn windows_capture_refuses_unusable_local_app_data_before_effects() {
    refuses_before_capture_effects(true, "The browser can't start: Windows didn't give CortexKit a usable local app data folder. Sign out of Windows and sign in again, then start CortexKit.").await;
}

#[tokio::test]
async fn windows_capture_rechecks_session_after_consent_wait() {
    let home = TestHome::new();
    let mut config = Planes::short_test_browser_config();
    config.executable_path = Some(home.0.join("not-chrome.exe"));
    let cingulate = ScriptedConsent::new();
    let (called, awaiting) = tokio::sync::oneshot::channel();
    let (answer, reply) = tokio::sync::oneshot::channel();
    cingulate.raises(ELICITATION).script.then(
        cingulate_client::wire::CONSENT_AWAIT,
        Reply::Controlled { called, reply },
    );
    let (planes, service, trace, vault) =
        capture_fixture(&home, config, std::env::vars_os().collect(), &cingulate);
    *service._test_session_active.lock().unwrap() = Some(true);
    let disconnect_and_answer = async {
        tokio::time::timeout(crate::test_support::HANG_GUARD, awaiting)
            .await
            .expect("capture should reach the consent wait")
            .unwrap();
        *service._test_session_active.lock().unwrap() = Some(false);
        answer
            .send(json!({"elicitation_id": ELICITATION, "state": "answered", "answered_choice_id": "allow"}))
            .unwrap();
    };
    let (reply, ()) = tokio::join!(capture_reply(&planes), disconnect_and_answer);
    assert_eq!(reply["outcome"], "capture_launch_failed", "{reply}");
    assert_eq!(reply["reason"], "windows_session_unavailable", "{reply}");
    assert_eq!(reply["remedy"], INACTIVE_REMEDY, "{reply}");
    assert!(trace.events.lock().unwrap().is_empty());
    assert_eq!(vault.calls(), 0);
}
