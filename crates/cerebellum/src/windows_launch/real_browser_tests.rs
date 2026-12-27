//! Native dispatch tests through the production Windows launch service.

use std::{
    cell::RefCell,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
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
use super::recovery::CustodyLocks;

mod ambient_data;
mod cleanup_diagnostics;
mod startup_diagnostics;
pub(crate) use startup_diagnostics::{
    append_startup_logging, observe_invocation, observe_startup_exit,
};

#[derive(Default)]
pub(crate) struct LaunchTrace {
    pub(crate) events: Arc<Mutex<Vec<&'static str>>>,
    root_token: Mutex<Option<(u32, bool)>>,
    root_primary_tid: Mutex<Option<u32>>,
    live_process: Mutex<Weak<DevToolsProcess>>,
    startup: startup_diagnostics::StartupDiagnostics,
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

pub(crate) fn observe_root(process: &DevToolsProcess, primary_tid: Option<u32>) {
    if let Some(trace) = current_trace() {
        *trace.root_token.lock().unwrap() = process.token_integrity_and_administrators().ok();
        *trace.root_primary_tid.lock().unwrap() = primary_tid;
    }
    startup_diagnostics::observe_root(process);
}

pub(crate) fn observe_live_process(process: &Arc<DevToolsProcess>) {
    if let Some(trace) = current_trace() {
        *trace.live_process.lock().unwrap() = Arc::downgrade(process);
    }
}

#[cfg(test)]
pub(crate) fn report_failure(step: &str, detail: impl std::fmt::Debug) {
    eprintln!("Windows browser diagnostics: {step}: {detail:?}");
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
        let Err(error) = fs::remove_dir_all(&self.0) else {
            return;
        };
        if !std::thread::panicking() {
            panic!(
                "could not remove Windows browser fixture {}: {error}\n{}",
                self.0.display(),
                cleanup_diagnostics::report(&self.0),
            );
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
    config.launch_handshake_deadline_ms = crate::browser_config::LAUNCH_HANDSHAKE_DEADLINE_MS;
    config.termination_grace_period_ms = 1_000;
    config.browser_exit_observation_deadline_ms = 5_000;
    config.navigation_settle_deadline_ms = 10_000;
    config.browser_idle_timeout_ms = 60_000;
    config
}

fn open_journal(home: &Path) -> DurableLaunchJournal<FilesystemJournalStorage> {
    let path = home
        .join("cortexkit/cerebellum/journal")
        .join(LAUNCH_JOURNAL_FILE_NAME);
    DurableLaunchJournal::open(launch_journal_config(), FilesystemJournalStorage::new(path))
        .unwrap()
}

mod capture_tests;
#[path = "fill.rs"]
mod fill;
mod present_tests;
mod process_security;

struct BrowserFixture {
    planes: Planes,
    trace: Arc<LaunchTrace>,
    home: TestHome,
    corr: u64,
    _ambient_data: ambient_data::AmbientDataHome,
}

impl BrowserFixture {
    fn new(
        home: TestHome,
        config: BrowserConfig,
        roots: DiscoveryRoots,
        session_kind: &str,
    ) -> Self {
        // Chrome needs the account's real shell folders. Cerebellum's data home
        // and Chrome's user-data-dir still come from the explicit fixture root.
        Self::with_environment(
            home,
            config,
            roots,
            session_kind,
            std::env::vars_os().collect(),
        )
    }

    fn with_environment(
        home: TestHome,
        config: BrowserConfig,
        roots: DiscoveryRoots,
        session_kind: &str,
        environment: Vec<(OsString, OsString)>,
    ) -> Self {
        use crate::browser_launch_service::{DISCOVERY_ATTEMPTS, STARTUP_RECOVERIES};
        let ambient_data = ambient_data::AmbientDataHome::capture();
        let discovery_before = DISCOVERY_ATTEMPTS.get();
        let recovery_before = STARTUP_RECOVERIES.get();
        let (planes, service) = Planes::with_windows_browser_test_root(
            Arc::new(HealthState::new()),
            config,
            &home.0,
            roots,
            environment,
        )
        .unwrap();
        assert_eq!(DISCOVERY_ATTEMPTS.get(), discovery_before);
        assert_eq!(STARTUP_RECOVERIES.get(), recovery_before + 1);
        let trace = Arc::new(LaunchTrace {
            startup: startup_diagnostics::StartupDiagnostics::in_test_home(&home.0),
            ..LaunchTrace::default()
        });
        *service._test_trace.lock().unwrap() = Some(Arc::clone(&trace));
        let identity = BindIdentity::new("windows-fixture", "windows-fixture-session");
        let scope = subc_protocol::scope::ScopeStamp::new(
            subc_protocol::Principal::Reserved {
                module_id: "prefrontal".into(),
            },
            "windows-browser-fixture",
            1,
            if session_kind == "subagent" {
                subc_protocol::scope::ScopeKind::Worker
            } else {
                subc_protocol::scope::ScopeKind::Head
            },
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
                "browserControlOperations":["browser.launch", "browser.status", "browser.close", "browser.present", "browser.resume"],
            })), None, &RouteTarget::ToolProvider { module_id: "cerebellum".into() },
        ).with_scope(Some(scope)));
        Self {
            planes,
            trace,
            home,
            corr: 0,
            _ambient_data: ambient_data,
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
        let result = body
            .get("structuredContent")
            .filter(|value| value.is_object())
            .cloned()
            .unwrap_or(body);
        if result["outcome"] == "no_session" && self.trace.events.lock().unwrap().contains(&"ready")
        {
            report_failure(action, format_args!("{}", self.failure_report(&result)));
        }
        result
    }

    fn failure_report(&self, reply: &Value) -> String {
        let log = self.trace.startup.report(reply);
        let events = self.trace.events.lock().unwrap();
        format!("{log}\nlaunch and teardown events: {events:?}")
    }

    fn intent(&self, sequence: u64, state: LifecycleState) -> AuthorizedLaunchIntent {
        let record = open_journal(&self.home.0).read_attempt(sequence).unwrap();
        assert_eq!(record.lifecycle, state);
        let intent = serde_json::from_slice(&record.descriptor_bytes).unwrap();
        assert!(profile_path(&intent).starts_with(self.home.0.join("cortexkit/cerebellum/browser")));
        intent
    }

    async fn allow_page(&self, origin: &str) {
        use crate::authorization::{ActionGrant, GrantStore, Severity};
        let facts = self
            .planes
            .routes
            .get(10, 1)
            .expect("fixture bind is registered");
        let grants = self.planes.management.websites.browser_grants();
        *grants.lock().await = GrantStore::new([ActionGrant::new(
            "windows-local-test-page",
            1,
            &facts.identity.conversation_key,
            Severity::new(4, false, false),
            [origin],
        )]);
    }

    async fn launch(&mut self, disposition: &str) -> String {
        let reply = self.call("launch", json!({})).await;
        assert_eq!(
            reply["outcome"],
            "launched",
            "{}",
            self.trace.startup.report(&reply)
        );
        assert_eq!(reply["profile_disposition"], disposition, "{reply}");
        reply["browser_session_id"].as_str().unwrap().to_owned()
    }

    async fn close(&mut self, session: &str, sequence: u64) {
        let reply = self
            .call("close", json!({"browser_session_id":session}))
            .await;
        assert_eq!(
            reply["outcome"],
            "closed",
            "{}",
            self.failure_report(&reply)
        );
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
#[ignore = "ci: requires native installed Chrome; runs under the Windows CI real-browser phase"]
async fn windows_browser_real_refuses_missing_local_app_data_before_launch_effects() {
    use cerebellum_core::journal::JournalError;

    let environment = std::env::vars_os()
        .filter(|(name, _)| !name.eq_ignore_ascii_case("LOCALAPPDATA"))
        .collect();
    let mut fixture = BrowserFixture::with_environment(
        TestHome::new(),
        explicit_config(),
        DiscoveryRoots::new(None, None, None),
        "primary",
        environment,
    );
    let custody = fixture
        .home
        .0
        .join("cortexkit/cerebellum/browser/.ck-browser-profile-custody");
    let custody_entries = || {
        custody.is_dir().then(|| {
            fs::read_dir(&custody)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<std::collections::BTreeSet<_>>()
        })
    };
    let before = custody_entries();

    let reply = fixture.call("launch", json!({})).await;
    assert_eq!(reply["outcome"], "launch_refused", "{reply}");
    assert_eq!(
        reply["reason_code"], "windows_session_unavailable",
        "{reply}"
    );
    assert_eq!(
        reply["remedy"],
        "The browser can't start: Windows didn't give CortexKit a usable local app data folder. Sign out of Windows and sign in again, then start CortexKit."
    );
    // The first trace event is discovery; custody and process creation come later.
    assert!(fixture.trace.events.lock().unwrap().is_empty());
    assert_eq!(custody_entries(), before);
    assert!(matches!(
        open_journal(&fixture.home.0).read_attempt(1),
        Err(JournalError::ObligationUnknown)
    ));
}

#[tokio::test]
#[ignore = "ci: requires native installed Chrome; runs headless under the Windows CI real-browser phase"]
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
    let image = &verified_image(&intent).canonical_image_path;
    let forms = cerebellum_windows::identity::checked_path_forms(image.as_os_str()).unwrap();
    assert_eq!(
        fixture.trace.startup.working_directory().as_deref(),
        Path::new(forms.spawn()).parent(),
        "CreateProcess must receive the Application folder, not the profile"
    );
    fixture.close(&session, 1).await;
}

const PAGE: &str = r#"<!doctype html><meta charset=utf-8><title>Windows browser fixture</title>
<style>
  body { min-height: 3000px; }
  main { position: fixed; inset: 12px auto auto 12px; background: white; color: black; }
  button { min-width: 160px; height: 36px; }
  html { scroll-behavior: auto; }
</style>
<main>
  <button type=button id=point>Separate point target</button>
  <h1>Windows browser fixture</h1>
  <button type=button id=toggle>Toggle fixture</button>
  <form id=entry>
    <label for=message>Fixture text</label><input id=message type=text autocomplete=off>
    <button>Submit fixture</button>
  </form>
  <p id=toggleState>fixture-toggle-off</p><p id=pointState>fixture-point-off</p>
  <p id=typeState>fixture-input-empty</p><p id=submitState>fixture-not-submitted</p>
  <p id=scrollState>fixture-scroll-0</p>
</main>
<script>
  const element = id => document.getElementById(id);
  element('toggle').onclick = () => { element('toggleState').textContent = 'fixture-toggle-on'; };
  element('point').onclick = () => { element('pointState').textContent = 'fixture-point-on'; };
  element('message').oninput = e => { element('typeState').textContent = `fixture-typed-${e.target.value}`; };
  element('entry').onsubmit = e => {
    e.preventDefault();
    element('submitState').textContent = `fixture-submitted-${element('message').value}`;
  };
  window.addEventListener('scroll', () => { element('scrollState').textContent = `fixture-scroll-${scrollY}`; });
</script>"#;

struct FixturePage {
    address: std::net::SocketAddr,
    stop: Arc<std::sync::atomic::AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl FixturePage {
    fn new() -> Self {
        Self::on(std::net::Ipv4Addr::LOCALHOST.into())
    }

    fn on(host: std::net::IpAddr) -> Self {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        let listener = std::net::TcpListener::bind((host, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let worker = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                let mut stream = stream.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                if stream.read(&mut [0; 4096]).is_ok_and(|length| length != 0) {
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}", PAGE.len());
                }
            }
        });
        Self {
            address,
            stop,
            worker: Some(worker),
        }
    }

    fn origin(&self) -> String {
        format!("http://{}", self.address)
    }
}

