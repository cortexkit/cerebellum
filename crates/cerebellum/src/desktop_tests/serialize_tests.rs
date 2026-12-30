use super::*;
use crate::test_support::HANG_GUARD;
use crate::*;
use cerebellum_computer::app_state::source::{
    AppStateReadError, AppStateSource, BundleSignature, ElementActionError, ElementHandle,
    HitScope, InstalledApp, InstalledApps, OpenAppBounds, OpenedApp, RawAppState, RawElement,
    ReadBounds, RunningApp,
};
use cerebellum_computer::platform::{ProcessGrant, TargetResolution};
use cerebellum_core::call_queue::GAP_LIMIT;
use cerebellum_core::journal::{ComputerOrderRecord, ComputerOrdering};
use cerebellum_desktop::for_tests::quarantine::QuarantineFixture;
use cerebellum_desktop::for_tests::root::{serializer_for, serializer_permits, worker_registry};
use cerebellum_desktop::for_tests::serialize::*;
use std::collections::HashSet;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;
use subc_protocol::{Frame, FrameType};
use tokio::io::DuplexStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

const APP: &str = "com.example.Editor";
const OTHER: &str = "com.example.Viewer";

struct Running {
    desk: Arc<Desk>,
}
impl crate::computer_capability::apps::TargetResolver for Running {
    fn resolve(&self, bundle_identity: &str) -> TargetResolution {
        if !self.desk.is_running(bundle_identity) {
            return TargetResolution::NotRunning;
        }
        TargetResolution::Resolved(ProcessGrant {
            pid: if bundle_identity == APP { 42 } else { 43 },
            bundle_identity: bundle_identity.to_string(),
            process_generation_evidence: "fixture-generation".into(),
        })
    }
    fn app_code(&self, _: &ProcessGrant) -> Arc<dyn computer_grants::AppCode> {
        Arc::new(computer_grants::SignedByFixtureTeam)
    }
}

#[derive(Debug, PartialEq)]
enum Event {
    Start(usize),
    End(usize),
    LaunchStarted(String),
    PressStarted(usize),
}

/// Each read reports its invocation number through a different real reply:
/// the first reads an unreadable subtree, the second sees a vanished app.
/// This makes wire correlation, not just task start order, observable.
struct Desk {
    scroll_recipient: AtomicBool,
    reads: AtomicUsize,
    unreadable_reads: AtomicBool,
    events: mpsc::UnboundedSender<Event>,
    released: (Mutex<bool>, Condvar),
    hits: AtomicUsize,
    hits_returned: AtomicUsize,
    hit_started: mpsc::UnboundedSender<usize>,
    hit_released: (Mutex<bool>, Condvar),
    scripted_installed: Mutex<Option<Vec<InstalledApp>>>,
    scripted_running: Mutex<Option<HashSet<String>>>,
    launch_blocked: AtomicBool,
    launch_released: (Mutex<bool>, Condvar),
    running_queries: AtomicUsize,
    read_targets: Mutex<Vec<String>>,
    presses: AtomicUsize,
    press_released: (Mutex<bool>, Condvar),
}
impl Desk {
    fn release_press(&self) {
        *self.press_released.0.lock().unwrap() = true;
        self.press_released.1.notify_all();
    }

    fn script_apps(&self, installed: Vec<InstalledApp>, running: &[&str]) {
        *self.scripted_installed.lock().unwrap() = Some(installed);
        *self.scripted_running.lock().unwrap() =
            Some(running.iter().map(|bundle| (*bundle).to_string()).collect());
        *self.launch_released.0.lock().unwrap() = false;
        self.launch_blocked.store(true, Ordering::SeqCst);
    }

    fn is_running(&self, bundle_identity: &str) -> bool {
        self.scripted_running
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(|running| running.contains(bundle_identity))
    }

    fn release_hit(&self) {
        *self.hit_released.0.lock().unwrap() = true;
        self.hit_released.1.notify_all();
    }

    fn release(&self) {
        *self.released.0.lock().unwrap() = true;
        self.released.1.notify_all();
    }

    fn release_launch(&self) {
        *self.launch_released.0.lock().unwrap() = true;
        self.launch_released.1.notify_all();
    }
}
/// The window-server number of the window `move_request`'s image shows.
const MOVE_IMAGE_WINDOW: u32 = 1;

struct ReleaseHit(Arc<Desk>);
impl Drop for ReleaseHit {
    fn drop(&mut self) {
        self.0.release_hit();
    }
}

