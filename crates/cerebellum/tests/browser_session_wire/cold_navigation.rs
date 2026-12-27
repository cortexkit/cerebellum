use super::*;

fn navigate_args() -> Value {
    json!({
        "browser": "own", "action": "navigate", "url": "https://example.com/",
        "intent": "open the page", "wait": "settle",
        "severity": {"tier": 1, "credential": false, "financial": false}
    })
}

fn open_tab_args() -> Value {
    let mut arguments = navigate_args();
    arguments["action"] = json!("open_tab");
    arguments
}

async fn browser_call(planes: &Planes, corr: u64, arguments: Value) -> Value {
    // Cold-start eligibility is captured by the frame reader, before the tool
    // handler acquires its conversation lane.
    let (tx, mut rx) = mpsc::channel(4);
    cerebellum::handle_frame_for_test(request(corr, "browser_use", arguments), &tx, planes)
        .await
        .unwrap();
    let frame = consent_frame(&mut rx).await;
    assert_eq!(frame.header.ty, FrameType::Response);
    body(&frame)
}

#[tokio::test]
async fn cold_navigate_launches_and_navigates_in_one_call() {
    let launcher = Arc::new(RecordingLauncher::default());
    let planes = recording_planes(&launcher);
    grant_browser(&planes, "https://example.com", Vec::new()).await;
    response_body(&planes, 1, "browser_use", json!({"action":"status"})).await;

    let reply = browser_call(&planes, 2, navigate_args()).await;

    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(reply["url_final"], "https://landed.example:8443/final");
    assert_eq!(*launcher.launches.lock().unwrap(), 1);
    assert_eq!(&*launcher.effects.lock().unwrap(), &["navigate"]);
}

#[tokio::test]
async fn cold_open_tab_starts_the_browser_and_a_running_one_keeps_its_page() {
    let launcher = Arc::new(RecordingLauncher::default());
    let planes = recording_planes(&launcher);
    grant_browser(&planes, "https://example.com", Vec::new()).await;
    response_body(&planes, 1, "browser_use", json!({"action":"status"})).await;

    let mut arguments = open_tab_args();
    let opened = browser_call(&planes, 2, arguments.clone()).await;
    assert_eq!(opened["outcome"], "ok", "{opened}");
    assert_eq!(opened["url_final"], "https://landed.example:8443/final");
    assert_eq!(*launcher.launches.lock().unwrap(), 1);
    assert_eq!(&*launcher.effects.lock().unwrap(), &["navigate"]);

    // The own browser is the default, and an incomplete call says the same.
    arguments.as_object_mut().unwrap().remove("browser");
    for (corr, arguments) in [
        (3, open_tab_args()),
        (4, arguments),
        (5, json!({"action": "open_tab"})),
    ] {
        let refused = browser_call(&planes, corr, arguments).await;
        assert_eq!(refused["outcome"], "invalid_request", "{refused}");
        assert_eq!(
            refused["remedy"],
            "Your browser has one page. Use navigate to open the address there; it replaces the page that is open now."
        );
    }
    assert_eq!(*launcher.launches.lock().unwrap(), 1);
    assert_eq!(&*launcher.effects.lock().unwrap(), &["navigate"]);
}

#[tokio::test]
async fn cold_open_tab_needs_the_approval_and_the_fields_that_navigate_needs() {
    let mut replies = Vec::new();
    for action in ["navigate", "open_tab"] {
        let launcher = Arc::new(RecordingLauncher::default());
        let planes = recording_planes(&launcher);
        response_body(&planes, 1, "browser_use", json!({"action":"status"})).await;
        let mut arguments = navigate_args();
        arguments["action"] = json!(action);
        arguments["url"] = json!("http://192.168.1.10/");
        let unapproved = browser_call(&planes, 2, arguments.clone()).await;
        assert_ne!(unapproved["outcome"], "ok", "{action}: {unapproved}");
        arguments.as_object_mut().unwrap().remove("severity");
        let incomplete = browser_call(&planes, 3, arguments).await;
        assert_eq!(incomplete["detail"]["field"], "severity", "{incomplete}");
        assert_eq!(*launcher.launches.lock().unwrap(), 0, "{action}");
        let refused = [
            &unapproved["outcome"],
            &incomplete["outcome"],
            &incomplete["detail"],
        ];
        replies.push(refused.map(Clone::clone));
    }
    assert_eq!(replies[0], replies[1]);
}

#[tokio::test]
async fn cold_navigate_returns_the_same_refusal_as_launch() {
    let mut planes = recording_planes(&Arc::new(RecordingLauncher::default()));
    planes.launch_service = Some(Arc::new(RecoveryFailedLauncher));
    grant_browser(&planes, "https://example.com", Vec::new()).await;

    let refused = response_body(&planes, 1, "browser_use", json!({"action":"launch"})).await;
    let reply = browser_call(&planes, 2, navigate_args()).await;

    assert_eq!(refused["reason_code"], "browser_launch_recovery_failed");
    assert_eq!(reply, refused);
}

