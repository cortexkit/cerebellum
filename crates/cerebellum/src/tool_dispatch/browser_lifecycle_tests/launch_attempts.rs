use super::*;
use crate::browser_session::{BrowserExitProbe, BrowserKiller, BrowserSessionLauncher};
use std::sync::atomic::AtomicUsize;
use std::sync::{mpsc, Mutex};
use tokio::sync::{oneshot, Notify};

const TEST_BOUND: Duration = Duration::from_secs(5);

#[derive(Default)]
struct ExitEvidence {
    reaps: AtomicUsize,
    cleanups: AtomicUsize,
    cleanup_dropped: Notify,
    fail_reap: bool,
}

struct UnpublishedProcess(Arc<ExitEvidence>);

impl OwnedBrowserProcess for UnpublishedProcess {
    fn shutdown_killer(&self) -> Option<Arc<dyn BrowserKiller>> {
        panic!("a stale transfer must not prepare a driver")
    }

    fn exit_probe(&self) -> Option<Arc<dyn BrowserExitProbe>> {
        panic!("a stale transfer must not prepare a driver")
    }

    fn generation_matches(&self) -> bool {
        false
    }

    fn generation_gone(&self) -> bool {
        true
    }

    fn request_graceful_termination(&mut self) -> Result<(), ProcessControlFailure> {
        panic!("the root already exited")
    }

    fn wait_for_exit(&mut self, _: Duration) -> Result<bool, ProcessControlFailure> {
        panic!("the root already exited")
    }

    fn force_terminate(&mut self) -> Result<(), ProcessControlFailure> {
        panic!("the root already exited")
    }

    fn wait_until_reaped(&mut self) -> Result<(), ProcessControlFailure> {
        self.0.reaps.fetch_add(1, Ordering::SeqCst);
        if self.0.fail_reap {
            return Err(ProcessControlFailure::new(ProcessControlStep::ReapWait));
        }
        Ok(())
    }
}

struct ObservedCleanup(Arc<ExitEvidence>);

impl SessionCleanup for ObservedCleanup {
    fn after_reap(&mut self) -> Result<SessionCleanupOutcome, CleanupStage> {
        assert_eq!(self.0.reaps.load(Ordering::SeqCst), 1);
        self.0.cleanups.fetch_add(1, Ordering::SeqCst);
        Ok(SessionCleanupOutcome::Complete)
    }
}

impl Drop for ObservedCleanup {
    fn drop(&mut self) {
        self.0.cleanup_dropped.notify_one();
    }
}

fn unpublished(fail_reap: bool) -> (LaunchedBrowser, Arc<ExitEvidence>) {
    let evidence = Arc::new(ExitEvidence {
        fail_reap,
        ..Default::default()
    });
    let browser = LaunchedBrowser {
        process: Box::new(UnpublishedProcess(Arc::clone(&evidence))),
        cleanup: Box::new(ObservedCleanup(Arc::clone(&evidence))),
        executable_identity_checkpoints:
            crate::browser_launch::ExecutableIdentityCheckpoints::AfterExecOnly,
    };
    (browser, evidence)
}

type LaunchResult = Result<LaunchedBrowser, Value>;

struct GatedLaunch {
    gate: Mutex<Option<(oneshot::Sender<()>, mpsc::Receiver<LaunchResult>)>>,
}

impl GatedLaunch {
    fn new() -> (Arc<Self>, oneshot::Receiver<()>, mpsc::Sender<LaunchResult>) {
        let (entered, started) = oneshot::channel();
        let (finish, result) = mpsc::channel();
        let service = Arc::new(Self {
            gate: Mutex::new(Some((entered, result))),
        });
        (service, started, finish)
    }
}

impl BrowserSessionLauncher for GatedLaunch {
    fn launch(&self, _: &AcceptedBindFacts, _: &str) -> LaunchResult {
        let (entered, result) = self.gate.lock().unwrap().take().unwrap();
        entered.send(()).unwrap();
        result.recv_timeout(TEST_BOUND).unwrap()
    }
}

async fn bounded<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(TEST_BOUND, future)
        .await
        .expect("launch interleaving did not complete")
}

fn assert_pending_slot(planes: &Planes, identity: &RouteIdentity, expected: &str) {
    assert!(matches!(
        planes
            .sessions
            .accept_dispatch(&identity.conversation_key, planes.lease_clock.as_ref()),
        DispatchAdmission::LaunchPending
    ));
    assert!(matches!(
        planes.sessions.acquire_launch_slot(&identity.conversation_key),
        LaunchSlot::Occupied { browser_session_id } if browser_session_id == expected
    ));
}