impl Drop for FixturePage {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        let _ = std::net::TcpStream::connect(self.address);
        self.worker.take().unwrap().join().unwrap();
    }
}

fn assert_ok(reply: &Value) {
    assert_eq!(reply["outcome"], "ok", "{reply}");
}

fn assert_source_origin(reply: &Value, expected: &str) {
    let actual = reply["source_origin"]
        .as_str()
        .expect("reply has a source origin");
    assert_eq!(
        crate::classification::canonical_origin_from_url(actual).as_deref(),
        Some(expected),
        "{reply}"
    );
}

fn state_text(snapshot: &Value) -> &str {
    assert_ok(snapshot);
    snapshot["state_text"]
        .as_str()
        .expect("snapshot has page text")
}

fn observed_page_text(snapshot: &Value) -> (&str, &str) {
    let (header, body) = state_text(snapshot)
        .split_once('\n')
        .expect("snapshot has a header and body");
    // A new read can have a new snapshot ID even when nothing on the page changed.
    let (title_and_url, _) = header
        .rsplit_once(" · snapshot ")
        .expect("snapshot header names its ID");
    (title_and_url, body)
}

async fn read_marker(fixture: &mut BrowserFixture, marker: &str) -> Value {
    fixture
        .call("snapshot", json!({"text_filter":marker}))
        .await
}

