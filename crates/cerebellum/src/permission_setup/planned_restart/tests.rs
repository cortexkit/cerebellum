use cerebellum_core::health::HealthState;
use cortexkit_test_support::ScratchDir;
use serde_json::{json, Value};
use subc_protocol::{session::MODULE_RESTART_SELF_OP, FrameType, ModuleHelloAckBody};
use tokio::sync::mpsc;

use super::*;
use crate::{
    browser_session::LaunchSlot,
    cingulate_client::{
        card::CardKind,
        desk::{CardLifecycle, ConsentDesk, FileRegistryStore, RaisedCard, RegistryStore},
        live_call::SessionKey,
    },
    permission_setup::Signals,
    test_support::HANG_GUARD,
    user_browser_bridge::{ClaimRelease, Route},
    JournalPersistence,
};
use Permission::{Accessibility, InputMonitoring, ScreenRecording};
use Seen::{Off, Pending, Usable};

const SCHEDULED: &str = r#"{"op":"module.restart_self","state":"scheduled"}"#;

fn ack(ops: &[&str]) -> ModuleHelloAckBody {
    ModuleHelloAckBody {
        negotiated_ver: subc_protocol::PROTOCOL_VERSION,
        subc_ops: ops.iter().map(|op| (*op).into()).collect(),
        subc_capabilities: Vec::new(),
        storage: None,
        machine_id: None,
        resume_token: None,
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn connect_to_a_service(planes: &mut Planes, writer: &mpsc::Sender<Frame>) {
    let signals = Signals::default();
    signals.connect_on(true, true, writer, &ack(&[MODULE_RESTART_SELF_OP]));
    planes.permission_setup = Arc::new(signals);
}

/// One run of the module, as on a Mac, whatever computer runs the test.
struct Process {
    planes: Planes,
    writer: mpsc::Sender<Frame>,
    wire: mpsc::Receiver<Frame>,
}

impl Process {
    fn start(file: &std::path::Path) -> Self {
        Self::start_with(file, true, true, &[MODULE_RESTART_SELF_OP])
    }

    fn start_with(file: &std::path::Path, macos: bool, supervised: bool, ops: &[&str]) -> Self {
        Self::with_storage(Storage::File(file.into()), macos, supervised, ops)
    }

    fn with_storage(storage: Storage, macos: bool, supervised: bool, ops: &[&str]) -> Self {
        let mut planes = Planes::with_browser_config_journaling(
            Arc::new(HealthState::new()),
            None,
            JournalPersistence::Isolated,
        );
        let signals = Signals {
            restart: Arc::new(PlannedRestart::new(storage)),
            ..Signals::default()
        };
        let (writer, wire) = mpsc::channel(8);
        signals.connect_on(macos, supervised, &writer, &ack(ops));
        planes.permission_setup = Arc::new(signals);
        Self {
            planes,
            writer,
            wire,
        }
    }

    fn restart(&self) -> &Arc<PlannedRestart> {
        &self.planes.permission_setup.restart
    }

    /// What a call reads that finds this. The call has ended when this returns.
    async fn call(&self, permission: Permission, seen: Seen) -> Option<&'static str> {
        let _call = self.planes.cancellations.register((9, 1, 1));
        self.restart()
            .saw(&self.planes, &[(permission, seen)])
            .await
    }

    async fn asked(&mut self) -> Frame {
        let frame = tokio::time::timeout(HANG_GUARD, self.wire.recv())
            .await
            .expect("a request for a restart")
            .unwrap();
        assert_eq!(
            (frame.header.ty, frame.header.channel),
            (FrameType::Request, 0)
        );
        assert_eq!(
            std::str::from_utf8(&frame.body).unwrap(),
            r#"{"op":"module.restart_self","reason":"os_permission_granted"}"#
        );
        frame
    }

    async fn answer(&self, request: &Frame, ty: FrameType, body: &str) {
        let answer = Frame::build(
            ty,
            crate::control_flags(),
            0,
            0,
            request.header.corr,
            body.as_bytes().to_vec(),
        )
        .unwrap();
        assert!(self.planes.permission_setup.deliver(&answer));
    }

    async fn refuse(&self, request: &Frame, code: &str) {
        let body = json!({"code": code, "message": "no"}).to_string();
        self.answer(request, FrameType::Error, &body).await;
    }

    /// Let the task that waits look again, and check that it goes on waiting.
    async fn still_waits(&mut self) {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        let state = self.restart().state();
        assert!(state.waiting, "nothing waits for the moment to ask");
        assert_eq!(state.step, Step::Unasked);
        drop(state);
        assert!(self.wire.try_recv().is_err());
    }

    /// No request was sent, and no task is there that could send one.
    fn asks_nothing(&mut self) {
        assert!(!self.restart().state().waiting);
        assert!(self.wire.try_recv().is_err());
    }
}

struct Mac {
    folder: ScratchDir,
    /// The newest process. It writes the file with its state locked, so reading the
    /// file under the same lock can't get in its way: Windows doesn't replace a
    /// file that is open.
    writer: std::sync::Mutex<Option<Arc<PlannedRestart>>>,
}

impl Mac {
    fn new() -> Self {
        Self {
            folder: ScratchDir::new("cerebellum-permission-restart"),
            writer: std::sync::Mutex::new(None),
        }
    }

    fn file(&self) -> PathBuf {
        self.folder.path().join(FOLDER).join(FILE)
    }

    fn start(&self) -> Process {
        let process = Process::start(&self.file());
        let restart = Arc::clone(&process.planes.permission_setup.restart);
        *self.writer.lock().unwrap() = Some(restart);
        process
    }

    /// The names in the file, or none without one.
    fn entries(&self) -> Vec<String> {
        let writer = self.writer.lock().unwrap().clone();
        let _no_write = writer.as_ref().map(|restart| restart.state());
        let Ok(bytes) = std::fs::read(self.file()) else {
            return Vec::new();
        };
        let document: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(document["version"], 1);
        let entries = document["asked_for"].as_array().unwrap();
        entries
            .iter()
            .map(|entry| {
                assert_eq!(entry["module_version"], env!("CARGO_PKG_VERSION"));
                entry["permission"].as_str().unwrap().to_owned()
            })
            .collect()
    }

    async fn until_entries_are(&self, expected: &[&str]) {
        tokio::time::timeout(HANG_GUARD, async {
            while self.entries() != expected {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("expected {expected:?}, found {:?}", self.entries()));
    }
}

#[test]
fn a_fonso_reads_exactly_these_sentences() {
    assert_eq!(HAS_TO_RESTART, "You have already allowed this. Browser and Computer Use has to restart before it can use it. Tell the person and don't repeat the action until it restarts.");
    assert_eq!(RESTARTS_NOW, "You have already allowed this. Browser and Computer Use restarts now. Try again in ten seconds.");
    assert_eq!(RESTARTS_LATER, "You have already allowed this. Browser and Computer Use takes it up when it restarts. It restarts by itself as soon as no Fonso uses a browser or an app.");
    assert_eq!(STILL_UNUSABLE, "macOS allows this, but Browser and Computer Use still can't use it. Switch it off and on again in System Settings. If that doesn't help, restart the Mac.");
}

#[tokio::test]
async fn the_restart_is_asked_for_after_the_reply_and_only_once() {
    let mac = Mac::new();
    let mut process = mac.start();
    // A real request finds the permission, so the order of the frames is the real one.
    let (found, mut sentence) = mpsc::channel(1);
    let inner = process.planes.clone();
    process.planes.route_test_handler = Some(Arc::new(move || {
        let (planes, found) = (inner.clone(), found.clone());
        Box::pin(async move {
            let restart = &planes.permission_setup.restart;
            let said = restart.saw(&planes, &[(ScreenRecording, Pending)]).await;
            found.send(said).await.unwrap();
        })
    }));
    let request = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        7,
        1,
        42,
        b"{}".to_vec(),
    )
    .unwrap();
    crate::handle_frame(request, &process.writer, &process.planes)
        .await
        .unwrap();
    assert_eq!(sentence.recv().await.unwrap(), Some(RESTARTS_NOW));
    let reply = tokio::time::timeout(HANG_GUARD, process.wire.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((reply.header.channel, reply.header.corr), (7, 42));

    let request = process.asked().await;
    assert_eq!(mac.entries(), ["screen-recording"], "saved before we ask");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &std::path::Path| path.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&mac.file()), 0o600);
        assert_eq!(mode(mac.file().parent().unwrap()), 0o700);
    }
    process
        .answer(&request, FrameType::Response, SCHEDULED)
        .await;

    // The service may have to wait. Another request would change nothing.
    for permission in [ScreenRecording, Accessibility] {
        assert_eq!(
            process.call(permission, Pending).await,
            Some(HAS_TO_RESTART)
        );
        process.asks_nothing();
    }
    assert_eq!(mac.entries(), ["screen-recording"]);
}

