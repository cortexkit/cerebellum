use super::*;
use crate::browser::{navigation::CdpNavigationDriver, BrowserCapability, BrowserError};
use crate::browser_launch_readiness::{CdpPipeIo, PipeRead};
use crate::browser_session::{
    CleanupStage, DispatchAdmission, LaunchSlot, LaunchedBrowser, OwnedBrowserProcess,
    ProcessControlFailure, ProcessControlStep, SessionCleanup, SessionCleanupOutcome,
};
use crate::cdp::{CdpFrameDecoder, CdpTransport};
use cerebellum_browser::for_tests::{
    publish_pending_browser, PendingBrowserFixture as PendingBrowser,
};
use cerebellum_core::identity::RouteIdentity;
use std::future::Future;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::Instant;

mod launch_attempts;

fn start_browser_launch(
    planes: &Planes,
    accepted: &AcceptedBindFacts,
    config: &BrowserConfig,
    session_id: &str,
    service: Arc<dyn browser_session::BrowserSessionLauncher>,
) -> tokio::task::JoinHandle<Value> {
    crate::browser_launch::start_browser_launch(
        planes.browser.clone(),
        planes.sessions.clone(),
        planes.lease_clock.clone(),
        accepted,
        config,
        session_id,
        service,
    )
}

async fn publish_browser_launch(
    planes: &Planes,
    identity: &RouteIdentity,
    config: &BrowserConfig,
    session_id: &str,
    pending: PendingBrowser,
) -> Value {
    publish_pending_browser(
        &planes.browser,
        &planes.sessions,
        &planes.lease_clock,
        identity,
        config,
        session_id,
        pending,
    )
    .await
}

struct FakePipe(Arc<AtomicBool>);

impl CdpPipeIo for FakePipe {
    fn write_frame(&mut self, bytes: &[u8]) -> io::Result<()> {
        let frame: Value = serde_json::from_slice(bytes.strip_suffix(&[0]).unwrap()).unwrap();
        assert_eq!(frame["method"], "Browser.close");
        self.0.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn write_frame_until(&mut self, bytes: &[u8], _: Instant) -> io::Result<()> {
        self.write_frame(bytes)
    }

    fn read(&mut self, _: &mut [u8]) -> io::Result<PipeRead> {
        Ok(if self.0.load(Ordering::SeqCst) {
            PipeRead::Closed
        } else {
            PipeRead::WouldBlock
        })
    }
}

struct FakeBrowser {
    driver: CdpNavigationDriver<FakePipe>,
    exited: Arc<AtomicBool>,
}

impl OwnedBrowserProcess for FakeBrowser {
    fn generation_matches(&self) -> bool {
        !self.exited.load(Ordering::SeqCst)
    }

    fn request_graceful_termination(&mut self) -> Result<(), ProcessControlFailure> {
        self.driver
            .request_browser_close(Instant::now() + Duration::from_secs(1))
            .map_err(|_| ProcessControlFailure::new(ProcessControlStep::GracefulCloseRequest))
    }

    fn wait_for_exit(&mut self, _: Duration) -> Result<bool, ProcessControlFailure> {
        Ok(self.generation_gone())
    }

    fn force_terminate(&mut self) -> Result<(), ProcessControlFailure> {
        panic!("the fake process exits on Browser.close")
    }

    fn wait_until_reaped(&mut self) -> Result<(), ProcessControlFailure> {
        assert!(self.generation_gone());
        Ok(())
    }
}

struct FakeCleanup;

impl SessionCleanup for FakeCleanup {
    fn after_reap(&mut self) -> Result<SessionCleanupOutcome, CleanupStage> {
        Ok(SessionCleanupOutcome::Complete)
    }
}

fn fake_browser() -> (LaunchedBrowser, Arc<AtomicBool>) {
    let exited = Arc::new(AtomicBool::new(false));
    let browser = LaunchedBrowser {
        process: Box::new(FakeBrowser {
            driver: CdpNavigationDriver::new(
                FakePipe(Arc::clone(&exited)),
                CdpTransport::new(),
                CdpFrameDecoder::default(),
            ),
            exited: Arc::clone(&exited),
        }),
        cleanup: Box::new(FakeCleanup),
        executable_identity_checkpoints:
            crate::browser_launch::ExecutableIdentityCheckpoints::AfterExecOnly,
    };
    (browser, exited)
}

fn planes_and_route(config: &BrowserConfig) -> (Planes, AcceptedBindFacts) {
    let planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        Some(config.clone()),
        JournalPersistence::Isolated,
    );
    let mut facts = AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("test", "page-lifecycle"),
        Some(subc_protocol::Principal::Direct),
        Some(&json!({"agentProjectId":"test-project", "sessionKind":"primary"})),
        None,
        &subc_protocol::RouteTarget::ToolProvider {
            module_id: "cerebellum".to_owned(),
        },
    );
    facts.identity.witness = fixture_dispatch_witness();
    (planes, facts)
}

fn launch_slot(planes: &Planes, identity: &RouteIdentity) -> String {
    match planes
        .sessions
        .acquire_launch_slot(&identity.conversation_key)
    {
        LaunchSlot::Acquired { browser_session_id } => browser_session_id,
        _ => panic!("expected a launch slot"),
    }
}