fn marker_line<'a>(text: &'a str, marker: &str) -> &'a str {
    // A no-match notice echoes the text filter. Only a rendered element is proof
    // that the browser actually returned the requested page text.
    text.lines()
        .find(|line| {
            line.split_whitespace()
                .next()
                .is_some_and(crate::snapshot_store::valid_ref)
                && line.contains(marker)
        })
        .unwrap_or_else(|| panic!("missing {marker}: {text}"))
}

async fn assert_page(fixture: &mut BrowserFixture, markers: &[&str]) {
    for marker in markers {
        // Repeated paragraphs are folded in the outline. Ask for the text
        // directly instead of assuming the outline renders every paragraph.
        let snapshot = read_marker(fixture, marker).await;
        marker_line(state_text(&snapshot), marker);
    }
}

fn element_ref<'a>(snapshot: &'a Value, role: &str, label: &str) -> &'a str {
    crate::browser_fixture_outline_refs::find_ref(state_text(snapshot), role, label)
        .unwrap_or_else(|| panic!("missing actionable ref for {role} {label}: {snapshot}"))
}

fn screenshot_point(image: &Value, x_css: f64, y_css: f64) -> Value {
    assert_ok(image);
    let rect = &image["input_rect"];
    let pixel = |point: f64, origin: &str, extent: &str, pixel_extent: &str| {
        let pixel = (point - rect[origin].as_f64().unwrap())
            * image[pixel_extent].as_f64().unwrap()
            / rect[extent].as_f64().unwrap();
        assert!(pixel > 0.0 && pixel < image[pixel_extent].as_f64().unwrap());
        pixel.round() as i64
    };
    json!({"x": pixel(x_css, "x_input_css", "width_input_css", "image_width_px"),
           "y": pixel(y_css, "y_input_css", "height_input_css", "image_height_px")})
}

fn profile_path(intent: &AuthorizedLaunchIntent) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    let (pairs, remainder) = intent.profile.canonical_profile_path.as_chunks::<2>();
    assert!(remainder.is_empty());
    let units = pairs
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect::<Vec<_>>();
    PathBuf::from(OsString::from_wide(&units))
}