#[tokio::test]
async fn cold_snapshot_does_not_launch() {
    let launcher = Arc::new(RecordingLauncher::default());
    let planes = recording_planes(&launcher);
    response_body(&planes, 1, "browser_use", json!({"action":"status"})).await;
    let reply = browser_call(&planes, 2, json!({"action":"snapshot"})).await;

    assert_eq!(reply["outcome"], "no_session", "{reply}");
    assert_eq!(*launcher.launches.lock().unwrap(), 0);
}

struct HeldLaunch {
    recording: Arc<RecordingLauncher>,
    hold: Arc<NavigateHold>,
    entered: tokio::sync::Notify,
}

impl BrowserSessionLauncher for HeldLaunch {
    fn launch(
        &self,
        accepted: &cerebellum_core::identity::AcceptedBindFacts,
        session_id: &str,
    ) -> Result<LaunchedBrowser, Value> {
        self.entered.notify_one();
        self.hold.wait();
        self.recording.launch(accepted, session_id)
    }
}

async fn held_launch() -> (Arc<HeldLaunch>, HeldNavigation, Planes) {
    let recording = Arc::new(RecordingLauncher::default());
    let mut planes = recording_planes(&recording);
    let hold = Arc::new(NavigateHold::default());
    let release = hold.hold();
    let launcher = Arc::new(HeldLaunch {
        recording,
        hold,
        entered: tokio::sync::Notify::new(),
    });
    planes.launch_service = Some(launcher.clone());
    grant_browser(&planes, "https://example.com", Vec::new()).await;
    response_body(&planes, 1, "browser_use", json!({"action":"status"})).await;
    (launcher, release, planes)
}

async fn send_navigate(planes: &Planes, tx: &mpsc::Sender<Frame>, corr: u64) {
    send(planes, tx, corr, navigate_args()).await;
}

async fn send(planes: &Planes, tx: &mpsc::Sender<Frame>, corr: u64, arguments: Value) {
    cerebellum::handle_frame_for_test(request(corr, "browser_use", arguments), tx, planes)
        .await
        .unwrap();
}

/// Both calls arrive before the browser runs. The first one starts it, so the
/// second one must not take its page away.
#[tokio::test]
async fn an_open_tab_that_waited_for_the_start_leaves_the_page_alone() {
    let (launcher, release, planes) = held_launch().await;
    let (tx, mut rx) = mpsc::channel(4);
    send_navigate(&planes, &tx, 2).await;
    tokio::time::timeout(HANG_GUARD, launcher.entered.notified())
        .await
        .unwrap();
    send(&planes, &tx, 3, open_tab_args()).await;
    drop(release);

    for _ in 0..2 {
        let frame = consent_frame(&mut rx).await;
        let expected = if frame.header.corr == 2 {
            "ok"
        } else {
            "invalid_request"
        };
        let reply = body(&frame);
        assert_eq!(reply["outcome"], expected, "{reply}");
    }
    assert_eq!(*launcher.recording.launches.lock().unwrap(), 1);
    assert_eq!(&*launcher.recording.effects.lock().unwrap(), &["navigate"]);
}

#[tokio::test]
async fn concurrent_cold_navigations_share_one_launch() {
    let (launcher, release, planes) = held_launch().await;
    let (tx, mut rx) = mpsc::channel(4);
    send_navigate(&planes, &tx, 2).await;
    tokio::time::timeout(HANG_GUARD, launcher.entered.notified())
        .await
        .unwrap();
    send_navigate(&planes, &tx, 3).await;
    drop(release);

    let mut seen = Vec::new();
    for _ in 0..2 {
        let frame = consent_frame(&mut rx).await;
        assert_eq!(frame.header.ty, FrameType::Response);
        let reply = body(&frame);
        assert_eq!(reply["outcome"], "ok", "{reply}");
        seen.push(frame.header.corr);
    }
    seen.sort_unstable();
    assert_eq!(seen, [2, 3]);
    assert_eq!(*launcher.recording.launches.lock().unwrap(), 1);
    assert_eq!(
        &*launcher.recording.effects.lock().unwrap(),
        &["navigate", "navigate"]
    );
}

#[tokio::test(start_paused = true)]
async fn launch_that_finishes_after_the_deadline_does_not_navigate() {
    let (launcher, release, planes) = held_launch().await;
    let (tx, mut rx) = mpsc::channel(4);
    send_navigate(&planes, &tx, 2).await;
    tokio::time::timeout(HANG_GUARD, launcher.entered.notified())
        .await
        .unwrap();
    tokio::time::advance(Duration::from_millis(
        cerebellum::budgets::BROWSER_ENVELOPE_MS,
    ))
    .await;
    drop(release);

    let frame = consent_frame(&mut rx).await;
    assert_eq!(frame.header.ty, FrameType::Response);
    let reply = body(&frame);
    assert_eq!(reply["outcome"], "action_deadline_exceeded", "{reply}");
    assert_eq!(reply["detail"]["dispatched"], false, "{reply}");
    assert_eq!(
        reply["remedy"],
        "The browser started, but navigation was not sent before the time limit. Navigate again."
    );
    assert_eq!(*launcher.recording.launches.lock().unwrap(), 1);
    assert!(launcher.recording.effects.lock().unwrap().is_empty());

    let status = invoke_existing(&planes, 3, "browser_use", json!({"action":"status"})).await;
    assert_eq!(body(&status)["outcome"], "ready");
}
