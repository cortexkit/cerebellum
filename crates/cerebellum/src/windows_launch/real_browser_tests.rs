//! Native dispatch tests through the production Windows launch service.

use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use cerebellum_core::{
    identity::AcceptedBindFacts,
    journal::{FilesystemJournalStorage, LifecycleState, TerminalKind},
};
use cerebellum_windows::spawn::DevToolsProcess;
use serde_json::{json, Value};
use subc_protocol::{BindIdentity, Flags, Frame, FrameType, Priority, RouteTarget};

use crate::{
    browser_config::BrowserConfig,
    browser_launch::{AuthorizedLaunchIntent, DurableLaunchJournal, LAUNCH_JOURNAL_FILE_NAME},
    browser_launch_service::launch_journal_config,
    flat_tools::BROWSER_USE,
    HealthState, Planes,
};

use super::discovery::DiscoveryRoots;

#[derive(Default)]
pub(crate) struct LaunchTrace {
    pub(crate) events: Arc<Mutex<Vec<&'static str>>>,
    root_token: Mutex<Option<(u32, bool)>>,
}

thread_local! {
    static TRACE: RefCell<Option<Arc<LaunchTrace>>> = const { RefCell::new(None) };
}

pub(crate) struct TraceGuard(Option<Arc<LaunchTrace>>);

impl Drop for TraceGuard {
    fn drop(&mut self) {
        TRACE.replace(self.0.take());
    }
}

pub(crate) fn setup_trace(trace: Option<Arc<LaunchTrace>>) -> TraceGuard {
    TraceGuard(TRACE.replace(trace))
}

pub(crate) fn current_trace() -> Option<Arc<LaunchTrace>> {
    TRACE.with(|trace| trace.borrow().clone())
}

pub(crate) fn mark(event: &'static str) {
    if let Some(trace) = current_trace() {
        trace.events.lock().unwrap().push(event);
    }
}

pub(crate) fn observe_root(process: &DevToolsProcess) {
    if let Some(trace) = current_trace() {
        *trace.root_token.lock().unwrap() = process.token_integrity_and_administrators().ok();
    }
}

struct TestHome(PathBuf);