#[tokio::test]
async fn late_success_cannot_install_in_the_replacement_slot() {
    let config = Planes::short_test_browser_config();
    let (planes, facts) = planes_and_route(&config);
    let identity = &facts.identity;
    let key = &identity.conversation_key;
    let old = launch_slot(&planes, identity);
    let old_waiter = planes.sessions.guard_launch_attempt(key, &old);
    cerebellum_browser::for_tests::abandon_launch_attempt(&planes.sessions, key, &old);
    let new = launch_slot(&planes, identity);
    drop(old_waiter);
    assert_pending_slot(&planes, identity, &new);
    let (browser, evidence) = unpublished(false);

    let pending = PendingBrowser::new(browser, &config);
    let reply = publish_browser_launch(&planes, identity, &config, &old, pending).await;
    assert_eq!(reply, json!({"outcome":"internal_failure"}));
    assert_pending_slot(&planes, identity, &new);
    assert_eq!(evidence.reaps.load(Ordering::SeqCst), 1);
    assert_eq!(evidence.cleanups.load(Ordering::SeqCst), 1);

    let (browser, exited) = fake_browser();
    let pending = PendingBrowser::new(browser, &config);
    let reply = publish_browser_launch(&planes, identity, &config, &new, pending).await;
    assert_eq!(reply["browser_session_id"], new);
    update_page(&planes, identity).await.unwrap();
    assert_eq!(
        planes.sessions.close(key, &new, &config)["outcome"],
        "closed"
    );
    assert!(exited.load(Ordering::SeqCst));
}

#[tokio::test]
async fn late_refusal_cannot_abandon_the_replacement_slot() {
    let config = Planes::short_test_browser_config();
    let (planes, facts) = planes_and_route(&config);
    let identity = &facts.identity;
    for refusal in [
        json!({"outcome":"launch_cancelled"}),
        json!({"outcome":"identity_unverifiable", "reason_code":"executable_probe_failed"}),
    ] {
        let old = launch_slot(&planes, identity);
        let guard = planes
            .sessions
            .guard_launch_attempt(&identity.conversation_key, &old);
        let (service, started, finish) = GatedLaunch::new();
        let completion = start_browser_launch(&planes, &facts, &config, &old, service);
        bounded(started).await.unwrap();
        drop(guard);
        let new = launch_slot(&planes, identity);
        assert!(finish.send(Err(refusal.clone())).is_ok());
        assert_eq!(bounded(completion).await.unwrap(), refusal);
        assert_pending_slot(&planes, identity, &new);

        let (browser, _) = fake_browser();
        let pending = PendingBrowser::new(browser, &config);
        let reply = publish_browser_launch(&planes, identity, &config, &new, pending).await;
        assert_eq!(reply["outcome"], "launched");
        assert_eq!(
            planes
                .sessions
                .close(&identity.conversation_key, &new, &config)["outcome"],
            "closed"
        );
    }
}

#[tokio::test]
async fn dropping_the_launch_waiter_leaves_the_replacement_context_intact() {
    let config = Planes::short_test_browser_config();
    let (mut planes, mut facts) = planes_and_route(&config);
    planes.browser_choice = crate::browser_choice::BrowserChoice::Automatic {
        product: Default::default(),
    };
    facts.identity.profile_disposition = ProfileDisposition::Disposable;
    let (service, started, finish) = GatedLaunch::new();
    planes.launch_service = Some(service);
    let identity = &facts.identity;
    let key = &identity.conversation_key;
    let arguments = json!({});
    let mut waiter = Box::pin(handle_browser_control(
        browser_session::BROWSER_LAUNCH,
        &arguments,
        &facts,
        &planes,
    ));
    assert_eq!(
        waiter
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    );
    bounded(started).await.unwrap();
    let LaunchSlot::Occupied {
        browser_session_id: old,
    } = planes.sessions.acquire_launch_slot(key)
    else {
        panic!("the first launch must still be pending");
    };
    drop(waiter);

    let (new, exited) = launch(&planes, identity, &config).await;
    assert_ne!(old, new);
    planes.browser.record_dialog(identity).await.unwrap();
    let (browser, evidence) = unpublished(false);
    assert!(finish.send(Ok(browser)).is_ok());
    bounded(evidence.cleanup_dropped.notified()).await;
    assert_eq!(evidence.reaps.load(Ordering::SeqCst), 1);
    assert_eq!(evidence.cleanups.load(Ordering::SeqCst), 1);
    update_page(&planes, identity).await.unwrap();
    let reply = planes
        .browser
        .dispatch(
            identity,
            BrowserCapability::WaitFor,
            &json!({"deadline_ms": 0}),
        )
        .await;
    assert_eq!(reply["outcome"], "unsupported_js_dialog");
    assert!(
        !exited.load(Ordering::SeqCst),
        "the replacement process was stopped"
    );
    assert_eq!(
        planes.sessions.close(key, &new, &config)["outcome"],
        "closed"
    );
    assert!(exited.load(Ordering::SeqCst));
}