#[tokio::test]
#[ignore = "ci: requires native installed Chrome and an elevated Windows CI runner"]
async fn windows_browser_real_dispatch_drives_a_disposable_profile_and_removes_it() {
    use crate::profile_custody::{
        ProfileCustodyAcquisition, ProfileCustodyKey, ProfileCustodyRelease,
    };
    assert!(!crate::test_browser::windows_headful_ci());
    let elevated = cerebellum_windows::current_process_token_facts().unwrap();
    assert!(
        elevated.elevated,
        "Windows CI must exercise the elevated-parent cut"
    );
    let page = FixturePage::new();
    let origin = page.origin();
    let url = format!("{origin}/");
    let mut fixture = BrowserFixture::new(
        TestHome::new(),
        explicit_config(),
        DiscoveryRoots::new(None, None, None),
        "subagent",
    );
    fixture.allow_page(&origin).await;
    let session = fixture.launch("disposable").await;
    assert_eq!(
        *fixture.trace.root_token.lock().unwrap(),
        Some((0x2000, false))
    );
    let intent = fixture.intent(1, LifecycleState::Dispatched);
    let profile = profile_path(&intent);
    assert!(profile.is_dir());
    let managed_root = fixture.home.0.join("cortexkit/cerebellum/browser");
    assert!(profile.starts_with(&managed_root));
    let key = ProfileCustodyKey::disposable_route(
        &intent.route.agent_project_id,
        &intent.route.conversation_key,
        &intent.launch_attempt_id,
    );
    let mut custody = CustodyLocks::open_filesystem(managed_root).unwrap();
    let holder = custody.mint_holder().unwrap();
    assert!(
        matches!(custody.acquire(key.clone(), holder.clone()).unwrap(), ProfileCustodyAcquisition::ProfileBusy { holder_id } if holder_id.as_str() == intent.holder_id)
    );

    let severity = json!({"tier": 4, "credential": false, "financial": false});
    let navigated = fixture.call("navigate", json!({"url":url, "wait":"settle", "intent":"read the controlled fixture page", "severity":severity})).await;
    assert_ok(&navigated);
    assert_eq!(navigated["url_final"], url);
    assert_page(
        &mut fixture,
        &[
            "Windows browser fixture",
            "fixture-toggle-off",
            "fixture-point-off",
            "fixture-input-empty",
            "fixture-not-submitted",
            "fixture-scroll-0",
        ],
    )
    .await;
    let initial = fixture.call("snapshot", json!({})).await;
    assert_source_origin(&initial, &origin);
    let clicked = fixture.call("click", json!({"ref":element_ref(&initial, "button", "Toggle fixture"), "snapshot_id":initial["snapshot_id"], "intent":"change the fixture toggle", "severity":severity})).await;
    assert_ok(&clicked);
    assert_page(&mut fixture, &["fixture-toggle-on", "fixture-point-off"]).await;

    // A point call has to echo the screenshot it was planned against.
    let aim = fixture.call("screenshot", json!({})).await;
    let clicked = fixture.call("click_point", json!({"point":screenshot_point(&aim, 28.0, 24.0), "snapshot_id":aim["snapshot_id"], "image_width_px":aim["image_width_px"], "image_height_px":aim["image_height_px"], "intent":"click the separate fixture button", "severity":severity})).await;
    assert_ok(&clicked);
    assert_page(
        &mut fixture,
        &[
            "fixture-toggle-on",
            "fixture-point-on",
            "fixture-input-empty",
        ],
    )
    .await;
    let pointed = fixture.call("snapshot", json!({})).await;

    let typed = fixture.call("type", json!({"ref":element_ref(&pointed, "textbox", "Fixture text"), "text":"typed-by-cerebellum", "snapshot_id":pointed["snapshot_id"]})).await;
    assert_ok(&typed);
    assert_page(
        &mut fixture,
        &["fixture-typed-typed-by-cerebellum", "fixture-not-submitted"],
    )
    .await;
    let typed = fixture.call("snapshot", json!({})).await;
    let pressed = fixture.call("press_key", json!({"ref":element_ref(&typed, "textbox", "Fixture text"), "snapshot_id":typed["snapshot_id"], "key":"enter"})).await;
    assert_ok(&pressed);
    assert_page(
        &mut fixture,
        &[
            "fixture-typed-typed-by-cerebellum",
            "fixture-submitted-typed-by-cerebellum",
            "fixture-scroll-0",
        ],
    )
    .await;

    assert_ok(
        &fixture
            .call("scroll", json!({"direction":"down", "amount":480}))
            .await,
    );
    let scrolled = fixture.call("snapshot", json!({})).await;
    let scroll_marker = read_marker(&mut fixture, "fixture-scroll-").await;
    let scroll_state = state_text(&scroll_marker);
    let offset = marker_line(scroll_state, "fixture-scroll-")
        .split_once("fixture-scroll-")
        .unwrap()
        .1
        .split(|ch: char| !ch.is_ascii_digit())
        .next()
        .unwrap()
        .parse::<u32>()
        .unwrap();
    assert!(offset > 0, "{scroll_state}");
    let image = fixture.call("screenshot", json!({})).await;
    assert_ok(&image);
    assert_source_origin(&image, &origin);
    assert_eq!(image["document_epoch"], initial["document_epoch"]);
    assert_eq!(image["image"]["mime"], "image/webp");
    assert!(image["image_width_px"].as_u64().is_some_and(|n| n > 0));
    assert!(image["image_height_px"].as_u64().is_some_and(|n| n > 0));
    let status = fixture.call("status", json!({})).await;
    assert_eq!(status["outcome"], "ready", "{status}");
    assert_eq!(status["browser_session_id"], session);
    let after = fixture.call("snapshot", json!({})).await;
    assert_eq!(after["document_epoch"], initial["document_epoch"]);
    assert_eq!(observed_page_text(&after), observed_page_text(&scrolled));
    let after_scroll = read_marker(&mut fixture, "fixture-scroll-").await;
    assert_eq!(
        observed_page_text(&after_scroll),
        observed_page_text(&scroll_marker)
    );

    fixture.close(&session, 1).await;
    assert!(!profile.exists(), "the disposable profile survived close");
    let ProfileCustodyAcquisition::Acquired(next) = custody.acquire(key, holder).unwrap() else {
        panic!("the exact disposable reservation remains held after close");
    };
    assert_eq!(
        custody.release_exact(&next).unwrap(),
        ProfileCustodyRelease::Released
    );
}