impl AppStateSource for Desk {
    fn reports_screen_geometry(&self) -> bool {
        true
    }
    fn element_frame(&self, _: &ElementHandle) -> Option<[f64; 4]> {
        Some([10.0, 10.0, 20.0, 20.0])
    }
    fn display_frames(&self) -> Option<Vec<[f64; 4]>> {
        Some(vec![[0.0, 0.0, 100.0, 100.0]])
    }
    fn element_facts(
        &self,
        _: &ElementHandle,
    ) -> Result<cerebellum_computer::app_state::source::ElementFacts, ElementActionError> {
        Ok(cerebellum_computer::app_state::source::ElementFacts {
            pid: Some(42),
            role: Some("AXButton".into()),
            subrole: None,
            title: Some("Go".into()),
            actions: vec!["AXPress".into()],
            value_settable: false,
            selected_text_settable: false,
        })
    }
    /// Every press is counted; each waits until the test releases it.
    fn press(&self, _: &ElementHandle) -> Result<(), ElementActionError> {
        let number = self.presses.fetch_add(1, Ordering::SeqCst) + 1;
        self.events.send(Event::PressStarted(number)).unwrap();
        let (released, _) = self
            .press_released
            .1
            .wait_timeout_while(
                self.press_released.0.lock().unwrap(),
                Duration::from_secs(30),
                |released| !*released,
            )
            .unwrap();
        drop(released);
        Ok(())
    }
    fn element_at(
        &self,
        scope: HitScope,
        _: (f64, f64),
    ) -> Result<Option<(ElementHandle, Option<u32>)>, ElementActionError> {
        if self.scroll_recipient.load(Ordering::SeqCst) && matches!(scope, HitScope::SystemWide) {
            return Ok(Some((RawElement::fixture(1, "AXWindow").handle, Some(42))));
        }
        let number = self.hits.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.hit_started.send(number);
        if number == 1 {
            let (released, timeout) = self
                .hit_released
                .1
                .wait_timeout_while(
                    self.hit_released.0.lock().unwrap(),
                    Duration::from_secs(10),
                    |released| !*released,
                )
                .unwrap();
            drop(released);
            assert!(!timeout.timed_out(), "scripted hit test was never released");
        }
        self.hits_returned.fetch_add(1, Ordering::SeqCst);
        Ok(None)
    }
    /// The window `move_request`'s image shows is on top everywhere, so
    /// a move reaches its placement hit tests.
    fn topmost_window_at(&self, _: (f64, f64)) -> Option<u32> {
        Some(MOVE_IMAGE_WINDOW)
    }
    fn cursor_position(&self) -> Option<(f64, f64)> {
        self.scroll_recipient
            .load(Ordering::SeqCst)
            .then_some((0.0, 0.0))
    }
    fn pointer_recipient(&self, _: (f64, f64)) -> Result<Option<u32>, &'static str> {
        Ok(self
            .scroll_recipient
            .load(Ordering::SeqCst)
            .then_some(MOVE_IMAGE_WINDOW))
    }
    fn element_window_number(&self, _: &ElementHandle) -> Option<u32> {
        self.scroll_recipient
            .load(Ordering::SeqCst)
            .then_some(MOVE_IMAGE_WINDOW)
    }
    fn running_apps(&self) -> Result<Vec<RunningApp>, AppStateReadError> {
        self.running_queries.fetch_add(1, Ordering::SeqCst);
        let scripted = self.scripted_installed.lock().unwrap().clone();
        let Some(installed) = scripted else {
            return Ok(vec![RunningApp {
                name: "Editor".into(),
                bundle_identity: APP.into(),
                pid: 42,
                frontmost: true,
            }]);
        };
        let running = self.scripted_running.lock().unwrap();
        let running = running.as_ref().expect("scripted running inventory");
        Ok(installed
            .into_iter()
            .filter(|app| running.contains(&app.bundle_identity))
            .map(|app| RunningApp {
                name: app.name,
                pid: if app.bundle_identity == APP { 42 } else { 43 },
                bundle_identity: app.bundle_identity,
                frontmost: false,
            })
            .collect())
    }

    fn installed_apps(&self, _: Duration) -> InstalledApps {
        InstalledApps {
            apps: self
                .scripted_installed
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_default(),
            complete: true,
        }
    }

    fn bundle_signature(&self, _: &InstalledApp) -> Result<BundleSignature, AppStateReadError> {
        Ok(BundleSignature {
            signed: true,
            ad_hoc: false,
            team_id: Some("fixture-team".into()),
            designated_requirement: Some("fixture-requirement".into()),
            apple_anchored: false,
            publisher: None,
        })
    }

    fn bundle_satisfies(&self, _: &InstalledApp, _: &str) -> bool {
        true
    }

    fn open_app(
        &self,
        app: &InstalledApp,
        _: OpenAppBounds,
    ) -> Result<OpenedApp, cerebellum_computer::app_state::source::OpenAppError> {
        if self.launch_blocked.load(Ordering::SeqCst) {
            self.events
                .send(Event::LaunchStarted(app.bundle_identity.clone()))
                .unwrap();
            let (released, timeout) = self
                .launch_released
                .1
                .wait_timeout_while(
                    self.launch_released.0.lock().unwrap(),
                    Duration::from_secs(5),
                    |released| !*released,
                )
                .unwrap();
            assert!(
                !timeout.timed_out(),
                "scripted app launch was never released"
            );
            drop(released);
            self.scripted_running
                .lock()
                .unwrap()
                .as_mut()
                .expect("scripted running inventory")
                .insert(app.bundle_identity.clone());
        }
        Ok(OpenedApp {
            pid: if app.bundle_identity == APP { 42 } else { 43 },
            already_running: false,
            has_window: true,
            frontmost: false,
            process_started_ms: 50,
            first_window_ms: Some(100),
        })
    }
    fn read_app_state(
        &self,
        target: &ProcessGrant,
        _: ReadBounds,
    ) -> Result<RawAppState, AppStateReadError> {
        self.read_targets
            .lock()
            .unwrap()
            .push(target.bundle_identity.clone());
        let number = self.reads.fetch_add(1, Ordering::SeqCst) + 1;
        self.events.send(Event::Start(number)).unwrap();
        let (released, timeout) = self
            .released
            .1
            .wait_timeout_while(
                self.released.0.lock().unwrap(),
                Duration::from_secs(5),
                |released| !*released,
            )
            .unwrap();
        assert!(!timeout.timed_out(), "scripted desk was never released");
        drop(released);
        self.events.send(Event::End(number)).unwrap();
        Err(
            if number == 1 || self.unreadable_reads.load(Ordering::SeqCst) {
                AppStateReadError::Unreadable
            } else {
                AppStateReadError::TargetGone
            },
        )
    }
}