fn waiting_card(home: &std::path::Path) -> Arc<ConsentDesk> {
    let store = Arc::new(FileRegistryStore::new(home.join("raised.json")));
    let now = crate::wall_clock_ms();
    let card = |id: &str, minutes_ago: u64, applied, answered| RaisedCard {
        elicitation_id: id.into(),
        session: SessionKey {
            owner: "\"direct\"".into(),
            scope_ref: "session".into(),
            scope_epoch: 1,
        },
        kind: CardKind::LoginImport,
        subject: id.into(),
        grant_ids: vec!["allow".into()],
        decline_id: "deny".into(),
        next_steps: Default::default(),
        applied,
        lifecycle: CardLifecycle {
            answered,
            raised_at_ms: Some(now - minutes_ago * 60_000),
            ..CardLifecycle::default()
        },
    };
    store
        .save(&[
            card("waits", 50, false, false),
            // These don't hold anything back.
            card("given up", 61, false, false),
            card("answered", 1, false, true),
            card("done", 1, true, true),
        ])
        .unwrap();
    Arc::new(ConsentDesk::with_store(
        Arc::new(crate::consent_drain::UnconfiguredCingulate),
        store,
    ))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Work {
    AgentBrowser,
    RunningCall,
    RestOfACall,
    ChromeTab,
    Card,
    LoginCapture,
}

impl Work {
    const ALL: [Self; 6] = [
        Self::AgentBrowser,
        Self::RunningCall,
        Self::RestOfACall,
        Self::ChromeTab,
        Self::Card,
        Self::LoginCapture,
    ];

    /// Begin it. The function that is returned ends it.
    fn begin(self, process: &mut Process, home: &std::path::Path) -> Box<dyn FnOnce(&Planes)> {
        let planes = &mut process.planes;
        match self {
            Self::AgentBrowser => {
                let LaunchSlot::Acquired { browser_session_id } =
                    planes.sessions.acquire_launch_slot("fonso")
                else {
                    panic!("a free slot");
                };
                Box::new(move |planes| {
                    cerebellum_browser::for_tests::abandon_launch_attempt(
                        &planes.sessions,
                        "fonso",
                        &browser_session_id,
                    );
                })
            }
            Self::RunningCall => {
                let call = planes.cancellations.register((5, 1, 1));
                Box::new(move |_| drop(call))
            }
            Self::RestOfACall => {
                let worker = planes.enter_detached_worker();
                Box::new(move |_| drop(worker))
            }
            Self::ChromeTab => {
                let route = Route {
                    channel: 6,
                    epoch: 1,
                };
                planes.user_browser.target().claim_for_test("tab", route);
                Box::new(move |planes| {
                    planes
                        .user_browser
                        .goodbye(route, ClaimRelease::RouteClosed);
                })
            }
            Self::Card => {
                planes.consent = waiting_card(home);
                Box::new(|planes| {
                    planes.consent.mark_applied("waits").unwrap();
                })
            }
            Self::LoginCapture => {
                let release = cerebellum_browser::for_tests::hold_capture_slot(&planes.capture);
                Box::new(move |_| release())
            }
        }
    }
}

#[tokio::test]
async fn each_piece_of_open_work_alone_holds_the_restart_back_until_it_ends() {
    for work in Work::ALL {
        let mac = Mac::new();
        let mut process = mac.start();
        let end = work.begin(&mut process, mac.folder.path());
        assert_eq!(
            process.call(ScreenRecording, Pending).await,
            Some(RESTARTS_LATER),
            "{work:?}"
        );
        process.still_waits().await;
        assert_eq!(mac.entries(), [""; 0], "{work:?}: nothing asked for yet");
        end(&process.planes);
        process.asked().await;
        assert_eq!(mac.entries(), ["screen-recording"], "{work:?}");
    }
}

#[tokio::test]
async fn the_restart_waits_for_the_last_piece_of_open_work() {
    let mac = Mac::new();
    let mut process = mac.start();
    let work = Work::ALL.map(|work| work.begin(&mut process, mac.folder.path()));
    for permission in [ScreenRecording, Accessibility] {
        assert_eq!(
            process.call(permission, Pending).await,
            Some(RESTARTS_LATER)
        );
    }
    for end in work {
        process.still_waits().await;
        end(&process.planes);
    }
    process.asked().await;
    assert_eq!(mac.entries(), ["screen-recording", "accessibility"]);
}

#[tokio::test]
async fn a_restart_that_did_not_help_is_not_asked_for_again() {
    let mac = Mac::new();
    let mut first = mac.start();
    first.call(ScreenRecording, Pending).await;
    let request = first.asked().await;
    first.answer(&request, FrameType::Response, SCHEDULED).await;

    let mut second = mac.start();
    for _ in 0..2 {
        assert_eq!(
            second.call(ScreenRecording, Pending).await,
            Some(STILL_UNUSABLE)
        );
        second.asks_nothing();
    }
    assert_eq!(mac.entries(), ["screen-recording"]);

    // Another permission is a reason of its own.
    assert_eq!(
        second.call(InputMonitoring, Pending).await,
        Some(RESTARTS_NOW)
    );
    second.asked().await;
    assert_eq!(mac.entries(), ["screen-recording", "input-monitoring"]);
    assert_eq!(
        second.call(ScreenRecording, Pending).await,
        Some(STILL_UNUSABLE)
    );
}

#[tokio::test]
async fn an_entry_goes_when_the_permission_works_or_is_off() {
    for changed in [Usable, Off] {
        let mac = Mac::new();
        let mut first = mac.start();
        let call = first.planes.cancellations.register((9, 1, 1));
        let both = [(ScreenRecording, Pending), (Accessibility, Pending)];
        first.restart().saw(&first.planes, &both).await;
        drop(call);
        first.asked().await;
        assert_eq!(mac.entries(), ["screen-recording", "accessibility"]);

        let mut second = mac.start();
        assert_eq!(second.call(ScreenRecording, changed).await, None);
        assert_eq!(mac.entries(), ["accessibility"], "{changed:?}");
        second.asks_nothing();

        // The person switched it on again, so a restart can help again.
        assert_eq!(
            second.call(ScreenRecording, Pending).await,
            Some(RESTARTS_NOW),
            "{changed:?}"
        );
        second.asked().await;
        assert_eq!(mac.entries(), ["accessibility", "screen-recording"]);
    }
}

#[tokio::test]
async fn nothing_is_asked_when_the_permission_was_switched_off_while_it_waited() {
    let mac = Mac::new();
    let mut process = mac.start();
    let end = Work::RunningCall.begin(&mut process, mac.folder.path());
    process.call(ScreenRecording, Pending).await;
    process.still_waits().await;
    assert_eq!(process.call(ScreenRecording, Off).await, None);
    end(&process.planes);
    while process.restart().state().waiting {
        tokio::task::yield_now().await;
    }
    process.asks_nothing();
    assert!(!mac.file().exists());
}

#[tokio::test]
async fn a_refused_request_leaves_no_entry_and_the_sentence_of_before() {
    // The first code is what a service says that doesn't know the request.
    for code in [
        "unknown_control_op",
        "restart_self_refused",
        "not_supervised",
    ] {
        let mac = Mac::new();
        let mut process = mac.start();
        process.call(ScreenRecording, Pending).await;
        let request = process.asked().await;
        process.refuse(&request, code).await;
        mac.until_entries_are(&[]).await;
        assert_eq!(
            process.call(ScreenRecording, Pending).await,
            Some(HAS_TO_RESTART),
            "{code}"
        );
        process.asks_nothing();
    }
}

#[tokio::test]
async fn a_busy_service_is_asked_once_more_after_the_next_call() {
    let mac = Mac::new();
    let mut process = mac.start();
    process.call(ScreenRecording, Pending).await;
    for _ in 0..2 {
        let request = process.asked().await;
        process.refuse(&request, BUSY).await;
        mac.until_entries_are(&[]).await;
        assert_eq!(
            process.call(ScreenRecording, Pending).await,
            Some(HAS_TO_RESTART)
        );
    }
    process.asks_nothing();
}

#[tokio::test]
async fn an_unanswered_request_may_have_been_taken_so_its_entry_stays() {
    let mac = Mac::new();
    let mut process = mac.start();
    process.call(ScreenRecording, Pending).await;
    process.asked().await;
    tokio::time::pause();
    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    assert_eq!(
        process.call(ScreenRecording, Pending).await,
        Some(HAS_TO_RESTART)
    );
    process.asks_nothing();
    assert_eq!(mac.entries(), ["screen-recording"]);
}

#[tokio::test]
async fn nothing_is_asked_elsewhere_or_of_a_service_that_cannot_restart_us() {
    let ask = &[MODULE_RESTART_SELF_OP][..];
    for (macos, supervised, ops) in [
        // Linux and Windows.
        (false, true, ask),
        // Somebody started this process by hand.
        (true, false, ask),
        // An older service.
        (true, true, &["permission.setup_show"][..]),
    ] {
        let mac = Mac::new();
        let mut process = Process::start_with(&mac.file(), macos, supervised, ops);
        assert_eq!(
            process.call(ScreenRecording, Pending).await,
            Some(HAS_TO_RESTART)
        );
        process.asks_nothing();
        assert!(!mac.file().exists());
    }
}

#[tokio::test]
async fn nothing_is_asked_when_the_file_cannot_be_read() {
    for damaged in ["{", r#"{"version":2,"asked_for":[]}"#] {
        let mac = Mac::new();
        std::fs::create_dir_all(mac.file().parent().unwrap()).unwrap();
        std::fs::write(mac.file(), damaged).unwrap();
        let mut process = mac.start();
        assert_eq!(
            process.call(ScreenRecording, Pending).await,
            Some(HAS_TO_RESTART)
        );
        process.call(ScreenRecording, Usable).await;
        process.asks_nothing();
        // A newer version may have written it.
        assert_eq!(std::fs::read_to_string(mac.file()).unwrap(), damaged);
    }
}

#[tokio::test]
async fn nothing_is_asked_without_a_place_for_the_file() {
    let mut process =
        Process::with_storage(Storage::Unavailable, true, true, &[MODULE_RESTART_SELF_OP]);
    assert_eq!(
        process.call(ScreenRecording, Pending).await,
        Some(HAS_TO_RESTART)
    );
    process.asks_nothing();
}

#[tokio::test]
async fn nothing_is_asked_when_the_file_cannot_be_written() {
    let mac = Mac::new();
    let mut process = mac.start();
    // A file where the folder belongs.
    std::fs::write(mac.file().parent().unwrap(), "").unwrap();
    assert_eq!(
        process.call(ScreenRecording, Pending).await,
        Some(HAS_TO_RESTART)
    );
    process.asks_nothing();

    let end = Work::RunningCall.begin(&mut process, mac.folder.path());
    assert_eq!(
        process.call(ScreenRecording, Pending).await,
        Some(RESTARTS_LATER)
    );
    process.still_waits().await;
    end(&process.planes);
    while process.restart().state().waiting {
        tokio::task::yield_now().await;
    }
    // Writing still fails, on a thread of its own. A request would follow at once.
    assert!(!process.restart().remember().await);
    process.asks_nothing();
}

#[tokio::test]
async fn a_module_that_already_stops_asks_nothing() {
    let mac = Mac::new();
    let mut process = mac.start();
    let end = Work::RunningCall.begin(&mut process, mac.folder.path());
    process.call(ScreenRecording, Pending).await;
    process.planes.draining.store(true, Ordering::Release);
    process.planes.drain_signal.send_replace(true);
    end(&process.planes);
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(process.wire.try_recv().is_err());
    assert_eq!(
        process.call(Accessibility, Pending).await,
        Some(HAS_TO_RESTART)
    );
    assert!(process.wire.try_recv().is_err());
    assert!(!mac.file().exists());
}