/// Chrome writes an IPv6 address in brackets when it reports where a page came from. If it
/// ever changes that, the address can't be read any more, and every public page at an IPv6
/// address counts as one of the person's own network. Tests with written-out events don't
/// notice, because they repeat the form that was current when they were written.
#[tokio::test]
#[ignore = "ci: requires native installed Chrome"]
async fn windows_browser_real_recognizes_the_ipv6_address_of_a_page() {
    assert!(!crate::test_browser::windows_headful_ci());
    let loopback = std::net::Ipv6Addr::LOCALHOST.into();
    let page = FixturePage::on(loopback);
    let origin = page.origin();
    let mut fixture = BrowserFixture::new(
        TestHome::new(),
        explicit_config(),
        DiscoveryRoots::new(None, None, None),
        "subagent",
    );
    fixture.allow_page(&origin).await;
    let session = fixture.launch("disposable").await;
    let navigated = fixture
        .call(
            "navigate",
            json!({
                "url": format!("{origin}/"), "wait": "settle",
                "intent": "open the fixture page at an IPv6 address",
                "severity": {"tier": 4, "credential": false, "financial": false},
            }),
        )
        .await;
    assert_ok(&navigated);
    assert_page(&mut fixture, &["Windows browser fixture"]).await;

    let route = fixture.planes.routes.get(10, 1).unwrap();
    let key = route.identity.conversation_key.clone();
    let clock = fixture.planes.lease_clock.as_ref();
    let crate::browser_session::DispatchAdmission::Accepted(mut operation) =
        fixture.planes.sessions.accept_dispatch(&key, clock)
    else {
        panic!("the launched browser accepts an operation");
    };
    let document = tokio::task::spawn_blocking(move || {
        let document = operation.committed_document(&key, 10_000);
        operation.finish();
        document
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        document.network.remote_ip_address,
        Some(loopback),
        "Chrome's address for the page wasn't understood: {document:?}"
    );
    assert!(!document.network.is_public("https://www.example.com"));

    fixture.close(&session, 1).await;
}

fn copy_application(source: &Path, destination: &Path) {
    use std::os::windows::fs::MetadataExt;
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).unwrap();
        assert_eq!(
            metadata.file_attributes() & 0x400,
            0,
            "fixture source contains a reparse entry: {path:?}"
        );
        let target = destination.join(entry.file_name());
        if metadata.is_dir() {
            copy_application(&path, &target);
        } else {
            assert!(metadata.is_file());
            fs::copy(path, target).unwrap();
        }
    }
}

fn reviewed_discovery_config(home: &Path) -> BrowserConfig {
    use subc_client_rs::config::{
        ConfigStatus, ConfigView, Layer, LayerValue, Schema, ValidationContext,
    };
    let config_file = home.join("cerebellum.jsonc");
    let operator = json!({"browser": {
        "mode": "automatic"
    }});
    fs::write(&config_file, operator.to_string()).unwrap();
    let declaration = crate::settings::config_declaration(&config_file).unwrap();
    let schema = Schema::new(declaration.schema).unwrap();
    let loaded = serde_json::from_slice(&fs::read(&config_file).unwrap()).unwrap();
    let tuple = schema
        .review_tuple(
            &[LayerValue::new(Layer::User, loaded)],
            &ValidationContext::new("cerebellum", None),
        )
        .unwrap();
    let view = ConfigView::new(
        0,
        tuple.effective,
        tuple.sources,
        vec![],
        ConfigStatus::Active,
    );
    let browser = crate::settings::StartupSettings::from_view(&view)
        .unwrap()
        .browser;
    assert_eq!(
        browser.choice,
        crate::browser_choice::BrowserChoice::Automatic {
            product: crate::browser_choice::BrowserProduct::ChromeStable,
        }
    );
    let config = browser.timing.into_pathless_config();
    assert_eq!(config.executable_path, None);
    config
}

fn verified_image(
    intent: &AuthorizedLaunchIntent,
) -> &crate::browser_launch::WindowsVerifiedExecutable {
    let crate::browser_launch::VerifiedExecutableIdentity::WindowsImage(identity) =
        &intent.verified_executable_identity
    else {
        panic!(
            "expected Windows image evidence under {}",
            intent.launch_attempt_id
        );
    };
    identity
}