struct Rig {
    planes: Planes,
    desk: Arc<Desk>,
    events: mpsc::UnboundedReceiver<Event>,
    hit_events: mpsc::UnboundedReceiver<usize>,
    wire: DuplexStream,
    replies: mpsc::Receiver<Frame>,
    dispatch: JoinHandle<Result<(), ModuleError>>,
}
fn frame(ty: FrameType, channel: u16, corr: u64, body: Value) -> Frame {
    Frame::build(
        ty,
        wire::control_flags(),
        channel,
        if channel == 0 { 0 } else { 1 },
        corr,
        if matches!(ty, FrameType::Cancel | FrameType::Goodbye) {
            Vec::new()
        } else {
            serde_json::to_vec(&body).unwrap()
        },
    )
    .unwrap()
}
fn request(channel: u16, corr: u64, app: &str) -> Frame {
    frame(
        FrameType::Request,
        channel,
        corr,
        serde_json::json!({
            "name": "computer_use", "arguments": {"action": "read_state", "target": app},
        }),
    )
}
fn positioned(corr: u64, message: &str, index: Value) -> Frame {
    let mut body: Value = serde_json::from_slice(&request(7, corr, APP).body).unwrap();
    body["origin"] = serde_json::json!({
        "carrier": {"kind": "direct"}, "call_key": format!("call-{corr}"),
        "message_position": {"message_id": message, "index": index},
    });
    frame(FrameType::Request, 7, corr, body)
}
fn press_request(channel: u16, corr: u64, ids: &[String]) -> Frame {
    frame(
        FrameType::Request,
        channel,
        corr,
        serde_json::json!({
            "name": "computer_use",
            "arguments": {"action": "press_element", "element_ids": ids},
        }),
    )
}
/// A read_state whose zoom names nothing: it is admitted and checked like
/// any read, then answers `stale_element` without reading the desk.
fn unread_request(channel: u16, corr: u64, app: &str) -> Frame {
    let mut body: Value = serde_json::from_slice(&request(channel, corr, app).body).unwrap();
    body["arguments"]["zoom"] = serde_json::json!("zz999999");
    frame(FrameType::Request, channel, corr, body)
}
fn outcome(frame: &Frame) -> Value {
    assert_eq!(frame.header.ty, FrameType::Response, "{frame:?}");
    serde_json::from_slice(&frame.body).unwrap()
}
fn open_request(channel: u16, corr: u64, app: &str) -> Frame {
    frame(
        FrameType::Request,
        channel,
        corr,
        serde_json::json!({
            "name": "computer_use", "arguments": {"action": "open_app", "target": app},
        }),
    )
}
fn installed_app(name: &str, bundle_identity: &str) -> InstalledApp {
    InstalledApp {
        name: name.into(),
        bundle_identity: bundle_identity.into(),
        path: std::path::PathBuf::from(format!("/fixture/{name}.app")),
        version: None,
        build_version: None,
        #[cfg(windows)]
        windows_entry: None,
    }
}
fn bind(planes: &Planes, channel: u16, session: &str) {
    planes.routes.insert(channel, 1, AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("fixture", session.to_string()),
        session_caller_principal_for_test(),
        Some(&serde_json::json!({"agentProjectId": "fixture-project", "sessionKind": "primary", "effectiveCapabilityScope": ["*"]})),
        Some(&["elicitation".to_string()]),
        &subc_protocol::RouteTarget::ToolProvider { module_id: "cerebellum".into() },
    ).with_scope(Some(cerebellum_permissions::computer_grants::tests::stamp("fixture-project"))));
}
struct SlowDispatch {
    armed: Arc<AtomicBool>,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

fn rig(second_conversation: bool, slowed: Option<SlowDispatch>) -> Rig {
    let (events_tx, events) = mpsc::unbounded_channel();
    let (hit_started, hit_events) = mpsc::unbounded_channel();
    let desk = Arc::new(Desk {
        scroll_recipient: AtomicBool::new(false),
        reads: AtomicUsize::new(0),
        unreadable_reads: AtomicBool::new(false),
        events: events_tx,
        released: (Mutex::new(false), Condvar::new()),
        hits: AtomicUsize::new(0),
        hits_returned: AtomicUsize::new(0),
        hit_started,
        hit_released: (Mutex::new(true), Condvar::new()),
        scripted_installed: Mutex::new(None),
        scripted_running: Mutex::new(None),
        launch_blocked: AtomicBool::new(false),
        launch_released: (Mutex::new(true), Condvar::new()),
        running_queries: AtomicUsize::new(0),
        read_targets: Mutex::new(Vec::new()),
        presses: AtomicUsize::new(0),
        press_released: (Mutex::new(false), Condvar::new()),
    });
    let mut planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::default()),
        None,
        JournalPersistence::Isolated,
    );
    planes.management = Arc::new(management::ManagementPlane::new(Arc::new(Running {
        desk: desk.clone(),
    })));
    planes.computer = Ok(Arc::new(
        ComputerPlane::with_synthetic_driver(|| {
            NativeComputerPlatformDriver::default().without_expected_post_condition()
        })
        .with_permission_liveness(cerebellum_desktop::for_tests::permissions::live_for_test())
        .with_session_lock_for_test(Some(false))
        .with_app_state_source(desk.clone()),
    ));
    planes.computer_admitted = Arc::new(
        [
            "computer.read_state",
            "computer.list_apps",
            "computer.open_app",
            "computer.takeover_move",
            "computer.takeover_scroll",
            "computer.keys",
            "computer.press_element",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
    );
    bind(&planes, 7, "one");
    bind(&planes, 8, if second_conversation { "two" } else { "one" });
    planes = crate::computer_grants_wire_tests::install_cards(planes, 7, 1);
    if let Some(SlowDispatch {
        armed,
        entered,
        release,
    }) = slowed
    {
        planes.route_test_handler = Some(Arc::new(move || {
            let first = armed.swap(false, Ordering::SeqCst);
            let entered = entered.clone();
            let release = release.clone();
            Box::pin(async move {
                if first {
                    entered.notify_one();
                    release.notified().await;
                }
            })
        }));
    }
    let (wire, mut input) = tokio::io::duplex(8192);
    let (tx, replies) = mpsc::channel(32);
    let served = planes.clone();
    let dispatch = tokio::spawn(async move {
        let health = served.health.clone();
        let clock = health.clock().clone();
        let mut idle = PeriodicIdleWake {
            period: Duration::from_secs(1),
        };
        run_dispatch_loop(&mut input, &health, &clock, &mut idle, move |frame| {
            let planes = served.clone();
            let tx = tx.clone();
            async move { handle_frame(frame, &tx, &planes).await }
        })
        .await
    });
    Rig {
        planes,
        desk,
        events,
        hit_events,
        wire,
        replies,
        dispatch,
    }
}
impl Rig {
    async fn ordering_ready(&mut self) {
        self.grant(7, APP).await;
        self.desk.unreadable_reads.store(true, Ordering::SeqCst);
        self.desk.release();
        clear_entered_positions(serializer_for(self.planes.computer.as_ref().unwrap()));
    }

    fn entries(&self) -> Vec<ComputerOrderRecord> {
        entered_positions(serializer_for(self.planes.computer.as_ref().unwrap()))
    }

    async fn wait_entries(&self, count: usize) {
        while self.entries().len() < count {
            tokio::task::yield_now().await;
        }
    }

    async fn responses(&mut self, count: usize) -> Vec<u64> {
        let mut correlations = Vec::new();
        for _ in 0..count {
            let reply = self.reply().await;
            assert_eq!(reply.header.ty, FrameType::Response);
            correlations.push(reply.header.corr);
        }
        correlations
    }

    fn block_hit(&self) -> ReleaseHit {
        *self.desk.hit_released.0.lock().unwrap() = false;
        ReleaseHit(self.desk.clone())
    }

    fn move_request(&self, channel: u16, corr: u64) -> Frame {
        use cerebellum_computer::app_state::{image::ImageMapping, session::RegisteredImage};
        let conversation = self
            .planes
            .routes
            .get(channel, 1)
            .unwrap()
            .identity
            .conversation_key;
        let image = self
            .planes
            .management
            .apps
            .app_state_sessions()
            .register_window_image(
                &conversation,
                RegisteredImage {
                    bundle_identity: APP.to_string(),
                    pid: 42,
                    process_generation: "fixture-generation".into(),
                    width_px: 100,
                    height_px: 100,
                    mapping: ImageMapping::for_window(
                        (0.0, 0.0),
                        (100.0, 100.0),
                        (100, 100),
                        (100, 100),
                    )
                    .unwrap(),
                },
                MOVE_IMAGE_WINDOW,
            );
        frame(
            FrameType::Request,
            channel,
            corr,
            serde_json::json!({
                "name": "computer_use", "arguments": {"action": "takeover_move", "image_id": image, "to": {"x": 10, "y": 20}},
            }),
        )
    }

    async fn hit_started(&mut self) {
        assert_eq!(
            tokio::time::timeout(HANG_GUARD, self.hit_events.recv())
                .await
                .expect("resolution reached the scripted hit test"),
            Some(1)
        );
    }

    async fn fast_reply(&mut self) -> Frame {
        tokio::time::timeout(HANG_GUARD, self.replies.recv())
            .await
            .expect("frame reader and cancellation remain responsive during resolution")
            .unwrap()
    }