#[tokio::test]
async fn dropping_publication_before_it_gets_the_lane_reaps_only_once() {
    let config = Planes::short_test_browser_config();
    let (planes, facts) = planes_and_route(&config);
    let identity = &facts.identity;
    let key = &identity.conversation_key;
    let old = launch_slot(&planes, identity);
    let guard = planes.sessions.guard_launch_attempt(key, &old);
    let lane = planes.browser.lane_for_test(key).await;
    let (browser, evidence) = unpublished(false);
    let pending = PendingBrowser::new(browser, &config);
    let mut publication = Box::pin(publish_browser_launch(
        &planes, identity, &config, &old, pending,
    ));
    assert_eq!(
        publication
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    );
    drop(publication);
    drop(guard);

    // Reap does not wait behind the page lane, which is still held here.
    bounded(evidence.cleanup_dropped.notified()).await;
    assert_eq!(evidence.reaps.load(Ordering::SeqCst), 1);
    assert_eq!(evidence.cleanups.load(Ordering::SeqCst), 1);
    drop(lane);
    let (new, _) = launch(&planes, identity, &config).await;
    assert_ne!(new, old);
    assert_eq!(
        planes.sessions.close(key, &new, &config)["outcome"],
        "closed"
    );
}

#[tokio::test]
async fn an_unpublished_browser_without_exit_proof_keeps_custody() {
    let config = Planes::short_test_browser_config();
    let (planes, facts) = planes_and_route(&config);
    let identity = &facts.identity;
    let old = launch_slot(&planes, identity);
    cerebellum_browser::for_tests::abandon_launch_attempt(
        &planes.sessions,
        &identity.conversation_key,
        &old,
    );
    let new = launch_slot(&planes, identity);
    let (browser, evidence) = unpublished(true);
    let pending = PendingBrowser::new(browser, &config);
    let reply = publish_browser_launch(&planes, identity, &config, &old, pending).await;
    assert_eq!(reply, json!({"outcome":"cleanup_failure", "stage":"reap"}));
    assert_eq!(evidence.reaps.load(Ordering::SeqCst), 1);
    assert_eq!(evidence.cleanups.load(Ordering::SeqCst), 0);
    assert_pending_slot(&planes, identity, &new);
    cerebellum_browser::for_tests::abandon_launch_attempt(
        &planes.sessions,
        &identity.conversation_key,
        &new,
    );
}

struct GatedCleanup {
    entered: Option<oneshot::Sender<()>>,
    finish: mpsc::Receiver<()>,
}

impl SessionCleanup for GatedCleanup {
    fn after_reap(&mut self) -> Result<SessionCleanupOutcome, CleanupStage> {
        let _ = self.entered.take().unwrap().send(());
        self.finish
            .recv_timeout(TEST_BOUND)
            .map_err(|_| CleanupStage::CustodyRelease)?;
        Ok(SessionCleanupOutcome::Complete)
    }
}

#[tokio::test]
async fn cancellation_after_establishment_waits_for_retirement_and_returns_the_id() {
    let config = Planes::short_test_browser_config();
    let (planes, facts) = planes_and_route(&config);
    let identity = &facts.identity;
    let key = &identity.conversation_key;
    let id = launch_slot(&planes, identity);
    let _guard = planes.sessions.guard_launch_attempt(key, &id);
    let close = tokio::task::spawn_blocking({
        let sessions = planes.sessions.clone();
        let key = key.clone();
        let id = id.clone();
        let config = config.clone();
        move || sessions.close(&key, &id, &config)
    });
    bounded(tokio::task::spawn_blocking({
        let key = key.clone();
        let sessions = planes.sessions.clone();
        move || sessions.wait_until_terminal_for_test(&key)
    }))
    .await
    .unwrap();

    let (mut browser, exited) = fake_browser();
    let (entered, cleaning) = oneshot::channel();
    let (finish, allow_cleanup) = mpsc::channel();
    browser.cleanup = Box::new(GatedCleanup {
        entered: Some(entered),
        finish: allow_cleanup,
    });
    let pending = PendingBrowser::new(browser, &config);
    let mut publication = Box::pin(publish_browser_launch(
        &planes, identity, &config, &id, pending,
    ));
    assert_eq!(
        publication
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    );
    bounded(cleaning).await.unwrap();
    assert!(exited.load(Ordering::SeqCst));
    assert_eq!(
        publication
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    );
    finish.send(()).unwrap();
    assert_eq!(
        bounded(publication).await,
        json!({"outcome":"launch_cancelled", "browser_session_id":id})
    );
    assert_eq!(bounded(close).await.unwrap()["outcome"], "closed");
    let (new, _) = launch(&planes, identity, &config).await;
    assert_ne!(new, id);
    assert_eq!(
        planes.sessions.close(key, &new, &config)["outcome"],
        "closed"
    );
}