async fn launch(
    planes: &Planes,
    identity: &RouteIdentity,
    config: &BrowserConfig,
) -> (String, Arc<AtomicBool>) {
    let id = launch_slot(planes, identity);
    let (browser, exited) = fake_browser();
    let pending = PendingBrowser::new(browser, config);
    let reply = publish_browser_launch(planes, identity, config, &id, pending).await;
    assert_eq!(reply["outcome"], "launched", "{reply}");
    (id, exited)
}

async fn update_page(planes: &Planes, identity: &RouteIdentity) -> Result<(), BrowserError> {
    planes
        .browser
        .same_document_url(
            identity,
            "https://example.test/",
            crate::snapshot_store::SameDocumentChange::ReplaceState,
        )
        .await
}

#[tokio::test]
async fn page_calls_cannot_be_admitted_until_the_relaunch_context_is_installed() {
    let config = Planes::short_test_browser_config();
    let (planes, facts) = planes_and_route(&config);
    let identity = &facts.identity;
    let key = &identity.conversation_key;
    let (old_id, _) = launch(&planes, identity, &config).await;
    assert_eq!(
        planes.sessions.close(key, &old_id, &config)["outcome"],
        "closed"
    );

    let lane = planes.browser.lane_for_test(key).await;
    let id = launch_slot(&planes, identity);
    let (browser, _) = fake_browser();
    let pending = PendingBrowser::new(browser, &config);
    let mut launch = std::pin::pin!(publish_browser_launch(
        &planes, identity, &config, &id, pending
    ));
    assert_eq!(
        launch
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    );
    assert!(
        matches!(
            planes
                .sessions
                .accept_dispatch(key, planes.lease_clock.as_ref()),
            DispatchAdmission::LaunchPending
        ),
        "a call was admissible while launch could not acquire the context lane"
    );

    drop(lane);
    assert_eq!(launch.await["outcome"], "launched");
    update_page(&planes, identity).await.unwrap();
}

#[tokio::test]
async fn repeating_an_old_close_does_not_end_the_new_context() {
    let config = Planes::short_test_browser_config();
    let (planes, facts) = planes_and_route(&config);
    let (old_id, _) = launch(&planes, &facts.identity, &config).await;
    let close = json!({"browser_session_id": old_id});
    assert_eq!(
        handle_browser_control(browser_session::BROWSER_CLOSE, &close, &facts, &planes).await
            ["outcome"],
        "closed"
    );
    let (new_id, _) = launch(&planes, &facts.identity, &config).await;
    assert_ne!(close["browser_session_id"], new_id);
    assert_eq!(
        handle_browser_control(browser_session::BROWSER_CLOSE, &close, &facts, &planes).await
            ["outcome"],
        "closed"
    );
    update_page(&planes, &facts.identity)
        .await
        .expect("closing the old ID cannot remove the new context");
}

#[tokio::test]
async fn relaunch_discards_unread_events_from_the_previous_browser() {
    let config = Planes::short_test_browser_config();
    let (planes, facts) = planes_and_route(&config);
    let identity = &facts.identity;
    let (old_id, _) = launch(&planes, identity, &config).await;
    planes.browser.record_download(identity).await.unwrap();
    // Let relaunch win the lane before the old session's context cleanup.
    assert_eq!(
        planes
            .sessions
            .close(&identity.conversation_key, &old_id, &config)["outcome"],
        "closed"
    );
    launch(&planes, identity, &config).await;
    planes.browser.record_dialog(identity).await.unwrap();

    let reply = planes
        .browser
        .dispatch(
            identity,
            BrowserCapability::WaitFor,
            &json!({"deadline_ms": 0}),
        )
        .await;
    assert_eq!(reply["outcome"], "unsupported_js_dialog", "{reply}");
}

#[tokio::test]
async fn exit_sweep_retires_the_page_context() {
    let config = Planes::short_test_browser_config();
    let (planes, facts) = planes_and_route(&config);
    let identity = &facts.identity;
    let (_, exited) = launch(&planes, identity, &config).await;
    update_page(&planes, identity).await.unwrap();
    exited.store(true, Ordering::SeqCst);
    sweep(&planes, &config).await;
    assert_ended(&planes, identity, "browser_crashed").await;
}

#[tokio::test]
async fn idle_expiry_retires_the_page_context() {
    let config = BrowserConfig {
        browser_idle_timeout_ms: 0,
        ..Planes::short_test_browser_config()
    };
    let (planes, facts) = planes_and_route(&config);
    let identity = &facts.identity;
    let (_, exited) = launch(&planes, identity, &config).await;
    update_page(&planes, identity).await.unwrap();
    sweep(&planes, &config).await;
    assert!(
        exited.load(Ordering::SeqCst),
        "idle expiry must send Browser.close"
    );
    assert_ended(&planes, identity, "idle_expired").await;
}

async fn sweep(planes: &Planes, config: &BrowserConfig) {
    planes
        .browser
        .sweep_owned_contexts(
            planes.sessions.clone(),
            Arc::clone(&planes.lease_clock),
            config.clone(),
        )
        .await;
}

async fn assert_ended(planes: &Planes, identity: &RouteIdentity, expected: &str) {
    let status = planes.sessions.status(
        &identity.conversation_key,
        planes.lease_clock.as_ref(),
        std::time::SystemTime::now(),
    );
    assert_eq!(status["terminal_outcome"], expected, "{status}");
    assert!(
        matches!(
            update_page(planes, identity).await,
            Err(BrowserError::NoSession)
        ),
        "the old page context was retained"
    );
}