#[tokio::test]
#[ignore = "ci: copies and launches the CI runner's native Chrome under synthetic discovery roots"]
async fn windows_browser_real_pathless_settings_discovers_the_per_user_image() {
    use super::discovery::SkipReason;
    assert!(!crate::test_browser::windows_headful_ci());
    let home = TestHome::new();
    let program_files = home.0.join("program-files");
    let program_files_x86 = home.0.join("program-files-x86");
    let local = home.0.join("local-appdata");
    let application = local.join("Google/Chrome/Application");
    let roots = DiscoveryRoots::new(
        Some(program_files.clone()),
        Some(program_files_x86.clone()),
        Some(local.clone()),
    );
    let config = reviewed_discovery_config(&home.0);
    let mut fixture = BrowserFixture::new(home, config, roots, "primary");
    assert!(
        !program_files.exists() && !program_files_x86.exists() && !local.exists(),
        "plane construction must not populate any discovery root"
    );
    fs::create_dir(&program_files).unwrap();
    fs::create_dir(&program_files_x86).unwrap();
    copy_application(installed_chrome().parent().unwrap(), &application);
    let selected = fs::canonicalize(application.join("chrome.exe")).unwrap();
    let session = fixture.launch("durable").await;
    let intent = fixture.intent(1, LifecycleState::Dispatched);
    let image = verified_image(&intent);
    assert!(!intent.launch_attempt_id.is_empty());
    assert_eq!(image.canonical_image_path, selected);
    assert_eq!(image.publisher, "Google LLC");
    assert_eq!(image.install_writable_by_user, Some(true));
    assert_eq!(image.skipped_candidates.len(), 2);
    for (skipped, root) in image
        .skipped_candidates
        .iter()
        .zip([program_files, program_files_x86])
    {
        assert_eq!(
            skipped.path,
            root.join(r"Google\Chrome\Application\chrome.exe")
        );
        assert_eq!(skipped.reason, SkipReason::Missing);
    }
    fixture.close(&session, 1).await;
}

fn protect_install(
    root: &Path,
) -> Vec<(PathBuf, cerebellum_windows::writability::InstallFixtureAcl)> {
    use cerebellum_windows::writability::InstallFixtureAcl;
    fn walk(path: &Path, acl: &mut Vec<(PathBuf, InstallFixtureAcl)>) {
        acl.push((path.to_owned(), InstallFixtureAcl::open(path).unwrap()));
        if path.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                walk(&entry.unwrap().path(), acl);
            }
        }
    }
    let mut acl = Vec::new();
    walk(root, &mut acl);
    for (_, handle) in &acl {
        handle.read_execute().unwrap();
    }
    acl
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InstallHealthCounts {
    writable: u64,
    unknown: u64,
    bypassed: u64,
}

/// Read the install launch counts where an operator sees them: in health.
fn install_health_counts() -> InstallHealthCounts {
    let subc_protocol::session::ModuleControlResponse::HealthCheck {
        metrics: Some(metrics),
        ..
    } = crate::with_process_gauges(HealthState::new().report())
    else {
        panic!("health reports metrics");
    };
    let count = |name: &str| {
        metrics[name]
            .as_u64()
            .unwrap_or_else(|| panic!("health has no {name} count"))
    };
    InstallHealthCounts {
        writable: count("browserInstallWritableLaunches"),
        unknown: count("browserInstallWritabilityUnknownLaunches"),
        bypassed: count("browserMachineInstallBypassedLaunches"),
    }
}

mod guard_tests;

#[tokio::test]
#[ignore = "ci: requires native Chrome in a test-owned protected Windows install copy"]
async fn windows_browser_real_install_acl_records_false_true_and_unknown() {
    assert!(!crate::test_browser::windows_headful_ci());
    let home = TestHome::new();
    let application = home.0.join("install/Application");
    copy_application(installed_chrome().parent().unwrap(), &application);
    let sentinel = application.join("unreadable-acl-fixture.dll");
    fs::write(&sentinel, b"not a loaded DLL").unwrap();
    let mut config = explicit_config();
    config.executable_path = Some(application.join("chrome.exe"));
    let mut fixture = BrowserFixture::new(
        home,
        config,
        DiscoveryRoots::new(None, None, None),
        "primary",
    );
    let acl = protect_install(&application);
    let (dll_path, dll) = acl
        .iter()
        .find(|(path, _)| path.file_name() == Some(OsStr::new("chrome.dll")))
        .expect("installed Chrome carries its versioned DLL");
    assert_ne!(dll_path.parent(), Some(application.as_path()));
    let (_, unreadable) = acl.iter().find(|(path, _)| *path == sentinel).unwrap();
    let before = install_health_counts();
    for (sequence, expected) in [(1, Some(false)), (2, Some(true)), (3, None)] {
        if sequence == 2 {
            dll.add_write_data().unwrap();
        } else if sequence == 3 {
            dll.read_execute().unwrap();
            unreadable.remove_read_control().unwrap();
        }
        let reply = fixture.call("launch", json!({})).await;
        assert_eq!(
            reply["outcome"],
            "launched",
            "{}",
            fixture.trace.startup.report(&reply)
        );
        assert!(
            reply.get("warning").is_none() && reply.get("warnings").is_none(),
            "{reply}"
        );
        let session = reply["browser_session_id"].as_str().unwrap();
        let intent = fixture.intent(sequence, LifecycleState::Dispatched);
        assert_eq!(verified_image(&intent).install_writable_by_user, expected);
        fixture.close(session, sequence).await;
    }
    let after = install_health_counts();
    assert_eq!(after.writable, before.writable + 1);
    assert_eq!(after.unknown, before.unknown + 1);
    assert_eq!(
        after.bypassed, before.bypassed,
        "there is no machine-wide root"
    );
    // Restoration uses the same WRITE_DAC handles that predate protection.
    unreadable.read_execute().unwrap();
    drop(acl);
}