    async fn send(&mut self, frame: Frame) {
        subc_transport::write_frame(&mut self.wire, &frame)
            .await
            .unwrap();
    }
    async fn reply(&mut self) -> Frame {
        loop {
            let frame = tokio::time::timeout(HANG_GUARD, self.replies.recv())
                .await
                .expect("wire reply arrived promptly")
                .unwrap();
            if let Some(response) = crate::computer_grants_wire_tests::scope_reply(&frame) {
                self.send(response).await;
                continue;
            }
            return frame;
        }
    }
    async fn event(&mut self) -> Event {
        tokio::time::timeout(HANG_GUARD, self.events.recv())
            .await
            .expect("desk event arrived promptly")
            .unwrap()
    }
    async fn allow(&mut self, question: &Frame) {
        assert!(self.planes.consent_test.as_ref().unwrap().answer(
            question.header.corr,
            crate::cingulate_client::ScriptedAnswer::Answered(
                serde_json::json!({"decision":"allow_30m"})
            )
        ));
    }
    async fn start_held_launch(&mut self, channel: u16, corr: u64, app: &str) {
        self.send(open_request(channel, corr, app)).await;
        let question = self
            .planes
            .consent_test
            .as_ref()
            .unwrap()
            .card(channel, 1)
            .await;
        assert_eq!(question.header.ty, FrameType::Request);
        self.allow(&question).await;
        assert_eq!(
            self.event().await,
            Event::LaunchStarted(if app == "Calculator" {
                APP.into()
            } else {
                app.into()
            })
        );
    }