impl TestHome {
    fn new() -> Self {
        let mut nonce = [0; 8];
        getrandom::getrandom(&mut nonce).unwrap();
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ck-live-{:016x}", u64::from_le_bytes(nonce)));
        cerebellum_core::private_fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestHome {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        } else {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}

fn installed_chrome() -> PathBuf {
    let chrome: PathBuf = std::env::var_os("CK_WINDOWS_BROWSER_CHROME")
        .expect("CI must supply native Chrome Stable")
        .into();
    assert!(chrome.is_file(), "installed Chrome not found: {chrome:?}");
    chrome
}

fn explicit_config() -> BrowserConfig {
    let mut config = Planes::short_test_browser_config();
    config.executable_path = Some(installed_chrome());
    config.launch_handshake_deadline_ms = 20_000;
    config
}

fn open_journal(home: &Path) -> DurableLaunchJournal<FilesystemJournalStorage> {
    let path = home
        .join("cortexkit/cerebellum/journal")
        .join(LAUNCH_JOURNAL_FILE_NAME);
    DurableLaunchJournal::open(launch_journal_config(), FilesystemJournalStorage::new(path))
        .unwrap()
}

struct BrowserFixture {
    planes: Planes,
    trace: Arc<LaunchTrace>,
    home: TestHome,
    corr: u64,
}

impl BrowserFixture {
    fn new(
        home: TestHome,
        config: BrowserConfig,
        roots: DiscoveryRoots,
        session_kind: &str,
    ) -> Self {
        let (planes, service) = Planes::with_windows_browser_test_root(
            Arc::new(HealthState::new()),
            config,
            &home.0,
            roots,
            std::env::vars_os().collect(),
        )
        .unwrap();
        let trace = Arc::new(LaunchTrace::default());
        *service.test_trace.lock().unwrap() = Some(Arc::clone(&trace));
        let identity = BindIdentity::new("windows-fixture", "windows-fixture-session");
        let scope = subc_protocol::scope::ScopeStamp::new(
            subc_protocol::Principal::Reserved {
                module_id: "prefrontal".into(),
            },
            "windows-browser-fixture",
            1,
            subc_protocol::scope::ScopeKind::Head,
        )
        .with_owner_authorized(true)
        .with_attributes(
            subc_protocol::scope::ScopeAttributes::new()
                .with_agent_id(Some("windows-fixture-project".into()))
                .with_delegates(true),
        );
        planes.routes.insert_for_test(10, 1, AcceptedBindFacts::from_bind(
            &identity, crate::session_caller_principal_for_test(), Some(&json!({
                "agentProjectId":"windows-fixture-project",
                "sessionKind":session_kind,
                "effectiveCapabilityScope":["*"],
                "browserControlOperations":["browser.launch", "browser.status", "browser.close"],
            })), None, &RouteTarget::ToolProvider { module_id: "cerebellum".into() },
        ).with_scope(Some(scope)));
        Self {
            planes,
            trace,
            home,
            corr: 0,
        }
    }

    async fn call(&mut self, action: &str, mut args: Value) -> Value {
        self.corr += 1;
        args["browser"] = json!("own");
        args["action"] = json!(action);
        let frame = Frame::build(
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            10,
            1,
            self.corr,
            serde_json::to_vec(&json!({"name": BROWSER_USE, "arguments": args})).unwrap(),
        )
        .unwrap();
        let (writer, mut replies) = tokio::sync::mpsc::channel(8);
        crate::handle_tool_request_for_test_with_existing_planes(frame, &writer, &self.planes)
            .await
            .unwrap();
        let reply = replies
            .try_recv()
            .expect("the request has a terminal reply");
        let body: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(reply.header.ty, FrameType::Response, "{action}: {body}");
        body
    }

    fn intent(&self, sequence: u64, state: LifecycleState) -> AuthorizedLaunchIntent {
        let record = open_journal(&self.home.0).read_attempt(sequence).unwrap();
        assert_eq!(record.lifecycle, state);
        serde_json::from_slice(&record.descriptor_bytes).unwrap()
    }

    async fn launch(&mut self, disposition: &str) -> String {
        let reply = self.call("launch", json!({})).await;
        assert_eq!(reply["outcome"], "launched", "{reply}");
        assert_eq!(reply["profile_disposition"], disposition, "{reply}");
        reply["browser_session_id"].as_str().unwrap().to_owned()
    }

    async fn close(&mut self, session: &str, sequence: u64) {
        let reply = self
            .call("close", json!({"browser_session_id":session}))
            .await;
        assert_eq!(reply["outcome"], "closed", "{reply}");
        let record = open_journal(&self.home.0).read_attempt(sequence).unwrap();
        assert_eq!(record.terminal_kind, Some(TerminalKind::FinalizedCommitted));
        let events = self.trace.events.lock().unwrap();
        assert!(
            events.ends_with(&[
                "job zero active",
                "connection dropped",
                "custody and journal settled"
            ]),
            "{events:?}"
        );
    }
}

#[tokio::test]
#[ignore = "requires native installed Chrome; runs headless under the Windows CI real-browser phase"]
async fn windows_browser_real_public_launch_commits_before_resume_and_publishes_ready_session() {
    assert!(!crate::test_browser::windows_headful_ci());
    let mut fixture = BrowserFixture::new(
        TestHome::new(),
        explicit_config(),
        DiscoveryRoots::new(None, None, None),
        "primary",
    );
    let session = fixture.launch("durable").await;
    assert_eq!(
        *fixture.trace.events.lock().unwrap(),
        [
            "discovered",
            "custody acquired",
            "durable intent",
            "barred commitment",
            "resumed",
            "ready"
        ]
    );
    let intent = fixture.intent(1, LifecycleState::Dispatched);
    assert!(!intent.holder_id.is_empty());
    assert!(!intent.launch_attempt_id.is_empty());
    fixture.close(&session, 1).await;
}