#[tokio::test]
#[ignore = "ci: requires CI=true and CK_WINDOWS_BROWSER_HEADFUL_CI=1 with native installed Chrome"]
async fn windows_browser_headful_public_launch_passes_the_unmodified_vector() {
    use cerebellum_windows::{identity::checked_path_forms, spawn::read_command_line_arguments};
    assert!(
        crate::test_browser::windows_headful_ci(),
        "headful launch must never start without the CI gate"
    );
    let mut fixture = BrowserFixture::new(
        TestHome::new(),
        explicit_config(),
        DiscoveryRoots::new(None, None, None),
        "primary",
    );
    let session = fixture.launch("durable").await;
    let intent = fixture.intent(1, LifecycleState::Dispatched);
    let profile = profile_path(&intent);
    let forms = checked_path_forms(profile.as_os_str()).unwrap();
    let working_directory = Path::new(forms.spawn());
    let mut expected = crate::browser_launch_service::browser_launch_arguments(
        working_directory,
        &working_directory.join("crash-dumps"),
    );
    let line = intent
        .launch_vector
        .lp_command_line
        .as_deref()
        .expect("Windows records its command line");
    let (units, remainder) = line.as_chunks::<2>();
    assert!(remainder.is_empty());
    let actual = read_command_line_arguments(
        &units
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let (image, actual) = actual.split_first().unwrap();
    assert_eq!(
        fs::canonicalize(image).unwrap(),
        verified_image(&intent).canonical_image_path
    );
    let pipe = actual.last().unwrap();
    assert!(pipe
        .to_str()
        .unwrap()
        .starts_with("--remote-debugging-io-pipes="));
    expected.push(pipe.clone());
    assert_eq!(actual, expected);
    fixture.close(&session, 1).await;
}

#[derive(Clone, Copy, Debug)]
enum RecoveryCut {
    BeforeIntent,
    IntentOnly,
    PartialAttachment,
    UnreadableJournal,
    CurrentHolder,
}

fn plant_registry_attachment(home: &Path, facts: &AcceptedBindFacts, cut: RecoveryCut) -> PathBuf {
    use crate::browser_launch::{
        AttestedLaunchRequest, BrowserProcessGeneration, LaunchGenerationRecord, LaunchJournalPort,
        LaunchProfile, LaunchProfileIdentity, LaunchRouteIdentity, PreSpawnIdentityVerification,
        ProfileBoundLaunch, VerifiedExecutableIdentity, WindowsLaunchJournalInput,
    };
    use crate::profile::{DispatchCommitmentToken, InvocationToken, JournalReservationHandle};
    use crate::profile_custody::{
        current_supervisor_generation, FilesystemProfileCustodyJournal, KernelSupervisorLiveness,
        ProfileCustodyKey, ProfileCustodyLocks, SupervisorGeneration,
    };

    let current = current_supervisor_generation().unwrap();
    let owner = if matches!(cut, RecoveryCut::CurrentHolder) {
        current
    } else {
        // Same PID but a different FILETIME is positive evidence that the
        // recorded generation is gone. No fixture process needs to be signaled.
        SupervisorGeneration::from_windows_filetime(current.pid, current.start_time + 1)
    };
    let mut lifecycle = super::data_root::open_at_data_home(home).unwrap().unwrap();
    let root = lifecycle.registry().root().canonical_path().to_owned();
    let custody =
        FilesystemProfileCustodyJournal::open(root.join(".ck-browser-profile-custody")).unwrap();
    let mut locks =
        ProfileCustodyLocks::open(&root, owner, custody, KernelSupervisorLiveness).unwrap();
    let invocation = InvocationToken::from_trusted_invocation("fixture-invocation");
    let reservation =
        JournalReservationHandle::from_recorded_reservation(&invocation, "fixture-reservation");
    let commitment = DispatchCommitmentToken::from_durable_commitment(
        &invocation,
        &reservation,
        "fixture-commitment",
    );
    let context = crate::browser_launch_shared::stamped_context(facts).unwrap();
    let mut binding = ProfileBoundLaunch::new(&mut lifecycle, &mut locks);
    let prepared = binding
        .acquire_and_prepare(
            ProfileCustodyKey::durable(context.agent_project_id()),
            &invocation,
            &reservation,
            &context,
        )
        .unwrap();
    let opened = binding
        .launch_windows_prepared(prepared, &commitment, "prior-attempt")
        .unwrap();
    let directory = opened.profile_directory().to_owned();
    if matches!(
        cut,
        RecoveryCut::IntentOnly | RecoveryCut::PartialAttachment | RecoveryCut::UnreadableJournal
    ) {
        let path = home
            .join("cortexkit/cerebellum/journal")
            .join(LAUNCH_JOURNAL_FILE_NAME);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut journal = DurableLaunchJournal::open(
            launch_journal_config(),
            FilesystemJournalStorage::prepare(&path).unwrap(),
        )
        .unwrap();
        let request = AttestedLaunchRequest {
            launch_attempt_id: "prior-attempt".into(),
            holder_id: opened.holder_id().as_str().to_owned(),
            route: LaunchRouteIdentity {
                principal: "fixture".into(),
                conversation_key: context.conversation_key().into(),
                agent_project_id: context.agent_project_id().into(),
                session_kind: facts.identity.session_kind,
            },
            profile: LaunchProfileIdentity {
                canonical_profile_path: Vec::new(),
                disposition: LaunchProfile::Registry(facts.identity.profile_disposition),
                profile_uuid: lifecycle
                    .current_open(context.conversation_key())
                    .profile_uuid
                    .unwrap(),
            },
            executable: home.join("never-started.exe"),
            arguments: Vec::new(),
            environment: Vec::new(),
            verified_executable_identity: VerifiedExecutableIdentity::ImageDigest {
                sha256: "0".repeat(64),
            },
            pre_spawn_identity_verification: PreSpawnIdentityVerification::Established,
            windows_journal: Some(WindowsLaunchJournalInput {
                supervisor: owner,
                canonical_profile_path: directory.clone(),
                command_line: "never-started.exe".encode_utf16().collect(),
            }),
        };
        let intent = request.durable_intent();
        let mut handle = journal.record_intent(&intent).unwrap();
        if matches!(cut, RecoveryCut::PartialAttachment) {
            journal
                .record_generation(
                    &mut handle,
                    &LaunchGenerationRecord {
                        intent,
                        process_generation: BrowserProcessGeneration::from_windows_filetime(
                            current.pid,
                            current.start_time + 2,
                        ),
                    },
                )
                .unwrap();
        }
        if matches!(cut, RecoveryCut::UnreadableJournal) {
            drop(journal);
            fs::write(path, b"unreadable launch journal").unwrap();
        }
    }
    directory
}

fn recovery_facts() -> AcceptedBindFacts {
    let identity = BindIdentity::new("windows-fixture", "old-owner-route");
    AcceptedBindFacts::from_bind(
        &identity,
        crate::session_caller_principal_for_test(),
        Some(
            &json!({ "agentProjectId":"fixture-project", "sessionKind":"primary", "effectiveCapabilityScope":["*"] }),
        ),
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
}

#[test]
fn windows_attachment_recovery_uses_only_a_complete_pre_intent_or_settled_launch() {
    use crate::browser_launch_service::ProductionLaunchService;
    let facts = recovery_facts();
    for cut in [
        RecoveryCut::BeforeIntent,
        RecoveryCut::IntentOnly,
        RecoveryCut::PartialAttachment,
        RecoveryCut::UnreadableJournal,
        RecoveryCut::CurrentHolder,
    ] {
        let home = TestHome::new();
        let directory = plant_registry_attachment(&home.0, &facts, cut);
        let registry = home
            .0
            .join("cortexkit/cerebellum/browser/.ck-browser-profile-registry-v1.json");
        let before = fs::read(&registry).unwrap();
        let service = ProductionLaunchService::open_test_root(
            Planes::short_test_browser_config(),
            &home.0,
            DiscoveryRoots::new(None, None, None),
            Vec::new(),
        );
        match cut {
            RecoveryCut::BeforeIntent | RecoveryCut::IntentOnly => {
                let service = service.unwrap();
                assert!(service.pending_recovery().is_empty());
                assert_eq!(
                    service
                        .take_and_return_profile_custody(&facts, "second-owner")
                        .unwrap(),
                    directory,
                    "{cut:?}"
                );
                assert_ne!(fs::read(&registry).unwrap(), before, "{cut:?}");
                if matches!(cut, RecoveryCut::IntentOnly) {
                    let audit = open_journal(&home.0).read_attempt(1).unwrap();
                    assert!(audit.terminal_kind.is_some());
                    assert!(audit.attachment_slots.iter().any(|slot| {
                        serde_json::from_slice::<Value>(&slot.opaque_bytes)
                            .is_ok_and(|record| record["basis"] == "never_resumed_holder_gone")
                    }));
                }
            }
            RecoveryCut::PartialAttachment | RecoveryCut::CurrentHolder => {
                let service = service.unwrap();
                assert!(
                    service
                        .take_and_return_profile_custody(&facts, "second-owner")
                        .is_err(),
                    "{cut:?}"
                );
                assert_eq!(fs::read(&registry).unwrap(), before, "{cut:?}");
            }
            RecoveryCut::UnreadableJournal => {
                assert!(service.is_err());
                assert_eq!(fs::read(&registry).unwrap(), before, "{cut:?}");
            }
        }
    }
}