    async fn read_response_after_launch(&mut self, corr: u64) -> (Value, Value) {
        let mut launch_reply = None;
        let mut read_reply = None;
        while launch_reply.is_none() || read_reply.is_none() {
            let service = self.planes.consent_test.as_ref().unwrap().clone();
            let frame = tokio::select! {
                question = service.card(8, 1) => { self.allow(&question).await; continue; },
                frame = self.reply() => frame,
            };
            assert_eq!(frame.header.ty, FrameType::Response);
            let body: Value = serde_json::from_slice(&frame.body).unwrap();
            if frame.header.corr == 1 {
                launch_reply = Some(body);
            } else if frame.header.corr == corr {
                read_reply = Some(body);
            } else {
                panic!(
                    "unexpected response correlation {}: {body}",
                    frame.header.corr
                );
            }
        }
        (launch_reply.unwrap(), read_reply.unwrap())
    }
    async fn grant(&mut self, channel: u16, app: &str) {
        // Prime only the grant: invalid zoom prevents any desk read.
        let prime = request(channel, 100 + u64::from(channel), app);
        let mut body: Value = serde_json::from_slice(&prime.body).unwrap();
        body["arguments"]["zoom"] = serde_json::json!("zz999999");
        let prime = frame(FrameType::Request, channel, 100 + u64::from(channel), body);
        self.send(prime).await;
        let question = self
            .planes
            .consent_test
            .as_ref()
            .unwrap()
            .card(channel, 1)
            .await;
        assert_eq!(question.header.ty, FrameType::Request);
        self.allow(&question).await;
        let response = self.reply().await;
        assert_eq!(response.header.ty, FrameType::Response);
        assert_eq!(
            serde_json::from_slice::<Value>(&response.body).unwrap()["outcome"],
            "stale_element"
        );
        self.idle().await;
    }
    async fn reuse_grant(&mut self, channel: u16, app: &str) {
        let consent = self.planes.consent_test.as_ref().unwrap().clone();
        let requests = || {
            consent
                .calls()
                .into_iter()
                .filter(|(method, _)| method == crate::cingulate_client::wire::CONSENT_REQUEST)
                .count()
        };
        let before = requests();
        // Reuse the agent's app permission across conversations without
        // another card. Invalid zoom still exercises app admission but
        // stops before a desk read adds events to the concurrency check.
        let prime = request(channel, 100 + u64::from(channel), app);
        let mut body: Value = serde_json::from_slice(&prime.body).unwrap();
        body["arguments"]["zoom"] = serde_json::json!("zz999999");
        self.send(frame(
            FrameType::Request,
            channel,
            100 + u64::from(channel),
            body,
        ))
        .await;
        let response = self.reply().await;
        assert_eq!(response.header.ty, FrameType::Response);
        assert_eq!(outcome(&response)["outcome"], "stale_element");
        self.idle().await;
        assert_eq!(
            requests(),
            before,
            "reusing an agent grant raised a second card"
        );
    }
    async fn idle(&self) {
        tokio::time::timeout(HANG_GUARD, async {
            loop {
                let serializer = serializer_for(self.planes.computer.as_ref().unwrap());
                if queues_idle(serializer) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("idle app lock map is empty");
    }
    /// Number two buttons of the editor for `channel`'s conversation, as a
    /// read would, and return their element ids.
    fn register_buttons(&self, channel: u16) -> Vec<String> {
        use cerebellum_computer::app_state::source::{
            ElementValue, FixtureElementToken, RawElement,
        };
        let conversation = self
            .planes
            .routes
            .get(channel, 1)
            .unwrap()
            .identity
            .conversation_key;
        let button = |token: u64| RawElement {
            handle: Arc::new(FixtureElementToken(token)),
            role: Some("AXButton".into()),
            subrole: None,
            title: Some(format!("Go {token}")),
            description: None,
            value_description: None,
            value: ElementValue::Absent,
            value_settable: false,
            selected: false,
            enabled: true,
            focused: false,
            offscreen: false,
            main_window: false,
            focused_window: false,
            expanded: None,
            menu_visible: false,
            closed_menu_children: 0,
            url: None,
            children: Vec::new(),
            unreadable_children: 0,
        };
        let raw = RawAppState {
            roots: vec![button(1), button(2)],
            focused: None,
            unreadable_subtrees: 0,
            limits_hit: Default::default(),
        };
        let grant = ProcessGrant {
            pid: 42,
            bundle_identity: APP.into(),
            process_generation_evidence: "fixture-generation".into(),
        };
        let read =
            self.planes
                .management
                .apps
                .app_state_sessions()
                .observe(&conversation, &grant, &raw);
        let ids: Vec<String> = read
            .roots
            .iter()
            .filter_map(|node| node.element_id.clone())
            .collect();
        assert_eq!(ids.len(), 2, "both buttons were numbered");
        ids
    }

    async fn finish(mut self) {
        self.idle().await;
        self.send(frame(FrameType::Goodbye, 0, 0, serde_json::json!({})))
            .await;
        tokio::time::timeout(HANG_GUARD, self.dispatch)
            .await
            .expect("shutdown does not deadlock")
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn message_indices_enter_in_model_order() {
    let mut rig = rig(false, None);
    rig.ordering_ready().await;
    for index in [2, 0, 3, 1] {
        rig.send(positioned(
            index + 1,
            "one-message",
            serde_json::json!(index),
        ))
        .await;
    }
    let mut replies = rig.responses(4).await;
    replies.sort_unstable();
    assert_eq!(replies, [1, 2, 3, 4]);
    assert_eq!(
        rig.entries()
            .iter()
            .map(|entry| entry.message_index)
            .collect::<Vec<_>>(),
        [Some(0), Some(1), Some(2), Some(3)]
    );
    assert!(rig
        .entries()
        .iter()
        .all(|entry| entry.ordering == ComputerOrdering::Position));
    rig.finish().await;
}

#[tokio::test]
async fn missing_predecessor_skips_after_bound() {
    let mut rig = rig(false, None);
    rig.ordering_ready().await;
    rig.send(positioned(1, "gap-message", serde_json::json!(0)))
        .await;
    rig.responses(1).await;
    let start = Instant::now();
    rig.send(positioned(2, "gap-message", serde_json::json!(2)))
        .await;
    rig.responses(1).await;
    assert!(
        start.elapsed() >= GAP_LIMIT,
        "a missing predecessor must get its arrival window"
    );
    assert!(start.elapsed() < HANG_GUARD);
    assert_eq!(rig.entries()[1].ordering, ComputerOrdering::SkippedGap);
    assert_eq!(rig.entries()[1].message_index, Some(2));
    rig.finish().await;
}

async fn with_gap_clock_held(steps: impl Future<Output = ()>) {
    tokio::time::pause();
    let started = std::time::Instant::now();
    tokio::select! {
        () = steps => {}
        () = async {
            // Keep the runtime runnable so Tokio cannot auto-advance the
            // gap clock. Bound the wait with a clock that still moves.
            while started.elapsed() < HANG_GUARD {
                tokio::task::yield_now().await;
            }
        } => panic!("interleaved calls did not enter while the gap clock was held"),
    }
    tokio::time::resume();
}

#[tokio::test]
async fn unpositioned_calls_interleave_in_arrival_order() {
    let mut rig = rig(false, None);
    rig.ordering_ready().await;
    with_gap_clock_held(async {
        rig.send(positioned(1, "a", serde_json::json!(2))).await;
        rig.send(request(7, 2, APP)).await;
        rig.wait_entries(1).await;
        rig.send(request(7, 3, APP)).await;
        rig.wait_entries(2).await;
        rig.send(positioned(4, "a", serde_json::json!(0))).await;
        rig.wait_entries(3).await;
        rig.send(positioned(5, "a", serde_json::json!(1))).await;
        rig.wait_entries(5).await;
    })
    .await;
    rig.responses(5).await;
    assert_eq!(
        rig.entries()
            .iter()
            .map(|entry| entry.message_index)
            .collect::<Vec<_>>(),
        [None, None, Some(0), Some(1), Some(2)]
    );
    rig.finish().await;
}

#[tokio::test]
async fn two_messages_bypass_each_others_gap_waiters() {
    let mut rig = rig(false, None);
    rig.ordering_ready().await;
    with_gap_clock_held(async {
        // Neither the unpositioned call nor B's first call waits for A's missing index 1.
        rig.send(positioned(1, "a", serde_json::json!(2))).await;
        rig.send(request(7, 2, APP)).await;
        rig.wait_entries(1).await;
        rig.send(positioned(3, "a", serde_json::json!(0))).await;
        rig.wait_entries(2).await;
        rig.send(positioned(4, "b", serde_json::json!(0))).await;
        rig.wait_entries(3).await;
        assert_eq!(
            rig.entries()
                .iter()
                .map(|entry| entry.message_index)
                .collect::<Vec<_>>(),
            [None, Some(0), Some(0)]
        );
        rig.send(positioned(5, "a", serde_json::json!(1))).await;
        rig.wait_entries(5).await;
    })
    .await;
    rig.responses(5).await;
    assert_eq!(
        rig.entries()
            .iter()
            .map(|entry| entry.message_index)
            .collect::<Vec<_>>(),
        [None, Some(0), Some(0), Some(1), Some(2)]
    );
    rig.finish().await;
}

#[tokio::test]
async fn cancel_predecessor_wait_is_prompt_and_successor_is_bounded() {
    let mut rig = rig(false, None);
    rig.ordering_ready().await;
    rig.send(positioned(1, "a", serde_json::json!(0))).await;
    rig.responses(1).await;
    rig.send(positioned(2, "a", serde_json::json!(2))).await;
    rig.send(positioned(3, "a", serde_json::json!(3))).await;
    rig.send(frame(FrameType::Cancel, 7, 2, serde_json::json!({})))
        .await;
    let cancelled = rig.fast_reply().await;
    assert_eq!(cancelled.header.corr, 2);
    assert_eq!(
        serde_json::from_slice::<Value>(&cancelled.body).unwrap()["outcome"],
        "cancelled"
    );
    assert_eq!(rig.responses(1).await, [3]);
    // Cancellation is observed through response ordering; the real-clock
    // bounds in the rig helpers only detect a handler that never finishes.
    assert_eq!(
        rig.entries()
            .iter()
            .map(|entry| entry.message_index)
            .collect::<Vec<_>>(),
        [Some(0), Some(3)]
    );
    assert_eq!(rig.entries()[1].ordering, ComputerOrdering::SkippedGap);
    rig.finish().await;
}

#[tokio::test]
async fn invalid_position_is_ignored_without_losing_attribution() {
    let mut rig = rig(false, None);
    rig.ordering_ready().await;
    let before = cerebellum_core::journal::message_position_invalid_count();
    let cases = [
        ("has space".to_string(), serde_json::json!(2)),
        (String::new(), serde_json::json!(2)),
        ("x".repeat(257), serde_json::json!(2)),
        ("hidden\n".to_string(), serde_json::json!(2)),
        ("non-ascii-é".to_string(), serde_json::json!(2)),
        ("valid".to_string(), serde_json::json!(-1)),
        ("valid".to_string(), serde_json::json!(0.5)),
        ("valid".to_string(), serde_json::json!("2")),
        ("valid".to_string(), serde_json::json!(u64::MAX)),
        ("valid".to_string(), serde_json::json!(65536)),
    ];
    for (number, (message, index)) in cases.into_iter().enumerate() {
        let corr = number as u64 + 1;
        rig.send(positioned(corr, &message, index)).await;
        assert_eq!(rig.fast_reply().await.header.corr, corr);
    }
    assert!(rig.entries().iter().all(|entry| *entry
        == ComputerOrderRecord {
            message_index: None,
            ordering: ComputerOrdering::Arrival,
        }));
    assert!(cerebellum_core::journal::message_position_invalid_count() > before);
    assert_eq!(rig.entries().len(), 10);
    rig.finish().await;
}

#[tokio::test]
async fn index_window_starts_at_lowest_arrival_not_zero() {
    let mut rig = rig(false, None);
    rig.ordering_ready().await;
    rig.send(positioned(1, "nonzero", serde_json::json!(7)))
        .await;
    rig.send(positioned(2, "nonzero", serde_json::json!(8)))
        .await;
    rig.responses(2).await;
    assert_eq!(
        rig.entries(),
        [
            ComputerOrderRecord {
                message_index: Some(7),
                ordering: ComputerOrdering::SkippedGap
            },
            ComputerOrderRecord {
                message_index: Some(8),
                ordering: ComputerOrdering::Position
            },
        ]
    );
    let mut inventory: Value =
        serde_json::from_slice(&positioned(3, "nonzero", serde_json::json!(9)).body).unwrap();
    inventory["arguments"] = serde_json::json!({"action": "list_apps"});
    rig.send(frame(FrameType::Request, 7, 3, inventory)).await;
    rig.send(positioned(4, "nonzero", serde_json::json!(10)))
        .await;
    // Inventory has no app lane, but must grant its index so the following
    // read does not pay a spurious gap or lose its ordering attribution.
    assert_eq!(rig.fast_reply().await.header.ty, FrameType::Response);
    assert_eq!(rig.fast_reply().await.header.ty, FrameType::Response);
    assert_eq!(rig.entries()[2].message_index, Some(9));
    assert_eq!(rig.entries()[3].message_index, Some(10));
    assert_eq!(rig.entries()[3].ordering, ComputerOrdering::Position);
    rig.finish().await;
}

#[tokio::test]
async fn drain_interrupts_message_predecessor_wait() {
    let mut rig = rig(false, None);
    rig.ordering_ready().await;
    rig.send(positioned(1, "drain", serde_json::json!(2))).await;
    rig.send(frame(
        FrameType::Push,
        0,
        0,
        serde_json::json!({"op":"module.draining", "reason":"restart", "deadline_ms":123}),
    ))
    .await;
    let reply = rig.fast_reply().await;
    assert_eq!(reply.header.corr, 1);
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body).unwrap()["outcome"],
        "module_draining"
    );
    assert!(rig.entries().is_empty());
    rig.finish().await;
}

#[tokio::test]
async fn same_app_calls_do_not_overlap() {
    let mut rig = rig(false, None);
    rig.grant(7, APP).await;
    rig.send(request(7, 1, "Editor")).await;
    rig.send(request(7, 2, APP)).await;
    assert_eq!(rig.event().await, Event::Start(1));
    let early = tokio::time::timeout(Duration::from_millis(100), rig.events.recv()).await;
    rig.desk.release();
    assert!(
        early.is_err(),
        "the second read overlapped the first: {early:?}"
    );
    assert_eq!(rig.event().await, Event::End(1));
    assert_eq!(rig.event().await, Event::Start(2));
    assert_eq!(rig.event().await, Event::End(2));
    for _ in 0..2 {
        assert_eq!(rig.reply().await.header.ty, FrameType::Response);
    }
    rig.finish().await;
}

#[tokio::test]
async fn read_state_by_name_waits_for_held_open_app() {
    let mut rig = rig(false, None);
    rig.desk.script_apps(
        vec![
            installed_app("Calculator", APP),
            installed_app("Viewer", OTHER),
        ],
        &[OTHER],
    );
    rig.desk.release();
    rig.start_held_launch(7, 1, "Calculator").await;

    let queries_before_read = rig.desk.running_queries.load(Ordering::SeqCst);
    rig.send(request(7, 2, "Calculator")).await;
    tokio::time::timeout(HANG_GUARD, async {
        while rig.desk.running_queries.load(Ordering::SeqCst) == queries_before_read {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("read resolves the target while Calculator is not running");
    assert!(!rig.desk.is_running(APP));
    assert_eq!(rig.desk.reads.load(Ordering::SeqCst), 0);
    let early = tokio::time::timeout(Duration::from_millis(100), rig.replies.recv()).await;
    rig.desk.release_launch();
    assert!(
        early.is_err(),
        "read ran before the launch completed: {early:?}"
    );

    let (opened, read) = rig.read_response_after_launch(2).await;
    assert_eq!(opened["outcome"], "launched", "{opened}");
    assert_ne!(read["outcome"], "not_running", "{read}");
    assert_eq!(rig.event().await, Event::Start(1));
    assert_eq!(rig.event().await, Event::End(1));
    assert_eq!(*rig.desk.read_targets.lock().unwrap(), [APP]);
    rig.finish().await;
}

#[tokio::test]
async fn different_app_read_runs_while_open_app_is_held() {
    let mut rig = rig(false, None);
    rig.desk.script_apps(
        vec![
            installed_app("Calculator", APP),
            installed_app("Viewer", OTHER),
        ],
        &[OTHER],
    );
    rig.grant(8, OTHER).await;
    rig.desk.release();
    rig.start_held_launch(7, 1, "Calculator").await;

    rig.send(request(8, 2, OTHER)).await;
    assert_eq!(rig.event().await, Event::Start(1));
    assert_eq!(*rig.desk.read_targets.lock().unwrap(), [OTHER]);
    assert_eq!(rig.event().await, Event::End(1));
    let independent = rig.reply().await;
    assert_eq!(
        (independent.header.ty, independent.header.corr),
        (FrameType::Response, 2)
    );
    assert_ne!(
        serde_json::from_slice::<Value>(&independent.body).unwrap()["outcome"],
        "not_running"
    );
    assert!(!rig.desk.is_running(APP), "launch remains held");

    rig.desk.release_launch();
    let opened = rig.reply().await;
    assert_eq!(
        (opened.header.ty, opened.header.corr),
        (FrameType::Response, 1)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&opened.body).unwrap()["outcome"],
        "launched"
    );
    rig.finish().await;
}

#[tokio::test]
async fn wire_order_survives_delayed_first_dispatch() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let armed = Arc::new(AtomicBool::new(false));
    let mut rig = rig(
        false,
        Some(SlowDispatch {
            armed: armed.clone(),
            entered: entered.clone(),
            release: release.clone(),
        }),
    );
    rig.grant(7, APP).await;
    armed.store(true, Ordering::SeqCst);
    rig.desk.release();
    rig.send(request(7, 1, APP)).await;
    tokio::time::timeout(HANG_GUARD, entered.notified())
        .await
        .unwrap();
    rig.send(request(7, 2, APP)).await;
    // The second frame is ready to run while the first is still before serve.
    let early = tokio::time::timeout(Duration::from_millis(100), rig.events.recv()).await;
    release.notify_one();
    assert!(
        early.is_err(),
        "a later wire frame executed before the delayed first frame: {early:?}"
    );
    let first = rig.reply().await;
    assert_eq!(first.header.corr, 1);
    assert_eq!(
        serde_json::from_slice::<Value>(&first.body).unwrap()["outcome"],
        "completed"
    );
    let second = rig.reply().await;
    assert_eq!(second.header.corr, 2);
    assert_eq!(
        serde_json::from_slice::<Value>(&second.body).unwrap()["outcome"],
        "not_running"
    );
    assert_eq!(rig.event().await, Event::Start(1));
    assert_eq!(rig.event().await, Event::End(1));
    assert_eq!(rig.event().await, Event::Start(2));
    assert_eq!(rig.event().await, Event::End(2));
    rig.finish().await;
}

async fn overlap(second_conversation: bool) {
    let mut rig = rig(second_conversation, None);
    let app = if second_conversation { APP } else { OTHER };
    rig.grant(7, APP).await;
    if second_conversation {
        rig.reuse_grant(8, app).await;
    } else {
        rig.grant(8, app).await;
    }
    rig.send(request(7, 1, APP)).await;
    assert_eq!(rig.event().await, Event::Start(1));
    rig.send(request(8, 2, app)).await;
    let second = tokio::time::timeout(HANG_GUARD, rig.events.recv()).await;
    rig.desk.release();
    assert_eq!(
        second.expect("independent app/conversation must overlap"),
        Some(Event::Start(2))
    );
    for _ in 0..2 {
        assert!(matches!(rig.event().await, Event::End(_)));
    }
    for _ in 0..2 {
        assert_eq!(rig.reply().await.header.ty, FrameType::Response);
    }
    rig.finish().await;
}
#[tokio::test]
async fn different_apps_overlap() {
    overlap(false).await;
}
#[tokio::test]
async fn different_conversations_on_one_app_overlap() {
    overlap(true).await;
}

async fn parked(ending: FrameType) {
    let mut rig = rig(false, None);
    rig.desk.release();
    rig.send(request(7, 1, APP)).await;
    let question = rig.planes.consent_test.as_ref().unwrap().card(7, 1).await;
    assert_eq!(question.header.ty, FrameType::Request);
    rig.send(request(8, 2, APP)).await;
    // One lock owner and one waiter, and no app read before consent.
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            let ready = queued_for_app(serializer_for(rig.planes.computer.as_ref().unwrap()), 2);
            if ready {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("second call queued behind parked first call");
    assert_eq!(rig.desk.reads.load(Ordering::SeqCst), 0);
    if ending == FrameType::Push {
        rig.send(frame(
            ending,
            0,
            0,
            serde_json::json!({"op": "module.draining", "reason": "restart", "deadline_ms": 123}),
        ))
        .await;
        let mut responses = 0;
        while responses < 2 {
            let response = rig.reply().await;
            if response.header.ty == FrameType::Response {
                assert_eq!(
                    serde_json::from_slice::<Value>(&response.body).unwrap()["outcome"],
                    "module_draining"
                );
                responses += 1;
            }
        }
    } else {
        rig.send(frame(ending, 7, 1, serde_json::json!({}))).await;
        if ending == FrameType::Cancel {
            let response = rig.reply().await;
            assert_eq!(response.header.corr, 1);
            assert_eq!(
                serde_json::from_slice::<Value>(&response.body).unwrap()["outcome"],
                "cancelled"
            );
            rig.allow(&question).await;
        } else {
            // Closing the original route withdraws its carrier; the next
            // live route must put its own question rather than wait on it.
            let next_question = rig.planes.consent_test.as_ref().unwrap().card(8, 1).await;
            assert_eq!(next_question.header.ty, FrameType::Request);
            rig.allow(&next_question).await;
        }
        let response = rig.reply().await;
        assert_eq!(
            (response.header.ty, response.header.corr),
            (FrameType::Response, 2)
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&response.body).unwrap()["outcome"],
            "completed"
        );
        assert_eq!(rig.event().await, Event::Start(1));
        assert_eq!(rig.event().await, Event::End(1));
    }
    rig.finish().await;
}
#[tokio::test]
async fn cancel_parked_first_releases_second() {
    parked(FrameType::Cancel).await;
}
#[tokio::test]
async fn goodbye_parked_first_releases_second() {
    parked(FrameType::Goodbye).await;
}
#[tokio::test]
async fn drain_releases_owner_and_waiter() {
    parked(FrameType::Push).await;
}

#[tokio::test]
async fn blocked_hit_test_does_not_block_other_routes_or_cancel_frames() {
    let mut rig = rig(true, None);
    rig.grant(8, OTHER).await;
    rig.desk.release();
    let release = rig.block_hit();
    rig.send(rig.move_request(7, 1)).await;
    rig.hit_started().await;
    rig.send(request(8, 2, OTHER)).await;
    let independent = rig.fast_reply().await;
    assert_eq!(
        (independent.header.ty, independent.header.corr),
        (FrameType::Response, 2)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&independent.body).unwrap()["outcome"],
        "completed"
    );
    assert_eq!(
        rig.desk.hits_returned.load(Ordering::SeqCst),
        0,
        "the hit-test latch is still held"
    );
    rig.send(frame(FrameType::Cancel, 7, 1, serde_json::json!({})))
        .await;
    let cancelled = rig.fast_reply().await;
    assert_eq!(
        (cancelled.header.ty, cancelled.header.corr),
        (FrameType::Response, 1)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&cancelled.body).unwrap()["outcome"],
        "cancelled"
    );
    assert_eq!(
        rig.desk.hits_returned.load(Ordering::SeqCst),
        0,
        "Cancel did not wait for the platform query"
    );
    rig.idle().await;
    drop(release);
    rig.finish().await;
}

#[tokio::test]
async fn resolution_timeout_runs_unserialized_and_releases_conversation() {
    let mut rig = rig(false, None);
    rig.grant(8, OTHER).await;
    rig.desk.release();
    let release = rig.block_hit();
    rig.send(rig.move_request(7, 1)).await;
    rig.hit_started().await;
    rig.send(request(8, 2, OTHER)).await;
    let responses = tokio::time::timeout(HANG_GUARD, async {
        let mut responses = std::collections::BTreeMap::new();
        for _ in 0..2 {
            let frame = rig.replies.recv().await.unwrap();
            assert_eq!(frame.header.ty, FrameType::Response);
            responses.insert(
                frame.header.corr,
                serde_json::from_slice::<Value>(&frame.body).unwrap(),
            );
        }
        responses
    })
    .await
    .expect("resolution timeout must run the call and release the conversation lane");
    assert_eq!(
        responses[&1]["outcome"], "target_not_frontmost",
        "the move's ordinary handler ran without ordering"
    );
    assert_eq!(
        responses[&2]["outcome"], "completed",
        "the conversation's other app was released"
    );
    assert_eq!(
        rig.desk.hits.load(Ordering::SeqCst),
        3,
        "one unresolved ordering hit and two ordinary placement hits"
    );
    assert_eq!(
        rig.desk.hits_returned.load(Ordering::SeqCst),
        2,
        "the original ordering query is still blocked"
    );
    rig.idle().await;
    drop(release);
    rig.finish().await;
}

#[tokio::test]
async fn drain_interrupts_resolution_and_conversation_wait() {
    let mut rig = rig(false, None);
    rig.grant(8, OTHER).await;
    rig.desk.release();
    let release = rig.block_hit();
    rig.send(rig.move_request(7, 1)).await;
    rig.hit_started().await;
    rig.send(request(8, 2, OTHER)).await;
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            let queued = queued_positions(serializer_for(rig.planes.computer.as_ref().unwrap()), 2);
            if queued {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("second call occupies a conversation queue position");
    rig.send(frame(
        FrameType::Push,
        0,
        0,
        serde_json::json!({"op":"module.draining", "reason":"restart", "deadline_ms":123}),
    ))
    .await;
    let mut correlations = Vec::new();
    for _ in 0..2 {
        let response = rig.fast_reply().await;
        assert_eq!(response.header.ty, FrameType::Response);
        correlations.push(response.header.corr);
        assert_eq!(
            serde_json::from_slice::<Value>(&response.body).unwrap()["outcome"],
            "module_draining"
        );
    }
    correlations.sort();
    assert_eq!(correlations, [1, 2]);
    assert_eq!(rig.desk.hits_returned.load(Ordering::SeqCst), 0);
    assert_eq!(rig.desk.reads.load(Ordering::SeqCst), 0);
    rig.idle().await;
    drop(release);
    rig.finish().await;
}

#[tokio::test]
async fn scroll_waits_for_keys_on_its_resolved_target() {
    let mut rig = rig(false, None);
    // The scroll must identify its wheel recipient before asking for consent;
    // this test cancels both calls before any native input can be posted.
    rig.desk.scroll_recipient.store(true, Ordering::SeqCst);
    rig.send(frame(
        FrameType::Request,
        7,
        1,
        serde_json::json!({
            "name":"computer_use", "arguments":{"action":"keys", "target":"Editor", "keys":["d"]},
        }),
    ))
    .await;
    let keys_question = rig.planes.consent_test.as_ref().unwrap().card(7, 1).await;
    assert_eq!(keys_question.header.ty, FrameType::Request);
    assert_eq!(
        serde_json::from_slice::<Value>(&keys_question.body).unwrap()["params"]["target"]["kind"],
        "app"
    );
    rig.send(frame(FrameType::Request, 7, 2, serde_json::json!({
        "name":"computer_use", "arguments":{"action":"takeover_scroll", "target":APP, "axis":"vertical", "amount_lines":2},
    }))).await;
    let early = tokio::time::timeout(
        Duration::from_millis(100),
        rig.planes.consent_test.as_ref().unwrap().card(7, 1),
    )
    .await;
    assert!(
        early.is_err(),
        "scroll overtook the keys call on the same app: {early:?}"
    );
    // Cancelling rather than approving avoids posting any real input. The
    // second call's takeover question proves it entered its handler only
    // after the first app-lane owner finished.
    rig.send(frame(FrameType::Cancel, 7, 1, serde_json::json!({})))
        .await;
    let response = rig.reply().await;
    assert_eq!(response.header.ty, FrameType::Response);
    assert_eq!(response.header.corr, 1);
    assert_eq!(
        serde_json::from_slice::<Value>(&response.body).unwrap()["outcome"],
        "cancelled"
    );
    let keys_finished = response.header.ty == FrameType::Response && response.header.corr == 1;
    let question = rig.planes.consent_test.as_ref().unwrap().card(7, 1).await;
    assert!(keys_finished);
    assert_eq!(
        serde_json::from_slice::<Value>(&question.body).unwrap()["params"]["target"]["kind"],
        "machine"
    );
    rig.send(frame(FrameType::Cancel, 7, 2, serde_json::json!({})))
        .await;
    let response = rig.reply().await;
    assert_eq!(
        (response.header.ty, response.header.corr),
        (FrameType::Response, 2)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&response.body).unwrap()["outcome"],
        "cancelled"
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_stop_after_a_press_began_answers_unknown_and_no_later_press_runs() {
    let mut rig = rig(false, None);
    rig.grant(7, APP).await;
    rig.desk.release();
    let ids = rig.register_buttons(7);
    rig.send(press_request(7, 1, &ids)).await;
    assert_eq!(rig.event().await, Event::PressStarted(1));
    rig.send(frame(FrameType::Cancel, 7, 1, serde_json::json!({})))
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    // The first press returns inside the cleanup window; the batch's
    // second press must not follow it.
    rig.desk.release_press();
    let reply = outcome(&rig.reply().await);
    assert_eq!(reply["outcome"], "dispatch_outcome_unknown", "{reply}");
    assert_eq!(reply["detail"]["reason"], "cancelled", "{reply}");
    assert_eq!(reply["detail"]["dispatched"], true, "{reply}");
    assert_eq!(
        rig.desk.presses.load(Ordering::SeqCst),
        1,
        "no external call after the stop"
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_stuck_press_quarantines_its_app_for_every_conversation_until_it_ends() {
    let mut rig = rig(true, None);
    rig.grant(7, APP).await;
    rig.reuse_grant(8, APP).await;
    rig.grant(8, OTHER).await;
    rig.desk.release();
    let ids = rig.register_buttons(7);
    rig.send(press_request(7, 1, &ids[..1])).await;
    assert_eq!(rig.event().await, Event::PressStarted(1));
    rig.send(frame(FrameType::Cancel, 7, 1, serde_json::json!({})))
        .await;
    let stuck = tokio::time::timeout(HANG_GUARD, rig.replies.recv())
        .await
        .expect("the stuck call is answered after its bounded cleanup window")
        .unwrap();
    assert_eq!(outcome(&stuck)["outcome"], "dispatch_outcome_unknown");

    let plane = rig.planes.computer.as_ref().unwrap().clone();
    for (channel, corr) in [(8, 2), (7, 3)] {
        rig.send(unread_request(channel, corr, APP)).await;
        let busy = rig.reply().await;
        assert_eq!(busy.header.corr, corr);
        let busy = outcome(&busy);
        assert_eq!(busy["outcome"], "target_busy", "channel {channel}: {busy}");
        assert_eq!(busy["detail"]["call"], "computer.press_element", "{busy}");
        assert_eq!(busy["detail"]["dispatched"], false, "{busy}");
    }
    rig.send(unread_request(8, 4, OTHER)).await;
    assert_eq!(
        outcome(&rig.reply().await)["outcome"],
        "stale_element",
        "a call on another application proceeds"
    );
    assert_eq!(rig.desk.presses.load(Ordering::SeqCst), 1);

    rig.desk.release_press();
    tokio::time::timeout(HANG_GUARD, async {
        while !worker_registry(&plane).is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("execution quarantine clears when the worker ends");
    rig.send(unread_request(8, 5, APP)).await;
    assert_eq!(outcome(&rig.reply().await)["outcome"], "stale_element");
    rig.finish().await;
}

#[tokio::test]
async fn no_free_permit_refuses_before_any_blocking_work_is_spawned() {
    let mut rig = rig(false, None);
    rig.grant(7, APP).await;
    let plane = rig.planes.computer.as_ref().unwrap().clone();
    let mut held: Vec<_> = (0..crate::computer_capability::budgets::MAX_BLOCKING_WORKERS_COMPUTER
        / 2)
        .map(|_| {
            serializer_permits(serializer_for(&plane))
                .try_call()
                .unwrap()
        })
        .collect();
    let queries = rig.desk.running_queries.load(Ordering::SeqCst);
    rig.send(request(7, 1, "Editor")).await;
    let refused = outcome(&rig.reply().await);
    assert_eq!(
        refused["outcome"], "blocking_capacity_exhausted",
        "{refused}"
    );
    assert_eq!(refused["detail"]["call"], "target resolution", "{refused}");
    assert_eq!(
        rig.desk.running_queries.load(Ordering::SeqCst),
        queries,
        "no resolution query was spawned"
    );

    // One permit free: the resolution query runs on it and returns it,
    // but the call's lane needs two, so it is refused there instead.
    let last = held.pop().unwrap();
    drop(last.take_release());
    rig.send(request(7, 2, "Editor")).await;
    let refused = outcome(&rig.reply().await);
    assert_eq!(
        refused["outcome"], "blocking_capacity_exhausted",
        "{refused}"
    );
    assert_eq!(
        refused["detail"]["call"], "computer.read_state",
        "{refused}"
    );
    assert_eq!(rig.desk.running_queries.load(Ordering::SeqCst), queries + 1);
    assert_eq!(rig.desk.reads.load(Ordering::SeqCst), 0, "nothing was read");
    drop((held, last));
    rig.finish().await;
}
