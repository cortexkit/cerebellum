use crate::browser_choice::{BrowserChoice, BrowserProduct, BrowserSettings, PlaneInputs};
use crate::{
    browser_launch::ExecutableIdentityCheckpoints,
    browser_session::{BrowserSessionTerminalOutcome, LaunchedBrowser, SessionCleanupOutcome},
    HealthState, JournalPersistence, Planes,
};
use cerebellum_core::identity::{AcceptedBindFacts, ProfileDisposition, SessionKind};
use std::sync::Arc;
use subc_protocol::{BindIdentity, Principal, RouteTarget};

async fn assert_verified_launch(product: BrowserProduct) {
    use cerebellum_browser::for_tests::resolution::{ResolutionWorkers, TEST_LOCK};

    let _serial = TEST_LOCK.lock().await;
    assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    assert_eq!(
        std::env::var("RUNNER_ENVIRONMENT").as_deref(),
        Ok("github-hosted"),
        "run only on a provisioned, disposable runner"
    );
    let planes = Planes::with_browser_state_impl(
        Arc::new(HealthState::new()),
        JournalPersistence::Isolated,
        None,
        None,
        PlaneInputs::new(
            BrowserSettings {
                choice: BrowserChoice::Automatic {
                    product: product.clone(),
                },
                ..BrowserSettings::default()
            },
            true,
        ),
    );
    let config = planes.browser_config.as_ref().unwrap();
    assert_eq!(config.executable_path, None);
    assert_eq!(config.expected_identity, None);

    let mut route = AcceptedBindFacts::from_bind(
        &BindIdentity::new("native-browser-test", "native-browser-route"),
        Some(Principal::Reserved {
            module_id: "prefrontal".into(),
        }),
        None,
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    );
    route.identity.conversation_key = "native-browser-route".into();
    route.identity.agent_project_id = "native-browser-test".into();
    route.identity.profile_disposition = ProfileDisposition::Disposable;
    route.identity.session_kind = SessionKind::Subagent;
    route.agent_project_id_attested = true;
    route.session_kind_attested = true;
    route.acts_as_agent = true;

    #[cfg(windows)]
    let spawns = cerebellum_browser::for_tests::windows::spawn_attempts();
    let LaunchedBrowser {
        mut process,
        mut cleanup,
        executable_identity_checkpoints,
    } = planes
        .launch_service
        .as_ref()
        .expect("a supported Automatic launcher")
        .launch(&route, "native-browser-attempt")
        .unwrap_or_else(|refusal| panic!("native Automatic {product:?} launch refused: {refusal}"));
    let was_running = process.generation_matches();
    process
        .force_terminate()
        .expect("terminate the test browser");
    process.wait_until_reaped().expect("reap the test browser");
    drop(process);
    cleanup.set_terminal_outcome(BrowserSessionTerminalOutcome::Closed);
    assert_eq!(
        cleanup.after_reap().unwrap(),
        SessionCleanupOutcome::Complete
    );

    assert!(was_running, "the verified browser must reach readiness");
    assert_eq!(
        executable_identity_checkpoints,
        ExecutableIdentityCheckpoints::BeforeSpawnAndAfterExec
    );
    #[cfg(windows)]
    assert_eq!(
        cerebellum_browser::for_tests::windows::spawn_attempts(),
        spawns + 1
    );
    ResolutionWorkers::shared().wait_until_idle().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "ci: requires the hosted Ubuntu Chrome Stable package and private Xvfb display"]
async fn linux_browser_real_automatic_launches_ubuntu_chrome() {
    assert_verified_launch(BrowserProduct::ChromeStable).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "ci: requires the hosted Debian Chromium package and private Xvfb display"]
async fn linux_browser_real_automatic_launches_debian_chromium() {
    assert_verified_launch(BrowserProduct::DebianChromium).await;
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "ci: requires hosted native Chrome Stable in a standard Windows install location"]
async fn windows_browser_real_automatic_launches_installed_chrome() {
    assert_verified_launch(BrowserProduct::ChromeStable).await;
}
