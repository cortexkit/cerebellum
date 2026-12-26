//! `browser.fill_login` end to end: a real `route.bind` with a stamped scope,
//! the production plane and CDP driver, a scripted page behind the CDP pipe,
//! a scripted consent service, and a vault double that answers `secret.use`
//! in the vault's own shapes.
//!
//! The page double speaks CDP the way Chrome does for the commands the fill
//! sends, and records every command. Most snapshots are canned from the same
//! DOM the driver reads; the owner-document regression also runs the production
//! AX capture so the fill uses refs printed by a real outline snapshot.

#![cfg_attr(
    all(windows, not(windows_agent_browser_reviewed)),
    allow(
        dead_code,
        unused_imports,
        reason = "the login fixtures require the reviewed Windows agent browser"
    )
)]

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::support::computer::cingulate::{stamp, ScriptedCarrier};
use crate::support::permissions as permission_support;
use crate::support::HANG_GUARD;
use cerebellum::authorization::{ActionGrant, GrantStore, Severity};
use cerebellum::browser::fill::{
    LoginMaterialSource, SecretUseRequest, SourceFuture, REDACTED_PASSWORD,
};
use cerebellum::browser::navigation::{
    classify_flattened_document, BrowserScreenshotObservation, BrowserSnapshotObservation,
    CdpNavigationDriver,
};
use cerebellum::browser_launch::ExecutableIdentityCheckpoints;
use cerebellum::browser_launch_readiness::{CdpPipeIo, PipeRead};
use cerebellum::browser_session::{
    BrowserClickOutcome, BrowserClickPosition, BrowserInputEvent, BrowserSessionLauncher,
    CleanupStage, ClickDriveError, ClickNavigation, LaunchedBrowser, NavigationDriveError,
    OwnedBrowserProcess, ProcessControlFailure, SessionCleanup,
};
use cerebellum::cdp::{CdpFrameDecoder, CdpTransport};
use cerebellum::cingulate_client::ScriptedAnswer;
use cerebellum::classification::{ClassificationUnavailable, NonTypeClassificationRecord};
use cerebellum::coordinate::{TransformInputs, ViewportObservation};
use cerebellum::snapshot_store::{
    AxRecord, BackendNodeIdentity, CommittedDocument, RefRecord, SnapshotKind, SnapshotRef,
};
use cerebellum::{BrowserConfig, JournalPersistence, Planes};
use cerebellum_core::health::HealthState;
use serde_json::{json, Map, Value};
use subc_protocol::session::ModuleControlRequest;
use subc_protocol::{
    BindIdentity, Flags, Frame, FrameType, Priority, RouteTarget, PROTOCOL_VERSION,
};
use tokio::sync::mpsc;

#[cfg(any(not(windows), windows_agent_browser_reviewed))]
mod formless;
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
mod sign_in_press;
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
mod vault_asks;
#[cfg(not(windows))] // Needs Windows fill_login.
mod vault_features;

/// The planted secret every leak check scans for.
const PASSWORD: &str = "hunter2-PLANTED-fill-pw";
const USERNAME: &str = "agent-user@login.example";
const TOTP: &str = "424242";
const SECRET: &str = "work-login";
const SITE: &str = "https://login.example";
const FRAME_SITE: &str = "https://auth.other.example";

const CHANNEL: u16 = 9;
const EPOCH: u32 = 3;
const AGENT: &str = "test-project";
const CONVERSATION: &str = "test-session";
const TARGET: &str = "target-own";
const SESSION: &str = "session-own";
const MAIN: &str = "main";
const LOGIN_FRAME: &str = "frame-login";

const FORM: u64 = 10;
const USERNAME_NODE: u64 = 11;
const PASSWORD_NODE: u64 = 12;
const OTP_NODE: u64 = 13;

/// A valid one-pixel PNG, the smallest image a screenshot reply admits.
const ONE_BY_ONE_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

fn config() -> BrowserConfig {
    BrowserConfig {
        executable_path: None,
        expected_identity: None,
        launch_handshake_deadline_ms: 100,
        termination_grace_period_ms: 100,
        browser_idle_timeout_ms: 30_000,
        browser_exit_observation_deadline_ms: 100,
        // CDP captures share this bound; these tests check privacy, not latency.
        navigation_settle_deadline_ms: HANG_GUARD.as_millis() as u64,
    }
}

// ---------------------------------------------------------------------------
// The page behind the CDP pipe
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Place {
    Main,
    Frame,
}

/// The embedded frame, when the page has one.
#[derive(Clone)]
struct FrameSpec {
    url: String,
    /// `None` leaves `securityOrigin` out of the frame tree, as Chrome does
    /// for a srcdoc frame.
    security_origin: Option<String>,
}

struct Page {
    main_url: String,
    main_opaque: bool,
    adopted_owner: bool,
    mutate_before_set: bool,
    fail_after_password: bool,
    resolve_fails: bool,
    snapshot_delay: Duration,
    cdp_pause_once: Option<(&'static str, Duration)>,
    real_dom_capture: bool,
    real_ax_capture: bool,
    frame_generation: u64,
    /// Bumped by every cross-document navigation.
    document: u64,
    frame: Option<FrameSpec>,
    /// Where the username and password form is.
    form_in: Place,
    /// Where the password input is, when it isn't beside the username.
    password_in: Option<Place>,
    /// Where the one-time-code input is.
    otp_in: Place,
    password_type: String,
    username_attributes: Vec<String>,
    dom_override: Option<Map<String, Value>>,
    /// What page script turns the document into once a field was filled.
    dom_after_first_insert: Option<Map<String, Value>>,
    /// For each check or insertion: the field, the other login field sent with
    /// it, and whether the call asks for the rules of a page without a form.
    pair_arguments: Vec<(u64, Option<u64>, bool)>,
    values: HashMap<u64, String>,
    focused: Option<u64>,
    /// Text a page script copied into the document.
    copied_text: Option<String>,
    /// Every CDP method sent, in order.
    commands: Vec<String>,
    /// The node each `Input.insertText` landed in.
    inserted: Vec<u64>,
    /// Commit another document right after the first insertion, keeping the
    /// form's nodes so a clear of them can be observed.
    navigate_after_first_insert: bool,
    /// The form is gone from the document.
    form_removed: bool,
    /// The next click or typed text makes the page go back to the filled one.
    input_goes_back: bool,
    /// Text can be typed without the geometry that this page doesn't have.
    typing_works: bool,
    form_attributes: Vec<String>,
    /// Elements beside the login fields. Those with a name get a ref.
    more: Vec<Element>,
    /// Clicks go through the production driver, on elements that all lie at the
    /// same place.
    real_clicks: bool,
    /// How often the mouse button went down, and on which element.
    pressed: Vec<u64>,
    /// The history entries of the tab, when the page changed them.
    history: Option<Vec<i64>>,
}

#[derive(Clone)]
struct Element {
    id: u64,
    parent: u64,
    tag: &'static str,
    name: &'static str,
    attributes: Vec<String>,
}

impl Default for Page {
    fn default() -> Self {
        Self {
            main_url: format!("{SITE}/signin"),
            main_opaque: false,
            adopted_owner: false,
            mutate_before_set: false,
            fail_after_password: false,
            resolve_fails: false,
            snapshot_delay: Duration::ZERO,
            cdp_pause_once: None,
            real_dom_capture: false,
            real_ax_capture: false,
            frame_generation: 1,
            document: 1,
            frame: None,
            form_in: Place::Main,
            password_in: None,
            otp_in: Place::Main,
            password_type: "password".into(),
            username_attributes: ["type", "email", "autocomplete", "username"]
                .map(str::to_owned)
                .to_vec(),
            dom_override: None,
            dom_after_first_insert: None,
            pair_arguments: Vec::new(),
            values: HashMap::new(),
            focused: None,
            copied_text: None,
            commands: Vec::new(),
            inserted: Vec::new(),
            navigate_after_first_insert: false,
            form_removed: false,
            input_goes_back: false,
            typing_works: false,
            form_attributes: Vec::new(),
            more: Vec::new(),
            real_clicks: false,
            pressed: Vec::new(),
            history: None,
        }
    }
}

#[derive(Clone)]
struct Shared(Arc<Mutex<Page>>);

impl Shared {
    fn new(page: Page) -> Self {
        Self(Arc::new(Mutex::new(page)))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Page> {
        self.0.lock().unwrap()
    }

    /// The page leaves for another document, taking the form with it.
    fn navigate_away(&self) {
        let mut page = self.lock();
        page.document += 1;
        page.main_url = format!("{SITE}/home");
        page.form_removed = true;
        page.values.clear();
        page.copied_text = None;
    }

    /// Chrome brings the first page back as it was left, with what its fields held.
    fn go_back_to_filled_page(&self) {
        let mut page = self.lock();
        page.document = 1;
        page.main_url = format!("{SITE}/signin");
        page.form_removed = false;
        // The page had shown the password in plain text before.
        page.password_type = "text".into();
        page.values.insert(USERNAME_NODE, USERNAME.into());
        page.values.insert(PASSWORD_NODE, PASSWORD.into());
    }

    /// The tab goes on to another page of the site, which has a form as well.
    fn go_to_another_form(&self) {
        let mut page = self.lock();
        page.document += 1;
        page.main_url = format!("{SITE}/next");
        page.values.clear();
        page.input_goes_back = true;
    }

    /// What Chrome reports after input: the page went back, or nothing happened.
    fn after_input(&self) -> BrowserClickOutcome {
        let navigation = if std::mem::take(&mut self.lock().input_goes_back) {
            self.go_back_to_filled_page();
            let mut tracker = cerebellum::browser::Tracker::default();
            let url = format!("{SITE}/signin?name={USERNAME}&password={PASSWORD}");
            tracker.main_frame_navigated(Some(MAIN.into()), url);
            tracker.load(std::time::Instant::now());
            ClickNavigation::MainFrame(Box::new(tracker))
        } else {
            ClickNavigation::NoneObserved { window_ms: 1 }
        };
        let position = BrowserClickPosition {
            x_css: 0.0,
            y_css: 0.0,
        };
        BrowserClickOutcome::Clicked {
            position,
            navigation,
        }
    }

    fn value(&self, node: u64) -> String {
        self.lock().values.get(&node).cloned().unwrap_or_default()
    }

    fn insertions(&self) -> usize {
        self.lock().inserted.len()
    }
}

impl Page {
    fn ax_nodes(&self) -> Vec<Value> {
        vec![
            json!({"nodeId":"root","ignored":false,"role":{"value":"RootWebArea"},"name":{"value":"Login"},"backendDOMNodeId":1,"frameId":MAIN,"childIds":["main"]}),
            json!({"nodeId":"main","ignored":false,"role":{"value":"main"},"name":{"value":""},"backendDOMNodeId":2,"childIds":["form"]}),
            json!({"nodeId":"form","ignored":false,"role":{"value":"form"},"name":{"value":"Sign in"},"backendDOMNodeId":FORM,"childIds":["username","password"]}),
            json!({"nodeId":"username","ignored":false,"role":{"value":"textbox"},"name":{"value":"Email"},"backendDOMNodeId":USERNAME_NODE,"childIds":[]}),
            json!({"nodeId":"password","ignored":false,"role":{"value":"textbox"},"name":{"value":"Password"},"backendDOMNodeId":PASSWORD_NODE,"childIds":[]}),
        ]
    }

    fn dom(&self) -> Map<String, Value> {
        if let Some(dom) = &self.dom_override {
            return dom.clone();
        }
        let mut nodes = vec![
            json!({"nodeId":1,"backendNodeId":1,"nodeType":9,"localName":"","nodeName":"#document"}),
        ];
        if !self.form_removed {
            nodes.push(json!({"nodeId":FORM,"backendNodeId":FORM,"parentId":1,"nodeType":1,"localName":"form","nodeName":"FORM","attributes":self.form_attributes}));
            nodes.push(json!({"nodeId":USERNAME_NODE,"backendNodeId":USERNAME_NODE,"parentId":FORM,"nodeType":1,"localName":"input","nodeName":"INPUT","attributes":self.username_attributes}));
            nodes.push(json!({"nodeId":PASSWORD_NODE,"backendNodeId":PASSWORD_NODE,"parentId":FORM,"nodeType":1,"localName":"input","nodeName":"INPUT","attributes":["type",self.password_type]}));
            nodes.push(json!({"nodeId":OTP_NODE,"backendNodeId":OTP_NODE,"parentId":1,"nodeType":1,"localName":"input","nodeName":"INPUT","attributes":["type","text","autocomplete","one-time-code"]}));
            nodes.extend(self.more.iter().map(|element| {
                json!({"nodeId":element.id,"backendNodeId":element.id,"parentId":element.parent,"nodeType":1,
                    "localName":element.tag,"nodeName":element.tag.to_uppercase(),"attributes":element.attributes})
            }));
        }
        json!({ "nodes": nodes }).as_object().unwrap().clone()
    }

    fn frame_tree(&self) -> Value {
        let origin = cerebellum::classification::canonical_origin_from_url(&self.main_url)
            .unwrap_or_else(|| "null".into());
        let mut root = json!({"frame":{
            "id": MAIN,
            "loaderId": format!("loader-{}", self.document),
            "url": self.main_url,
            "securityOrigin": if self.main_opaque { "null" } else { origin.as_str() },
            "mimeType": "text/html",
        }});
        if let Some(frame) = &self.frame {
            let mut child = json!({
                "id": LOGIN_FRAME,
                "parentId": MAIN,
                "loaderId": format!("frame-loader-{}", self.frame_generation),
                "url": frame.url,
                "mimeType": "text/html",
            });
            if let Some(origin) = &frame.security_origin {
                child["securityOrigin"] = json!(origin);
            }
            root["childFrames"] = json!([{"frame": child}]);
        }
        json!({ "frameTree": root })
    }

    fn history(&self) -> Value {
        if let Some(entries) = &self.history {
            let entries = entries
                .iter()
                .map(|id| json!({"id":id,"url":self.main_url,"userTypedURL":self.main_url,"title":"","transitionType":"link"}))
                .collect::<Vec<_>>();
            return json!({"currentIndex":0,"entries":entries});
        }
        json!({"currentIndex":0,"entries":[{"id":self.document as i64,"url":self.main_url,"userTypedURL":self.main_url,"title":"","transitionType":"link"}]})
    }

    fn object_node(params: &Value) -> Option<u64> {
        params["objectId"]
            .as_str()?
            .strip_prefix("node-")?
            .parse()
            .ok()
    }

    /// Answer one CDP command: `Ok` result or `Err` error message.
    fn answer(&mut self, method: &str, params: &Value) -> Result<Value, &'static str> {
        self.commands.push(method.to_string());
        let field = |node: u64| matches!(node, USERNAME_NODE | PASSWORD_NODE | OTP_NODE);
        Ok(match method {
            "Target.createTarget" => json!({"targetId": TARGET}),
            "Target.attachToTarget" => json!({"sessionId": SESSION}),
            "Page.getNavigationHistory" => self.history(),
            "Page.getFrameTree" => self.frame_tree(),
            "DOM.getFlattenedDocument" => Value::Object(self.dom()),
            "DOM.getContentQuads" => {
                self.focused = params["backendNodeId"].as_u64();
                json!({"quads":[[10,20,34,20,34,52,10,52]]})
            }
            "Page.getLayoutMetrics" => {
                let viewport = json!({"offsetX":0,"offsetY":0,"pageX":0,"pageY":0,
                    "clientWidth":1280,"clientHeight":713,"scale":1,"zoom":1});
                json!({"visualViewport":viewport,"cssVisualViewport":viewport})
            }
            "DOM.getNodeForLocation" => {
                json!({"backendNodeId":self.focused.ok_or("nothing there")?,"frameId":MAIN})
            }
            "Input.dispatchMouseEvent" => {
                if params["type"] == "mousePressed" {
                    self.pressed.push(self.focused.ok_or("nothing there")?);
                }
                json!({})
            }
            "DOM.focus" => {
                self.focused = params["backendNodeId"].as_u64();
                json!({})
            }
            "Page.createIsolatedWorld" => json!({"executionContextId": 1}),
            "DOM.describeNode" => {
                let in_frame = self.form_in == Place::Frame;
                // Chrome describes a Document without frameId; that optional
                // DOM.Node property identifies frame-owner elements instead.
                json!({"node":{"nodeType":9,"backendNodeId":1,
                    "documentURL":if in_frame {&self.frame.as_ref().unwrap().url} else {&self.main_url}}})
            }
            "Accessibility.getRootAXNode" => {
                json!({"node":self.ax_nodes()[0]})
            }
            "Accessibility.getFullAXTree" => json!({"nodes":self.ax_nodes()}),
            "Accessibility.getChildAXNodes" => {
                let nodes = self.ax_nodes();
                let parent = nodes
                    .iter()
                    .find(|node| node["nodeId"] == params["id"])
                    .unwrap();
                json!({"nodes":nodes.iter().filter(|node| parent["childIds"].as_array().unwrap().contains(&node["nodeId"])).collect::<Vec<_>>()})
            }
            "DOM.getDocument" => json!({"root":{"nodeId":1}}),
            "DOM.pushNodesByBackendIdsToFrontend" => json!({"nodeIds":[1]}),
            "DOM.querySelector" => json!({"nodeId":1}),
            "DOM.getOuterHTML" => {
                json!({"outerHTML":"<body><input type=button value=IDENTITY-MASK-CANARY></body>"})
            }
            "DOM.resolveNode" => {
                if self.resolve_fails {
                    return Err("transport unavailable");
                }
                let node = params["backendNodeId"]
                    .as_u64()
                    .or_else(|| params["nodeId"].as_u64())
                    .unwrap_or_default();
                if self.form_removed && field(node) {
                    return Err("No node with given id found");
                }
                json!({"object": {"objectId": format!("node-{node}")}})
            }
            "Runtime.callFunctionOn" => {
                let node = Self::object_node(params).ok_or("Cannot find context")?;
                let function = params["functionDeclaration"].as_str().unwrap_or_default();
                if function == "function() { return this.ownerDocument; }" {
                    return Ok(json!({"result":{"objectId":"document-owner"}}));
                }
                if function == "function() { return this.ownerDocument === document; }" {
                    // Adoption can keep the backend id and HTTPS origin while
                    // moving the node into another same-session document.
                    return Ok(json!({"result":{"value":!self.adopted_owner}}));
                }
                let value = if function.contains("protectedNodes") {
                    assert!(params["arguments"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|arg| arg["objectId"] == format!("node-{USERNAME_NODE}")));
                    json!("<body><input type=button></body>")
                } else if function.contains("Object.getOwnPropertyDescriptor") {
                    assert!(function.contains("this.ownerDocument !== doc"));
                    assert!(function.contains("this.isConnected"));
                    assert!(function.contains("this.type !== expectedType"));
                    assert!(function.contains("JSON.stringify(tokens)"));
                    assert!(function.contains("dispatchEvent(new win.Event('input'"));
                    assert!(function.contains("dispatchEvent(new win.Event('change'"));
                    self.pair_arguments.push((
                        node,
                        Self::object_node(&params["arguments"][6]),
                        params["arguments"][8]["value"].as_bool().unwrap(),
                    ));
                    if self.mutate_before_set {
                        return Ok(json!({"result":{"value":false}}));
                    }
                    if params["arguments"][7]["value"] == true {
                        assert!(
                            params["arguments"][4]["value"].is_null(),
                            "precheck sent a value"
                        );
                        return Ok(json!({"result":{"value":true}}));
                    }
                    let text = params["arguments"][4]["value"].as_str().unwrap().to_owned();
                    self.values.insert(node, text);
                    self.inserted.push(node);
                    if let Some(dom) = self.dom_after_first_insert.take() {
                        self.dom_override = Some(dom);
                    }
                    if self.navigate_after_first_insert && self.inserted.len() == 1 {
                        self.document += 1;
                    }
                    if self.fail_after_password && node == PASSWORD_NODE {
                        return Err("timeout after setting password");
                    }
                    json!(true)
                } else if function.contains("this.select()") {
                    self.focused = Some(node);
                    json!(true)
                } else if function.contains("this.value.length : -1") {
                    json!(self
                        .values
                        .get(&node)
                        .map_or(0, |value| value.encode_utf16().count()))
                } else if function.contains("this.value = ''") {
                    if self.fail_after_password {
                        return Err("cleanup unavailable");
                    }
                    self.values.insert(node, String::new());
                    json!(true)
                } else if function.contains("isConnected") {
                    json!(
                        !self.form_removed
                            && self
                                .values
                                .get(&node)
                                .is_some_and(|value| !value.is_empty())
                    )
                } else {
                    json!(true)
                };
                json!({"result": {"type": "boolean", "value": value}})
            }
            "Input.insertText" => {
                let node = self.focused.ok_or("no focused element")?;
                let text = params["text"].as_str().unwrap_or_default().to_string();
                self.values.insert(node, text);
                self.inserted.push(node);
                if self.navigate_after_first_insert && self.inserted.len() == 1 {
                    self.document += 1;
                }
                json!({})
            }
            _ => json!({}),
        })
    }
}

struct Pipe {
    page: Shared,
    reads: VecDeque<Vec<u8>>,
}

impl CdpPipeIo for Pipe {
    fn write_frame(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let command: Value = serde_json::from_slice(&bytes[..bytes.len() - 1]).unwrap();
        let method = command["method"].as_str().unwrap().to_string();
        let pause = {
            let mut page = self.page.lock();
            if page.cdp_pause_once.is_some_and(|(held, _)| held == method) {
                page.cdp_pause_once.take().map(|(_, pause)| pause)
            } else {
                None
            }
        };
        if let Some(pause) = pause {
            std::thread::sleep(pause);
        }
        let answered = self.page.lock().answer(&method, &command["params"]);
        let mut reply = json!({"id": command["id"]});
        if let Some(session) = command.get("sessionId") {
            reply["sessionId"] = session.clone();
        }
        match answered {
            Ok(result) => reply["result"] = result,
            Err(message) => reply["error"] = json!({"code": -32000, "message": message}),
        }
        let mut bytes = serde_json::to_vec(&reply).unwrap();
        bytes.push(0);
        self.reads.push_back(bytes);
        Ok(())
    }

    fn read(&mut self, destination: &mut [u8]) -> std::io::Result<PipeRead> {
        let Some(bytes) = self.reads.pop_front() else {
            return Ok(PipeRead::WouldBlock);
        };
        destination[..bytes.len()].copy_from_slice(&bytes);
        Ok(PipeRead::Bytes(bytes.len()))
    }
}

// ---------------------------------------------------------------------------
// The browser process: the production CDP driver over the page double
// ---------------------------------------------------------------------------

struct Process {
    driver: CdpNavigationDriver<Pipe>,
    page: Shared,
}

impl Process {
    fn field(&self, place: Place) -> (&'static str, bool) {
        match place {
            Place::Main => (MAIN, false),
            Place::Frame => (LOGIN_FRAME, true),
        }
    }
}

impl OwnedBrowserProcess for Process {
    fn navigate(
        &mut self,
        _: &str,
        url: &str,
        _: cerebellum::browser_session::NavigationWait,
        _: u64,
        tracker: &mut cerebellum::browser::Tracker,
    ) -> Result<(), NavigationDriveError> {
        if url.contains('#') {
            self.page.lock().main_url = url.into();
            tracker.main_frame_navigated_within_document(url.into());
        } else {
            self.page.navigate_away();
            self.page.lock().main_url = url.into();
            tracker.main_frame_navigated(Some(MAIN.into()), url.into());
        }
        tracker.load(std::time::Instant::now());
        Ok(())
    }

    fn committed_document(
        &mut self,
        context_key: &str,
        deadline_ms: u64,
    ) -> Result<CommittedDocument, NavigationDriveError> {
        self.driver.committed_document(context_key, deadline_ms)
    }

    fn main_frame_url(
        &mut self,
        context_key: &str,
        deadline_ms: u64,
    ) -> Result<String, NavigationDriveError> {
        self.driver.main_frame_url(context_key, deadline_ms)
    }

    fn present(&mut self, _: &str, _: u64) -> Result<(), NavigationDriveError> {
        Ok(())
    }

    fn cookie_names_for_origin(
        &mut self,
        _: &str,
        _: &str,
        _: u64,
    ) -> Result<std::collections::BTreeSet<String>, NavigationDriveError> {
        Ok(Default::default())
    }

    fn frame_documents(
        &mut self,
        context: &str,
        deadline_ms: u64,
    ) -> Result<Vec<cerebellum::snapshot_store::FrameDocument>, NavigationDriveError> {
        self.driver.frame_documents(context, deadline_ms)
    }

    fn set_read_frames(
        &mut self,
        frames: Vec<cerebellum::snapshot_store::FrameDocument>,
    ) -> Result<(), NavigationDriveError> {
        self.driver.set_read_frames(frames);
        Ok(())
    }

    fn prepare_frame(
        &mut self,
        context: &str,
        expected: &cerebellum::snapshot_store::FrameDocument,
        deadline_ms: u64,
    ) -> Result<bool, NavigationDriveError> {
        self.driver.prepare_frame(context, expected, deadline_ms)
    }

    /// Canned from the page's own DOM: one ref per login field, with the
    /// classification the driver will compute again before filling, and the
    /// value each field holds now.
    fn snapshot_classified(
        &mut self,
        context_key: &str,
        mode: SnapshotKind,
        document_epoch: u64,
        current_origin: &str,
        deadline_ms: u64,
    ) -> Result<BrowserSnapshotObservation, NavigationDriveError> {
        if self.page.lock().real_ax_capture {
            return self.driver.snapshot_classified(
                context_key,
                mode,
                document_epoch,
                current_origin,
                deadline_ms,
            );
        }
        let frames = self.driver.frame_documents(context_key, deadline_ms)?;
        let page = self.page.lock();
        let dom = page.dom();
        let mut observation = BrowserSnapshotObservation {
            documents: None,
            records: vec![],
            dom_text: Some(String::new()),
            refs: vec![],
            ax_truncated: false,
            refs_truncated: false,
            facts: Default::default(),
        };
        if !page.form_removed {
            for (node, name, place) in [
                (USERNAME_NODE, "Email", page.form_in),
                (
                    PASSWORD_NODE,
                    "Password",
                    page.password_in.unwrap_or(page.form_in),
                ),
                (OTP_NODE, "One-time code", page.otp_in),
            ] {
                let (frame_id, in_frame) = self.field(place);
                let identity = BackendNodeIdentity::new(TARGET, frame_id, node).unwrap();
                let frame = frames
                    .iter()
                    .find(|frame| in_frame && frame.frame_id == LOGIN_FRAME);
                let origin = frame.map_or(current_origin, |frame| &frame.origin);
                let classification =
                    classify_flattened_document(&dom, &identity, document_epoch, origin)
                        .or_else(|_| {
                            // An opaque frame has no origin to classify for.
                            classify_flattened_document(
                                &dom,
                                &identity,
                                document_epoch,
                                current_origin,
                            )
                        })
                        .expect("the login field classifies");
                let reference = format!("e{node}");
                let value = page
                    .values
                    .get(&node)
                    .cloned()
                    .filter(|value| !value.is_empty());
                observation.records.push(AxRecord {
                    depth: 0,
                    role: "textbox".into(),
                    name: name.into(),
                    value: value.clone(),
                    reference: Some(reference.clone()),
                });
                // What the DOM says about the field now: a password input is
                // a credential field, the same input toggled to text is not.
                observation
                    .facts
                    .entry(reference.clone())
                    .or_default()
                    .credential = Some(node == PASSWORD_NODE && page.password_type == "password");
                observation.dom_text.as_mut().unwrap().push_str(&format!(
                    "<label>{name}<input value=\"{}\"></label>",
                    value.unwrap_or_default()
                ));
                observation.refs.push(RefRecord {
                    frame_document: in_frame
                        .then(|| frames.iter().find(|f| f.frame_id == LOGIN_FRAME).cloned())
                        .flatten(),
                    captured: SnapshotRef::new(&reference, "textbox", name, 0).unwrap(),
                    frame_path: vec![frame_id.into()],
                    backend_identity: Some(identity),
                    raw_role: Some("textbox".into()),
                    raw_name: Some(name.into()),
                    classification: Ok(Box::new(classification)),
                });
            }
            for element in page.more.iter().filter(|element| !element.name.is_empty()) {
                let (frame_id, in_frame) = self.field(page.form_in);
                let identity = BackendNodeIdentity::new(TARGET, frame_id, element.id).unwrap();
                let reference = format!("e{}", element.id);
                let role = if element.tag == "input" {
                    "textbox"
                } else {
                    element.tag
                };
                observation.records.push(AxRecord {
                    depth: 0,
                    role: role.into(),
                    name: element.name.into(),
                    value: None,
                    reference: Some(reference.clone()),
                });
                let frame = in_frame
                    .then(|| frames.iter().find(|f| f.frame_id == LOGIN_FRAME).cloned())
                    .flatten();
                observation.refs.push(RefRecord {
                    captured: SnapshotRef::new(&reference, role, element.name, 0).unwrap(),
                    frame_path: vec![frame_id.into()],
                    // A frame's elements are classified for the frame's own site.
                    classification: classify_flattened_document(
                        &dom,
                        &identity,
                        document_epoch,
                        frame.as_ref().map_or(current_origin, |frame| &frame.origin),
                    )
                    .map(Box::new),
                    backend_identity: Some(identity),
                    raw_role: Some(role.into()),
                    raw_name: Some(element.name.into()),
                    frame_document: frame,
                });
            }
        }
        if let Some(copied) = &page.copied_text {
            observation.records.push(AxRecord {
                depth: 0,
                role: "StaticText".into(),
                name: copied.clone(),
                value: None,
                reference: None,
            });
            observation
                .dom_text
                .as_mut()
                .unwrap()
                .push_str(&format!("<p>{copied}</p>"));
        }
        Ok(observation)
    }

    fn snapshot_protected(
        &mut self,
        context: &str,
        mode: SnapshotKind,
        reference: Option<&RefRecord>,
        epoch: u64,
        origin: &str,
        filled: &[BackendNodeIdentity],
        deadline_ms: u64,
    ) -> Result<BrowserSnapshotObservation, NavigationDriveError> {
        let (delay, real_dom) = {
            let page = self.page.lock();
            (page.snapshot_delay, page.real_dom_capture)
        };
        std::thread::sleep(delay);
        if real_dom && mode == SnapshotKind::DomFull {
            return self.driver.snapshot_protected(
                context,
                mode,
                reference,
                epoch,
                origin,
                filled,
                deadline_ms,
            );
        }
        self.snapshot_classified(context, mode, epoch, origin, deadline_ms)
    }

    fn screenshot(
        &mut self,
        _: &str,
        document_epoch: u64,
        _: u64,
        _: bool,
        _: usize,
    ) -> Result<BrowserScreenshotObservation, NavigationDriveError> {
        let viewport = ViewportObservation::new(
            document_epoch,
            TransformInputs::from_values(0.0, 0.0, 1.0, 1.0, 1.0, 1.0),
        );
        Ok(BrowserScreenshotObservation {
            image_b64: ONE_BY_ONE_PNG_B64.into(),
            before: viewport,
            after: viewport,
            invalidation_observed: false,
        })
    }

    fn type_classified(
        &mut self,
        context_key: &str,
        target: &cerebellum::browser_type::TypeDispatch,
        text: &str,
        clear_first: bool,
        deadline_ms: u64,
    ) -> Result<cerebellum::browser_type::BrowserTypeResult, NavigationDriveError> {
        if self.page.lock().typing_works {
            self.page.after_input();
            return Ok(cerebellum::browser_type::BrowserTypeResult::Ok);
        }
        self.driver
            .type_classified(context_key, target, text, clear_first, deadline_ms)
    }

    fn click_classified(
        &mut self,
        context_key: &str,
        identity: &BackendNodeIdentity,
        document_epoch: u64,
        current_origin: &str,
        expected: Option<&NonTypeClassificationRecord>,
        deadline_ms: u64,
        input_dispatched: &mut dyn FnMut(BrowserInputEvent),
    ) -> Result<BrowserClickOutcome, ClickDriveError> {
        if self.page.lock().real_clicks {
            return self.driver.click_classified(
                context_key,
                identity,
                document_epoch,
                current_origin,
                expected,
                deadline_ms,
                input_dispatched,
            );
        }
        self.page.lock().pressed.push(identity.backend_node_id);
        Ok(self.page.after_input())
    }

    fn classify_point(
        &mut self,
        _: &str,
        _: BrowserClickPosition,
        document_epoch: u64,
        document_url: &str,
        _: u64,
    ) -> Result<Result<NonTypeClassificationRecord, ClassificationUnavailable>, NavigationDriveError>
    {
        let identity = BackendNodeIdentity::new(TARGET, MAIN, USERNAME_NODE).unwrap();
        let dom = self.page.lock().dom();
        let origin = cerebellum::classification::canonical_origin_from_url(document_url).unwrap();
        Ok(classify_flattened_document(
            &dom,
            &identity,
            document_epoch,
            &origin,
        ))
    }

    fn click_point_classified(
        &mut self,
        _: &str,
        _: BrowserClickPosition,
        _: u64,
        _: &str,
        _: &NonTypeClassificationRecord,
        _: u64,
        _: &mut dyn FnMut(BrowserInputEvent),
    ) -> Result<BrowserClickOutcome, ClickDriveError> {
        Ok(self.page.after_input())
    }

    fn check_fill_login(
        &mut self,
        context: &str,
        dispatch: &cerebellum::browser::fill::FillDispatch,
        deadline_ms: u64,
    ) -> Result<Option<&'static str>, NavigationDriveError> {
        self.driver.check_fill_login(context, dispatch, deadline_ms)
    }

    fn fill_login(
        &mut self,
        context_key: &str,
        dispatch: &cerebellum::browser::fill::FillDispatch,
        deadline_ms: u64,
    ) -> Result<cerebellum::browser::fill::FillOutcome, NavigationDriveError> {
        self.driver.fill_login(context_key, dispatch, deadline_ms)
    }

    fn clear_filled(
        &mut self,
        context_key: &str,
        fields: &[cerebellum::browser::fill::FilledField],
        deadline_ms: u64,
    ) -> Result<(), NavigationDriveError> {
        self.driver.clear_filled(context_key, fields, deadline_ms)
    }

    fn filled_fields_state(
        &mut self,
        context_key: &str,
        fields: &[cerebellum::browser::fill::FilledField],
        deadline_ms: u64,
    ) -> Result<cerebellum::browser::fill::FilledFieldsState, NavigationDriveError> {
        self.driver
            .filled_fields_state(context_key, fields, deadline_ms)
    }

    fn generation_matches(&self) -> bool {
        true
    }

    fn request_graceful_termination(&mut self) -> Result<(), ProcessControlFailure> {
        Ok(())
    }

    fn wait_for_exit(&mut self, _: Duration) -> Result<bool, ProcessControlFailure> {
        Ok(true)
    }

    fn force_terminate(&mut self) -> Result<(), ProcessControlFailure> {
        Ok(())
    }

    fn wait_until_reaped(&mut self) -> Result<(), ProcessControlFailure> {
        Ok(())
    }
}

struct Cleanup;

impl SessionCleanup for Cleanup {
    fn after_reap(
        &mut self,
    ) -> Result<cerebellum::browser_session::SessionCleanupOutcome, CleanupStage> {
        Ok(cerebellum::browser_session::SessionCleanupOutcome::Complete)
    }
}

struct Launcher(Shared);

impl BrowserSessionLauncher for Launcher {
    fn launch(
        &self,
        _: &cerebellum_core::identity::AcceptedBindFacts,
        _: &str,
    ) -> Result<LaunchedBrowser, Value> {
        Ok(LaunchedBrowser {
            process: Box::new(Process {
                driver: CdpNavigationDriver::new(
                    Pipe {
                        page: self.0.clone(),
                        reads: VecDeque::new(),
                    },
                    CdpTransport::new(),
                    CdpFrameDecoder::default(),
                ),
                page: self.0.clone(),
            }),
            cleanup: Box::new(Cleanup),
            executable_identity_checkpoints: ExecutableIdentityCheckpoints::AfterExecOnly,
        })
    }
}

// ---------------------------------------------------------------------------
// The vault double
// ---------------------------------------------------------------------------

/// Answers `secret.use` as a vault that gives no `reason` does: a closed
/// request `{name, coverage?, stamp, target: {origin}}`; `released`,
/// `approval_required`, or one `{error}` for unknown, ungranted and
/// wrong-origin requests alike.
struct VaultState {
    username: String,
    password: String,
    /// What the vault says under `sign_in` when it releases the login.
    sign_in: Option<Value>,
    saved_origin: String,
    totp: bool,
    needs_approval: bool,
    approved: bool,
    /// Treat the person as approving every card: once the vault has asked,
    /// it releases on the next request, as it does after reading the
    /// person's signed answer.
    approves_when_asked: bool,
    /// Every request's params, as received.
    requests: Vec<Value>,
    /// Run during each request, to move the page while the vault is asked.
    during_request: Option<Box<dyn FnMut() + Send>>,
}

impl Default for VaultState {
    fn default() -> Self {
        Self {
            username: USERNAME.into(),
            password: PASSWORD.into(),
            sign_in: None,
            saved_origin: SITE.into(),
            totp: false,
            needs_approval: false,
            approved: false,
            approves_when_asked: false,
            requests: Vec::new(),
            during_request: None,
        }
    }
}

#[derive(Clone)]
struct Vault(Arc<Mutex<VaultState>>);

impl Vault {
    fn requests(&self) -> Vec<Value> {
        self.0.lock().unwrap().requests.clone()
    }
}

impl LoginMaterialSource for Vault {
    fn secret_use(&self, request: &SecretUseRequest) -> SourceFuture<'_> {
        let params = request.params();
        let mut state = self.0.lock().unwrap();
        state.requests.push(params.clone());
        if let Some(during) = state.during_request.as_mut() {
            during();
        }
        let closed = params.as_object().is_some_and(|object| {
            object
                .keys()
                .all(|key| matches!(key.as_str(), "name" | "coverage" | "stamp" | "target"))
        }) && params["target"]
            .as_object()
            .is_some_and(|target| target.len() == 1);
        let reply = if !closed
            || params["name"] != SECRET
            || params["target"]["origin"] != json!(state.saved_origin)
        {
            json!({"error": {"code": "secret_unavailable", "class": "refused"}})
        } else if state.needs_approval && !state.approved {
            state.approved = state.approves_when_asked;
            json!({
                "status": "approval_required",
                "request_id": "req_vault_1",
                "statement_b64url": "eyJsb2dpbiI6IndvcmstbG9naW4ifQ",
                "expires_at_ms": 4_102_444_800_000u64,
            })
        } else {
            let mut released = json!({
                "status": "released",
                "kind": "site_login",
                "username": state.username,
                "password": state.password,
            });
            if let Some(sign_in) = &state.sign_in {
                released["sign_in"] = sign_in.clone();
            }
            if state.totp {
                released["totp"] = json!(TOTP);
            }
            released
        };
        Box::pin(async move {
            Ok(cerebellum::browser::fill::SecretUseAnswer::from_wire(
                zeroize::Zeroizing::new(serde_json::to_vec(&json!({"result": reply})).unwrap()),
            ))
        })
    }
}

// ---------------------------------------------------------------------------
// The fixture
// ---------------------------------------------------------------------------

struct Fixture {
    planes: Planes,
    signed_in: Arc<cerebellum::browser_signed_in::SignedInDomains>,
    page: Shared,
    vault: Vault,
    next_corr: Mutex<u64>,
}

fn fixture(page: Page, vault: VaultState) -> impl std::future::Future<Output = Fixture> {
    fixture_with_window(page, vault, Duration::from_secs(600))
}

async fn fixture_with_window(page: Page, vault: VaultState, window: Duration) -> Fixture {
    fixture_with_source(page, vault, window, None).await
}

async fn fixture_with_source(
    page: Page,
    vault: VaultState,
    window: Duration,
    source: Option<Arc<dyn LoginMaterialSource>>,
) -> Fixture {
    fixture_with_evidence(page, vault, window, source, Arc::default()).await
}

async fn fixture_with_evidence(
    page: Page,
    vault: VaultState,
    window: Duration,
    source: Option<Arc<dyn LoginMaterialSource>>,
    signed_in: Arc<cerebellum::browser_signed_in::SignedInDomains>,
) -> Fixture {
    let grants = GrantStore::new([ActionGrant::new(
        "read",
        1,
        CONVERSATION,
        Severity::new(4, false, false),
        [SITE, "http://login.example", FRAME_SITE],
    )]);
    fixture_with_grants(page, vault, window, source, signed_in, grants).await
}

async fn fixture_with_grants(
    page: Page,
    vault: VaultState,
    window: Duration,
    source: Option<Arc<dyn LoginMaterialSource>>,
    signed_in: Arc<cerebellum::browser_signed_in::SignedInDomains>,
    grants: GrantStore,
) -> Fixture {
    let page = Shared::new(page);
    let vault = Vault(Arc::new(Mutex::new(vault)));
    let mut planes = permission_support::attach(
        Planes::with_browser_state(
            Arc::new(HealthState::new()),
            Some(config()),
            JournalPersistence::Isolated,
            None,
            Some(signed_in.clone()),
        ),
        Arc::new(cerebellum::agent_grants::AgentGrants::in_memory(Some(
            "test-machine".into(),
        ))),
        Some(signed_in.clone()),
    );
    planes.launch_service = Some(Arc::new(Launcher(page.clone())));
    planes.browser = Arc::new(
        Arc::try_unwrap(planes.browser)
            .ok()
            .expect("the fixture owns its browser plane")
            .with_grants_installed(grants)
            .with_login_material_source(Some(source.unwrap_or_else(|| Arc::new(vault.clone()))))
            .with_fill_window_for_test(window),
    );
    let launched = test_bind_call(&planes, "browser.launch", json!({})).await;
    assert_eq!(launched["outcome"], "launched", "{launched}");
    bind(&planes).await;
    let planes = ScriptedCarrier::default().install(planes);
    Fixture {
        planes,
        signed_in,
        page,
        vault,
        next_corr: Mutex::new(100),
    }
}

/// A call on the helper's own route binding, before the stamped bind.
async fn test_bind_call(planes: &Planes, name: &str, arguments: Value) -> Value {
    let (tx, mut rx) = mpsc::channel(4);
    cerebellum::handle_tool_request_for_test_with_planes(
        tool_frame(1, json!({"name": name, "arguments": arguments})),
        &tx,
        planes,
    )
    .await
    .unwrap();
    reply_body(&rx.recv().await.unwrap())
}

/// Bind the tool route for a primary session whose route carries a stamped
/// agent scope (which the vault needs) and can relay a question to a person.
async fn bind(planes: &Planes) {
    let bind = ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode: None,
        route_channel: CHANNEL,
        epoch: EPOCH,
        target: RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
        identity: BindIdentity::new("test", CONVERSATION),
        principal: cerebellum::session_caller_principal_for_test(),
        consumer_capabilities: Some(vec!["elicitation".into()]),
        admission_facts: Some(json!({
            "agentProjectId": AGENT,
            "sessionKind": "primary",
            "effectiveCapabilityScope": ["*"],
            "browserControlOperations": ["browser.status", "browser.present", "browser.resume"],
        })),
        scope: Some(stamp(AGENT)),
    };
    let frame = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        0,
        0,
        800,
        serde_json::to_vec(&bind).unwrap(),
    )
    .unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    cerebellum::handle_frame_for_test(frame, &tx, planes)
        .await
        .unwrap();
    assert_eq!(rx.recv().await.unwrap().header.ty, FrameType::Response);
}

fn tool_frame(corr: u64, body: Value) -> Frame {
    Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        CHANNEL,
        EPOCH,
        corr,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

fn reply_body(frame: &Frame) -> Value {
    let reply: Value = serde_json::from_slice(&frame.body).unwrap();
    reply.get("structuredContent").cloned().unwrap_or(reply)
}

impl Fixture {
    fn corr(&self) -> u64 {
        let mut next = self.next_corr.lock().unwrap();
        *next += 1;
        *next
    }

    /// Send one request on the stamped route and return its reply frame.
    async fn send(&self, body: Value, consent_wait: Option<Duration>) -> Frame {
        let (tx, mut rx) = mpsc::channel(8);
        let frame = tool_frame(self.corr(), body);
        match consent_wait {
            None => cerebellum::handle_frame_for_test(frame, &tx, &self.planes)
                .await
                .map(|_| ())
                .unwrap(),
            Some(wait) => {
                cerebellum::handle_browser_consent_deadline_for_test(frame, &tx, &self.planes, wait)
                    .await
                    .unwrap()
            }
        }
        tokio::time::timeout(HANG_GUARD, rx.recv())
            .await
            .expect("the request replies")
            .unwrap()
    }

    async fn call(&self, name: &str, arguments: Value) -> Value {
        reply_body(
            &self
                .send(json!({"name": name, "arguments": arguments}), None)
                .await,
        )
    }

    async fn snapshot(&self, mode: &str) -> Value {
        let snapshot = self.call("browser.snapshot", json!({"mode": mode})).await;
        assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
        snapshot
    }

    async fn screenshot(&self) -> Value {
        self.call("browser.screenshot", json!({})).await
    }

    /// The fill arguments naming the snapshot's login fields.
    async fn fill_arguments(&self, otp: bool) -> Value {
        let snapshot = self.snapshot("ax").await;
        let mut arguments = json!({
            "secret": SECRET,
            "username_ref": named_ref(&snapshot, "Email"),
            "password_ref": named_ref(&snapshot, "Password"),
        });
        if otp {
            arguments["otp_ref"] = json!(named_ref(&snapshot, "One-time code"));
        }
        arguments
    }

    async fn fill(&self, otp: bool) -> Value {
        let arguments = self.fill_arguments(otp).await;
        self.call("browser.fill_login", arguments).await
    }

    fn carrier(&self) -> ScriptedCarrier {
        ScriptedCarrier::for_planes(&self.planes)
    }
}

/// The ref of the ax line whose name is `name`: such a line reads
/// `<ref> <role> <name>[, Value: <value>]`.
fn named_ref(snapshot: &Value, name: &str) -> String {
    snapshot["state_text"]
        .as_str()
        .unwrap()
        .lines()
        .find_map(|line| {
            let (reference, rest) = line.trim_start().split_once(' ')?;
            let (_, line_name) = rest.split_once(' ')?;
            let line_name = line_name
                .split_once(", Value: ")
                .map_or(line_name, |(line_name, _)| line_name);
            (line_name == name).then(|| reference.to_string())
        })
        .or_else(|| {
            // Identity masking clears names after a fill; this fixture's
            // username and password remain the first two textbox identities.
            let index = match name {
                "Email" => 0,
                "Password" => 1,
                _ => return None,
            };
            snapshot["state_text"]
                .as_str()?
                .lines()
                .filter(|line| line.contains(" textbox"))
                .nth(index)?
                .split_whitespace()
                .next()
                .map(str::to_owned)
        })
        .unwrap_or_else(|| panic!("no line named {name}: {snapshot}"))
}

fn contains_password(value: &Value) -> bool {
    value.to_string().contains(PASSWORD)
}

fn vault_approval_answer(request_id: &str, decision: &str) -> ScriptedAnswer {
    let mut answer =
        json!({"decision": decision, "items": [{"request_id": request_id, "decision": decision}]});
    if decision == "allow" {
        answer["duration"] = json!("hour");
        answer["envelope_sha256"] =
            json!("7bcd68a3ec5698ad9c9d11e0efa1d67ef7e7aa6ee18c56d963d5f6b18014f180");
    }
    ScriptedAnswer::Answered(json!({"secret_use_answer": answer}))
}

fn reason_code(reply: &Value) -> &str {
    reply["detail"]["reason_code"].as_str().unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Filling
// ---------------------------------------------------------------------------

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn real_source_fills_and_handles_golden_approval_and_refusal() {
    use cerebellum::login_capture::secret_use::VaultLoginSource;
    use cerebellum::login_capture::vault::{BoxFuture, CookieVault, VaultReachError, VaultRoute};
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Script {
        replies: Mutex<VecDeque<&'static [u8]>>,
        requests: Mutex<Vec<Value>>,
        opened: AtomicUsize,
        closed: AtomicUsize,
    }
    struct ScriptVault(Arc<Script>);
    struct Route(Arc<Script>);
    impl Drop for Route {
        fn drop(&mut self) {
            self.0.closed.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl CookieVault for ScriptVault {
        fn open(&self) -> BoxFuture<'_, Result<Box<dyn VaultRoute>, VaultReachError>> {
            self.0.opened.fetch_add(1, Ordering::SeqCst);
            let route: Box<dyn VaultRoute> = Box::new(Route(self.0.clone()));
            Box::pin(async { Ok(route) })
        }
    }
    impl VaultRoute for Route {
        fn call<'a>(
            &'a mut self,
            body: &'a [u8],
        ) -> BoxFuture<'a, Result<Vec<u8>, VaultReachError>> {
            let request: Value = serde_json::from_slice(body).unwrap();
            self.0.requests.lock().unwrap().push(request);
            let golden = self
                .0
                .replies
                .lock()
                .unwrap()
                .pop_front()
                .expect("one reply per call");
            let mut reply = b"{\"result\":".to_vec();
            reply.extend_from_slice(golden);
            reply.push(b'}');
            Box::pin(async { Ok(reply) })
        }
    }
    let script = Arc::new(Script {
        replies: Mutex::new(VecDeque::from([
            include_bytes!("../vectors/secret-use-v1/use.result.released.site_login.json")
                .as_slice(),
            include_bytes!("../vectors/secret-use-v1/use.result.approval_required.json").as_slice(),
            include_bytes!("../vectors/secret-use-v1/error.result.json").as_slice(),
        ])),
        requests: Mutex::new(Vec::new()),
        opened: AtomicUsize::new(0),
        closed: AtomicUsize::new(0),
    });
    let source = Arc::new(VaultLoginSource::new(
        Arc::new(ScriptVault(script.clone())),
        HANG_GUARD,
    ));
    for case in 0..3 {
        let fixture = fixture_with_source(
            Page::default(),
            VaultState::default(),
            Duration::from_secs(600),
            Some(source.clone()),
        )
        .await;
        fixture.carrier().queue(vault_approval_answer(
            "01HF7YAT000000000000000001",
            "decline",
        ));
        let reply = fixture.fill(true).await;
        match case {
            0 => {
                assert_eq!(reply["outcome"], "ok", "{reply}");
                assert_eq!(fixture.page.value(USERNAME_NODE), "alice");
                assert_eq!(fixture.page.value(PASSWORD_NODE), "correct horse");
                assert_eq!(fixture.page.value(OTP_NODE), "123456");
            }
            1 => {
                assert_eq!(reply["outcome"], "authorization_denied", "{reply}");
                let questions = fixture.carrier().questions();
                assert_eq!(questions.len(), 1);
                let golden: Value = serde_json::from_slice(include_bytes!(
                    "../vectors/secret-use-v1/use.result.approval_required.json"
                ))
                .unwrap();
                assert_eq!(
                    questions[0]["params"],
                    json!({"kind": "secret_use", "secret_use": {"items": [{
                        "request_id": golden["request_id"], "statement_b64url": golden["statement_b64url"],
                    }]}})
                );
                assert_eq!(fixture.page.insertions(), 0);
            }
            _ => {
                assert_eq!(reason_code(&reply), "login_unavailable", "{reply}");
                assert_eq!(fixture.page.insertions(), 0);
                assert!(fixture.carrier().questions().is_empty());
            }
        }
        for secret in ["alice", "correct horse", "123456"] {
            assert!(!reply.to_string().contains(secret));
        }
        let journal = fixture.planes.browser.journal_export_for_test().await;
        let entries: Vec<Value> = journal
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|entry| entry["capability"] == "browser.fill_login")
            .collect();
        assert_eq!(entries.len(), 1, "{journal}");
        assert_eq!(entries[0]["payload"]["outcome"], reply["outcome"]);
        assert_eq!(entries[0]["payload"]["origin"], SITE);
        for secret in ["alice", "correct horse", "123456"] {
            assert!(!journal.contains(secret));
        }
        assert_eq!(script.opened.load(Ordering::SeqCst), case + 1);
        assert_eq!(script.closed.load(Ordering::SeqCst), case + 1);
    }
    assert!(script.replies.lock().unwrap().is_empty());
    for request in script.requests.lock().unwrap().iter() {
        assert_eq!(
            request,
            &json!({"method": "secret.use", "params": {
                "name": SECRET, "coverage": "scope", "stamp": serde_json::to_value(stamp(AGENT)).unwrap(),
                "target": {"origin": SITE},
            }})
        );
    }
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn fresh_outline_refs_fill_when_the_owner_document_has_no_frame_id() {
    for arguments in [json!({}), json!({"role_filter":["textbox"]})] {
        let f = fixture(
            Page {
                real_ax_capture: true,
                ..Page::default()
            },
            VaultState::default(),
        )
        .await;
        let snapshot = f.call("browser.snapshot", arguments).await;
        assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
        let filled = f
            .call(
                "browser.fill_login",
                json!({
                    "secret": SECRET,
                    "username_ref": named_ref(&snapshot, "Email"),
                    "password_ref": named_ref(&snapshot, "Password"),
                }),
            )
            .await;
        assert_eq!(filled["outcome"], "ok", "{filled}");
        assert_eq!(f.page.value(USERNAME_NODE), USERNAME);
        assert_eq!(f.page.value(PASSWORD_NODE), PASSWORD);
        assert!(f
            .page
            .lock()
            .commands
            .iter()
            .any(|method| method == "Accessibility.getRootAXNode"));
    }
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn an_ableton_django_username_without_autocomplete_fills() {
    let fixture = fixture(
        Page {
            username_attributes: [
                "type",
                "text",
                "name",
                "username",
                "maxlength",
                "150",
                "required",
                "",
                "id",
                "id_username",
            ]
            .map(str::to_owned)
            .to_vec(),
            ..Default::default()
        },
        VaultState::default(),
    )
    .await;
    let reply = fixture.fill(false).await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(fixture.page.value(USERNAME_NODE), USERNAME);
    assert_eq!(fixture.page.value(PASSWORD_NODE), PASSWORD);
}

fn plain_username_page(attributes: &[&str], another_input: bool) -> Page {
    let mut page = Page {
        username_attributes: attributes.iter().map(|value| (*value).to_owned()).collect(),
        ..Default::default()
    };
    let mut dom = page.dom();
    if another_input {
        dom["nodes"].as_array_mut().unwrap().insert(
            2,
            json!({
                "nodeId":20,"backendNodeId":20,"parentId":FORM,"nodeType":1,
                "localName":"input","nodeName":"INPUT","attributes":["type","text","name","company"]
            }),
        );
    }
    page.dom_override = Some(dom);
    page
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn plain_usernames_use_whole_name_id_or_autocomplete_tokens() {
    for (attribute, hint) in [
        ("name", "USERNAME"),
        ("id", "id_UsEr"),
        ("name", "login"),
        ("name", "email"),
        ("name", "e-mail"),
        ("name", "mail"),
        ("name", "userid"),
        ("name", "user_id"),
        ("id", "account.login"),
        ("autocomplete", "section-LOGIN"),
    ] {
        let fixture = fixture(
            plain_username_page(&["type", "text", attribute, hint], true),
            VaultState::default(),
        )
        .await;
        let reply = fixture.fill(false).await;
        assert_eq!(reply["outcome"], "ok", "{attribute}={hint}: {reply}");
        assert_eq!(fixture.page.value(USERNAME_NODE), USERNAME);
        assert_eq!(fixture.page.value(PASSWORD_NODE), PASSWORD);
    }
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn the_only_preceding_text_input_fills_without_a_username_hint() {
    for postorder in [false, true] {
        let mut page = plain_username_page(&["name", "company"], false);
        if postorder {
            let nodes = page.dom_override.as_mut().unwrap()["nodes"]
                .as_array_mut()
                .unwrap();
            let document = nodes.remove(0);
            let form = nodes.remove(0);
            nodes.insert(2, form);
            nodes.push(document);
        }
        let fixture = fixture(page, VaultState::default()).await;
        let reply = fixture.fill(false).await;
        assert_eq!(reply["outcome"], "ok", "postorder={postorder}: {reply}");
        assert_eq!(fixture.page.value(USERNAME_NODE), USERNAME);
    }
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn ambiguous_search_hidden_after_password_and_other_form_inputs_refuse() {
    for case in [
        "company",
        "substring",
        "other_form",
        "search_type",
        "search_role",
        "searchbox_role",
        "hidden_type",
        "hidden_attribute",
        "after_password",
    ] {
        let attributes: Vec<&str> = match case {
            "company" => vec!["type", "text", "name", "company"],
            "substring" => vec!["type", "text", "name", "companyusername"],
            "search_type" => vec!["type", "search", "name", "username"],
            "search_role" => vec!["type", "email", "role", "SEARCH"],
            "searchbox_role" => vec!["type", "text", "name", "username", "role", "searchbox"],
            "hidden_type" => vec!["type", "hidden", "name", "username"],
            "hidden_attribute" => vec!["type", "text", "name", "username", "hidden", ""],
            _ => vec!["type", "text", "name", "username"],
        };
        let mut page = plain_username_page(&attributes, true);
        let nodes = page.dom_override.as_mut().unwrap()["nodes"]
            .as_array_mut()
            .unwrap();
        match case {
            "other_form" => {
                nodes.push(
                    json!({"nodeId":30,"backendNodeId":30,"parentId":1,"nodeType":1,
                    "localName":"form","nodeName":"FORM","attributes":[]}),
                );
                nodes
                    .iter_mut()
                    .find(|node| node["nodeId"] == USERNAME_NODE)
                    .unwrap()["parentId"] = json!(30);
            }
            "after_password" => {
                let index = nodes
                    .iter()
                    .position(|node| node["nodeId"] == USERNAME_NODE)
                    .unwrap();
                let username = nodes.remove(index);
                nodes.push(username);
            }
            _ => {}
        }
        let fixture = fixture(page, VaultState::default()).await;
        let reply = fixture.fill(false).await;
        assert_eq!(reply["outcome"], "invalid_request", "{case}: {reply}");
        assert_eq!(reply["detail"]["field"], "username_ref", "{case}: {reply}");
        assert!(fixture.vault.requests().is_empty(), "{case}");
        assert_eq!(fixture.page.insertions(), 0, "{case}");
    }
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn changing_plain_username_context_after_snapshot_aborts_before_insertion() {
    for after_username in [false, true] {
        let mut page = plain_username_page(&["type", "text", "name", "company"], true);
        let nodes = page.dom_override.as_mut().unwrap()["nodes"]
            .as_array_mut()
            .unwrap();
        if after_username {
            nodes.swap(2, 3);
        }
        nodes.iter_mut().find(|node| node["nodeId"] == 20).unwrap()["attributes"][1] =
            json!("hidden");
        let fixture = fixture(page, VaultState::default()).await;
        let arguments = fixture.fill_arguments(false).await;
        let mut changed = fixture.page.lock().dom();
        changed["nodes"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|node| node["nodeId"] == 20)
            .unwrap()["attributes"][1] = json!("text");
        fixture.page.lock().dom_override = Some(changed);
        let reply = fixture.call("browser.fill_login", arguments).await;
        assert_eq!(reply["outcome"], "stale_snapshot", "{reply}");
        assert_eq!(
            reason_code(&reply),
            if after_username {
                "not_a_username_field"
            } else {
                "classification_changed"
            }
        );
        assert_eq!(fixture.page.insertions(), 0);
    }
}

/// The vault is asked once, in its own closed shape, for the origin read from
/// the page and the scope stamped on the route; the reply names the fields
/// and the origin and nothing that went into them.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn a_fill_inserts_the_login_and_replies_with_fields_and_origin_only() {
    let fixture = fixture(
        Page::default(),
        VaultState {
            totp: true,
            ..Default::default()
        },
    )
    .await;
    let reply = fixture.fill(true).await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(reply["origin"], SITE);
    assert_eq!(reply["filled"], json!(["username", "password", "otp"]));
    for secret in [PASSWORD, USERNAME, TOTP] {
        assert!(!reply.to_string().contains(secret), "{reply}");
    }
    assert_eq!(fixture.page.value(USERNAME_NODE), USERNAME);
    assert_eq!(fixture.page.value(PASSWORD_NODE), PASSWORD);
    assert_eq!(fixture.page.value(OTP_NODE), TOTP);
    assert_eq!(
        fixture.vault.requests(),
        vec![json!({
            "name": SECRET,
            "coverage": "scope",
            "stamp": serde_json::to_value(stamp(AGENT)).unwrap(),
            "target": {"origin": SITE},
        })]
    );
    assert!(fixture.planes.browser.result_schema_findings().is_empty());
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn a_vault_fill_records_login_evidence_without_submitting() {
    let scratch = cortexkit_test_support::ScratchDir::new("fill-login-evidence");
    let path = scratch.join("domains.json");
    let fixture = fixture_with_evidence(
        Page::default(),
        VaultState::default(),
        Duration::from_secs(600),
        None,
        Arc::new(cerebellum::browser_signed_in::SignedInDomains::open(
            path.clone(),
        )),
    )
    .await;
    fixture
        .signed_in
        .initialize_profile(AGENT, "default", "fresh-profile", true)
        .unwrap();
    assert!(!fixture.signed_in.is_signed_in(AGENT, "default", SITE));
    let reply = fixture.fill(false).await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(fixture.page.value(PASSWORD_NODE), PASSWORD);
    assert!(
        fixture.signed_in.is_signed_in(AGENT, "default", SITE),
        "a filled, unsubmitted login is privacy evidence"
    );
    let reopened = cerebellum::browser_signed_in::SignedInDomains::open(path);
    assert!(reopened.is_signed_in(AGENT, "default", SITE));
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn a_failed_vault_fill_evidence_write_cannot_leave_a_clean_profile() {
    let scratch = cortexkit_test_support::ScratchDir::new("fill-login-evidence-failed");
    let directory = scratch.join("store");
    let path = directory.join("domains.json");
    let fixture = fixture_with_evidence(
        Page::default(),
        VaultState::default(),
        Duration::from_secs(600),
        None,
        Arc::new(cerebellum::browser_signed_in::SignedInDomains::open(
            path.clone(),
        )),
    )
    .await;
    fixture
        .signed_in
        .initialize_profile(AGENT, "default", "fresh-profile", true)
        .unwrap();
    assert!(!fixture.signed_in.is_signed_in(AGENT, "default", SITE));
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(&directory).unwrap();
    std::fs::write(directory, b"cannot create a directory here").unwrap();
    let reply = fixture.fill(false).await;
    assert_eq!(reply["outcome"], "internal_error", "{reply}");
    assert_eq!(fixture.page.insertions(), 0);
    assert!(fixture.signed_in.is_signed_in(AGENT, "default", SITE));
}

/// Every origin refusal is decided from the fields' own frames before the
/// vault is asked, so a refused fill never brings a secret into memory.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn origin_refusals_are_decided_before_the_vault_is_asked() {
    let frame = |url: &str, security_origin: Option<&str>| {
        Some(FrameSpec {
            url: url.into(),
            security_origin: security_origin.map(str::to_owned),
        })
    };
    let cases: Vec<(&str, Page, bool, &str)> = vec![
        (
            "http page",
            Page {
                main_url: "http://login.example/signin".into(),
                ..Default::default()
            },
            false,
            "origin_not_https",
        ),
        (
            "login form in a cross-site iframe, code field on the page",
            Page {
                frame: frame(&format!("{FRAME_SITE}/login"), Some(FRAME_SITE)),
                form_in: Place::Frame,
                otp_in: Place::Main,
                ..Default::default()
            },
            true,
            "origins_differ",
        ),
        (
            "sandboxed frame",
            Page {
                frame: frame(&format!("{FRAME_SITE}/login"), Some("null")),
                form_in: Place::Frame,
                ..Default::default()
            },
            false,
            "origin_opaque",
        ),
        (
            "srcdoc frame",
            Page {
                frame: frame("about:srcdoc", None),
                form_in: Place::Frame,
                ..Default::default()
            },
            false,
            "origin_opaque",
        ),
        (
            "data: frame",
            Page {
                frame: frame("data:text/html,<form></form>", Some("null")),
                form_in: Place::Frame,
                ..Default::default()
            },
            false,
            "origin_opaque",
        ),
    ];
    for (name, page, otp, expected) in cases {
        let fixture = fixture(page, VaultState::default()).await;
        let reply = fixture.fill(otp).await;
        assert_eq!(reply["outcome"], "authorization_denied", "{name}: {reply}");
        assert_eq!(reason_code(&reply), expected, "{name}: {reply}");
        assert!(
            fixture.vault.requests().is_empty(),
            "{name}: the vault was asked"
        );
        assert_eq!(fixture.page.insertions(), 0, "{name}");
        assert!(
            fixture.planes.browser.result_schema_findings().is_empty(),
            "{name}"
        );
    }
}

/// The origin the vault checks is never the caller's to name.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn an_origin_in_the_arguments_is_refused_before_the_vault_is_asked() {
    let fixture = fixture(Page::default(), VaultState::default()).await;
    let mut arguments = fixture.fill_arguments(false).await;
    arguments["origin"] = json!(SITE);
    let reply = fixture.call("browser.fill_login", arguments).await;
    assert_eq!(reply["outcome"], "invalid_request", "{reply}");
    assert_eq!(reply["detail"]["field"], "origin");
    assert_eq!(reason_code(&reply), "unknown_field");
    assert!(fixture.vault.requests().is_empty());
}

/// Without a `reason` in the vault's refusal (an older vault, or a caller it
/// does not tell), a login saved for another site is refused like an unknown
/// name: the vault is asked for the origin of the fields' frame (an iframe's,
/// not the tab's) and its refusal says nothing about why.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn a_login_saved_for_another_origin_is_refused_like_an_unknown_one() {
    let fixture = fixture(
        Page {
            frame: Some(FrameSpec {
                url: format!("{FRAME_SITE}/login"),
                security_origin: Some(FRAME_SITE.into()),
            }),
            form_in: Place::Frame,
            ..Default::default()
        },
        VaultState::default(),
    )
    .await;
    let wrong_origin = fixture.fill(false).await;
    assert_eq!(
        wrong_origin["outcome"], "authorization_denied",
        "{wrong_origin}"
    );
    assert_eq!(reason_code(&wrong_origin), "login_unavailable");
    let requests = fixture.vault.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["target"]["origin"], FRAME_SITE);

    let mut arguments = fixture.fill_arguments(false).await;
    arguments["secret"] = json!("no-such-login");
    let unknown = fixture.call("browser.fill_login", arguments).await;
    for key in ["outcome", "detail", "remedy"] {
        assert_eq!(wrong_origin[key], unknown[key], "{key}");
    }
    assert_eq!(fixture.page.insertions(), 0);
    assert!(
        !fixture
            .planes
            .browser
            .fill_window_open_for_test(&identity())
            .await
    );
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn vault_refusal_reasons_reach_remedy_and_detail_through_the_real_source() {
    use cerebellum::login_capture::secret_use::VaultLoginSource;
    use cerebellum::login_capture::vault::{BoxFuture, CookieVault, VaultReachError, VaultRoute};

    struct Script {
        replies: Mutex<VecDeque<Vec<u8>>>,
    }
    struct ScriptVault(Arc<Script>);
    struct Route(Arc<Script>);
    impl CookieVault for ScriptVault {
        fn open(&self) -> BoxFuture<'_, Result<Box<dyn VaultRoute>, VaultReachError>> {
            let route: Box<dyn VaultRoute> = Box::new(Route(self.0.clone()));
            Box::pin(async move { Ok(route) })
        }
    }
    impl VaultRoute for Route {
        fn call<'a>(&'a mut self, _: &'a [u8]) -> BoxFuture<'a, Result<Vec<u8>, VaultReachError>> {
            let reply = self
                .0
                .replies
                .lock()
                .unwrap()
                .pop_front()
                .expect("one reply per call");
            Box::pin(async move { Ok(reply) })
        }
    }
    let source = |replies: Vec<Vec<u8>>| -> Arc<dyn LoginMaterialSource> {
        Arc::new(VaultLoginSource::new(
            Arc::new(ScriptVault(Arc::new(Script {
                replies: Mutex::new(VecDeque::from(replies)),
            }))),
            HANG_GUARD,
        ))
    };

    const UNKNOWN_NAME: &str =
        "This Fonso can't use a saved login with this name. Check the name with the person, or ask them to save the login for this Fonso.";
    const OTHER_DESTINATION: &str =
        "This saved login is for another site. Check that you're on the right one. If you are, ask the person to save this login for this site too, under another name.";
    const NO_FONSO: &str =
        "This call belongs to no Fonso, so no saved login can be used here. Use the login from the Fonso's own chat.";
    const NO_REASON: &str = "This Fonso can't use a saved login with this name on this site. Check the name with the person, or ask them to save a login for this site.";

    // Pre-tag samples: sample vault replies captured before the vault tagged
    // this refusal format. Fonso callers get a reason; another caller gets none.
    let samples: Value =
        serde_json::from_str(include_str!("../vectors/secret-use-v1/reason/samples.json")).unwrap();
    let response_for = |caller: &str, case: &str| {
        let sample = samples
            .as_array()
            .unwrap()
            .iter()
            .find(|sample| sample["caller"] == caller && sample["case"] == case)
            .unwrap_or_else(|| panic!("missing sample {caller}/{case}"));
        serde_json::to_vec(&sample["response"]).unwrap()
    };

    for (case, remedy, detail_reason) in [
        ("unknown_name", UNKNOWN_NAME, Some("unknown_name")),
        (
            "other_destination",
            OTHER_DESTINATION,
            Some("other_destination"),
        ),
        ("no_fonso", NO_FONSO, Some("no_fonso")),
    ] {
        let body = response_for("reserved:cerebellum", case);
        let fixture = fixture_with_source(
            Page::default(),
            VaultState::default(),
            Duration::from_secs(600),
            Some(source(vec![body])),
        )
        .await;
        let reply = fixture.fill(false).await;
        assert_eq!(reply["outcome"], "authorization_denied", "{case}: {reply}");
        assert_eq!(reason_code(&reply), "login_unavailable", "{case}: {reply}");
        assert_eq!(
            reply["detail"]["reason"],
            json!(detail_reason),
            "{case}: {reply}"
        );
        assert_eq!(reply["remedy"], remedy, "{case}: {reply}");
        assert_eq!(fixture.page.insertions(), 0, "{case}");
        assert!(fixture.carrier().questions().is_empty(), "{case}");
        assert!(
            fixture.planes.browser.result_schema_findings().is_empty(),
            "{case}: the reply was outside fill_login's declared result schema"
        );
    }

    let unknown_word = serde_json::to_vec(&json!({
        "result": {"error": {"code": "not_found", "class": "permanent", "reason": "future_reason"}}
    }))
    .unwrap();
    for (label, body) in [
        (
            "another_caller",
            response_for("reserved:cingulate", "another_caller"),
        ),
        ("unknown_reason_word", unknown_word),
    ] {
        let fixture = fixture_with_source(
            Page::default(),
            VaultState::default(),
            Duration::from_secs(600),
            Some(source(vec![body])),
        )
        .await;
        let reply = fixture.fill(false).await;
        assert_eq!(reply["outcome"], "authorization_denied", "{label}: {reply}");
        assert_eq!(reason_code(&reply), "login_unavailable", "{label}: {reply}");
        assert_eq!(reply["detail"]["reason"], Value::Null, "{label}: {reply}");
        assert_eq!(reply["remedy"], NO_REASON, "{label}: {reply}");
        assert_eq!(fixture.page.insertions(), 0, "{label}");
        assert!(
            fixture.planes.browser.result_schema_findings().is_empty(),
            "{label}"
        );
    }

    // After an approval card, a second `secret.use` refusal keeps its reason too.
    let mut approval_frame = b"{\"result\":".to_vec();
    approval_frame.extend_from_slice(include_bytes!(
        "../vectors/secret-use-v1/use.result.approval_required.json"
    ));
    approval_frame.push(b'}');
    let after_approval = source(vec![
        approval_frame,
        response_for("reserved:cerebellum", "other_destination"),
    ]);
    let fixture = fixture_with_source(
        Page::default(),
        VaultState::default(),
        Duration::from_secs(600),
        Some(after_approval),
    )
    .await;
    fixture
        .carrier()
        .queue(vault_approval_answer("01HF7YAT000000000000000001", "allow"));
    let reply = fixture.fill(false).await;
    assert_eq!(reply["outcome"], "authorization_denied", "{reply}");
    assert_eq!(reason_code(&reply), "login_unavailable", "{reply}");
    assert_eq!(reply["detail"]["reason"], "other_destination", "{reply}");
    assert_eq!(reply["remedy"], OTHER_DESTINATION, "{reply}");
    assert_eq!(fixture.page.insertions(), 0);
}

fn identity() -> cerebellum_core::identity::RouteIdentity {
    cerebellum_core::identity::RouteIdentity::from_bind(
        &BindIdentity::new("test", CONVERSATION.to_string()),
        &Some(subc_protocol::Principal::Direct),
    )
}

// ---------------------------------------------------------------------------
// The re-check right before the insertion
// ---------------------------------------------------------------------------

/// The page navigates while the vault is asked: the live check finds another
/// document and nothing is inserted.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn a_navigation_between_the_check_and_the_insertion_inserts_nothing() {
    let fixture = fixture(Page::default(), VaultState::default()).await;
    let moved = fixture.page.clone();
    fixture.vault.0.lock().unwrap().during_request = Some(Box::new(move || moved.navigate_away()));
    let reply = fixture.fill(false).await;
    assert_eq!(reply["outcome"], "stale_snapshot", "{reply}");
    assert_eq!(reason_code(&reply), "document_changed");
    assert_eq!(fixture.page.insertions(), 0);
    assert_eq!(fixture.page.value(USERNAME_NODE), "");
    assert_eq!(fixture.page.value(PASSWORD_NODE), "");
    assert_eq!(fixture.vault.requests().len(), 1);
    assert!(!reply["remedy"]
        .as_str()
        .unwrap()
        .contains("some of it may be on the page"));
    assert!(
        !fixture
            .planes
            .browser
            .fill_window_open_for_test(&identity())
            .await
    );
    assert_eq!(fixture.snapshot("ax").await["outcome"], "ok");
    assert!(
        !fixture
            .planes
            .browser
            .fill_window_open_for_test(&identity())
            .await
    );
    assert!(!contains_password(&reply));
}

/// The document changes after the first field is filled: the second field
/// is never filled and the first is emptied again.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn a_change_after_the_first_field_clears_it_and_fills_no_more() {
    let fixture = fixture(
        Page {
            navigate_after_first_insert: true,
            ..Default::default()
        },
        VaultState::default(),
    )
    .await;
    let reply = fixture.fill(false).await;
    assert_eq!(reply["outcome"], "stale_snapshot", "{reply}");
    assert_eq!(reason_code(&reply), "document_changed");
    assert_eq!(fixture.page.lock().inserted, vec![USERNAME_NODE]);
    assert_eq!(
        fixture.page.value(USERNAME_NODE),
        "",
        "the username was not cleared"
    );
    assert_eq!(fixture.page.value(PASSWORD_NODE), "");
    assert_eq!(fixture.snapshot("ax").await["outcome"], "ok");
    assert!(
        !fixture
            .planes
            .browser
            .fill_window_open_for_test(&identity())
            .await
    );
}

// ---------------------------------------------------------------------------
// What leaves the module
// ---------------------------------------------------------------------------

/// The planted password is in no reply, journal entry or call record; the
/// scan is shown to find a planted copy, and each scanned store is shown to
/// hold this test's records.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn the_password_never_reaches_the_reply_journal_or_call_record() {
    let mut fixture = fixture(
        Page::default(),
        VaultState {
            totp: true,
            ..Default::default()
        },
    )
    .await;
    let storage = cerebellum::journal::call_records::InMemoryCallRecordStorage::new();
    fixture.planes.calls = Arc::new(cerebellum::journal::call_records::CallRecords::open(
        Box::new(storage.clone()),
        0,
    ));
    assert!(contains_password(
        &json!({"planted": format!("<{PASSWORD}>")})
    ));

    let arguments = fixture.fill_arguments(true).await;
    let reply = reply_body(
        &fixture
            .send(
                json!({"name": "browser.fill_login", "arguments": arguments, "call_key": "pf:fill-1"}),
                None,
            )
            .await,
    );
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(fixture.page.value(PASSWORD_NODE), PASSWORD, "the fill ran");
    assert!(!contains_password(&reply), "{reply}");

    let journal = fixture.planes.browser.journal_export_for_test().await;
    assert!(
        journal.contains("browser.snapshot"),
        "the journal holds this test's reads"
    );
    assert!(!journal.contains(PASSWORD));
    let fills: Vec<Value> = journal
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|entry| entry["capability"] == "browser.fill_login")
        .collect();
    assert_eq!(fills.len(), 1, "one fill entry per call: {journal}");
    assert_eq!(fills[0]["format_version"], "ck-browser-journal/v9");
    assert_eq!(
        fills[0]["payload"],
        json!({"outcome": "ok", "origin": SITE, "filled": ["username", "password", "otp"]})
    );
    for secret in [USERNAME, PASSWORD, TOTP] {
        assert!(
            format!("{journal}{secret}").contains(secret),
            "the scan detects a planted copy"
        );
        assert!(!journal.contains(secret), "material leaked into journal");
    }

    assert_eq!(
        fixture.planes.calls.record_count(),
        1,
        "the keyed fill was recorded"
    );
    let records = String::from_utf8_lossy(&storage.contents().unwrap_or_default()).into_owned();
    assert!(records.contains("pf:fill-1"), "{records}");
    assert!(!records.contains(PASSWORD));
    let refusals = fixture.planes.browser.refusal_ring_export_for_test().await;
    assert!(!refusals.contains(PASSWORD));
}

// ---------------------------------------------------------------------------
// The window after a fill
// ---------------------------------------------------------------------------

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn screenshots_are_refused_while_the_password_is_on_the_page() {
    let fixture = fixture(Page::default(), VaultState::default()).await;
    assert_eq!(fixture.screenshot().await["outcome"], "ok");
    assert_eq!(fixture.fill(false).await["outcome"], "ok");
    let refused = fixture.screenshot().await;
    assert_eq!(refused["outcome"], "authorization_denied", "{refused}");
    assert_eq!(reason_code(&refused), "filled_password_on_page");
    assert_eq!(
        refused["detail"]["reason"],
        "a filled password is on this page"
    );
    assert!(fixture.planes.browser.result_schema_findings().is_empty());

    fixture.page.navigate_away();
    let allowed = fixture.screenshot().await;
    assert_eq!(allowed["outcome"], "ok", "{allowed}");
    assert!(
        !fixture
            .planes
            .browser
            .fill_window_open_for_test(&identity())
            .await
    );
}

/// Empty fields do not prove that script copies have disappeared.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn emptied_fields_keep_the_window() {
    let fixture = fixture(Page::default(), VaultState::default()).await;
    assert_eq!(fixture.fill(false).await["outcome"], "ok");
    assert_eq!(
        fixture.screenshot().await["outcome"],
        "authorization_denied"
    );
    fixture.page.lock().values.clear();
    let refused = fixture.screenshot().await;
    assert_eq!(refused["outcome"], "authorization_denied", "{refused}");
}

/// Reads keep working in every mode. Text a page script copied into the
/// document loses the password; the filled fields show no value, the
/// password field included after the page turns it into a text input.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn text_reads_drop_the_password_and_mask_the_filled_fields() {
    let fixture = fixture(Page::default(), VaultState::default()).await;
    assert_eq!(fixture.fill(false).await["outcome"], "ok");
    let copied = format!("Signed in with {PASSWORD}");
    assert!(
        copied.contains(PASSWORD),
        "the page text carries a planted copy"
    );
    fixture.page.lock().copied_text = Some(copied);
    for mode in ["actionable", "ax", "dom_full"] {
        let snapshot = fixture.snapshot(mode).await;
        assert!(!contains_password(&snapshot), "{mode}: {snapshot}");
        assert!(
            snapshot["state_text"]
                .as_str()
                .unwrap()
                .contains(REDACTED_PASSWORD),
            "{mode}: the copied text was dropped instead of redacted: {snapshot}"
        );
    }
    // Filled nodes stay masked even after their input type changes.
    let ax = fixture.snapshot("ax").await;
    assert!(
        !ax["state_text"].as_str().unwrap().contains("Value:"),
        "{ax}"
    );

    fixture.page.lock().password_type = "text".into();
    let toggled = fixture.snapshot("ax").await;
    assert!(
        !toggled["state_text"].as_str().unwrap().contains("Value:"),
        "{toggled}"
    );
    assert!(!contains_password(&toggled));
    assert!(fixture.planes.browser.result_schema_findings().is_empty());
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn reads_are_refused_after_the_window_runs_out_until_the_page_navigates() {
    let fixture = fixture_with_window(
        Page::default(),
        VaultState::default(),
        Duration::from_millis(300),
    )
    .await;
    assert_eq!(fixture.fill(false).await["outcome"], "ok");
    tokio::time::sleep(Duration::from_millis(400)).await;
    let refused = fixture
        .call("browser.snapshot", json!({"mode": "ax"}))
        .await;
    assert_eq!(refused["outcome"], "authorization_denied", "{refused}");
    assert_eq!(reason_code(&refused), "filled_login_expired");
    assert_eq!(
        refused["detail"]["reason"],
        "a filled password has been on this page for ten minutes"
    );
    assert_eq!(
        reason_code(&fixture.screenshot().await),
        "filled_login_expired"
    );

    fixture.page.navigate_away();
    let read = fixture
        .call("browser.snapshot", json!({"mode": "ax"}))
        .await;
    assert_eq!(read["outcome"], "ok", "{read}");
    assert_eq!(fixture.screenshot().await["outcome"], "ok");
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn navigation_reply_releases_quarantine_only_after_main_loader_replacement() {
    let fixture = fixture_with_window(
        Page::default(),
        VaultState::default(),
        Duration::from_millis(300),
    )
    .await;
    assert_eq!(fixture.fill(false).await["outcome"], "ok");
    tokio::time::sleep(Duration::from_millis(400)).await;
    let arguments = |url: String| json!({"url":url,"intent":"navigate the test page","wait":"none","read_page":false,"severity":{"tier":1,"credential":false,"financial":false}});
    let same_document = fixture
        .call(
            "browser.navigate",
            arguments(format!("{SITE}/signin#fragment")),
        )
        .await;
    // The page got its new address, so the call doesn't say that nothing was done. Its
    // page still can't be read.
    assert_eq!(same_document["outcome"], "ok", "{same_document}");
    assert_eq!(
        reason_code(&same_document["read_page"]),
        "filled_login_expired",
        "{same_document}"
    );
    assert_eq!(
        reason_code(&fixture.screenshot().await),
        "filled_login_expired"
    );
    let replaced = fixture
        .call("browser.navigate", arguments(format!("{SITE}/home")))
        .await;
    assert_eq!(replaced["outcome"], "ok", "{replaced}");
    assert!(
        !fixture
            .planes
            .browser
            .fill_window_open_for_test(&identity())
            .await
    );
}

/// The refusal of a filled page that Chrome brought back. It came back within seconds, so
/// the reason isn't the one for a login that has been on the page for ten minutes.
fn assert_came_back(refusal: &Value) {
    assert_eq!(reason_code(refusal), "filled_login_expired", "{refusal}");
    assert_eq!(
        refusal["detail"]["reason"],
        "This page came back from the browser's history with a login that was filled in before, so it can't be read"
    );
    assert_eq!(refusal["remedy"], "Open the page anew with `navigate`.");
}

/// Chrome keeps pages the tab has left and can show one again with its fields still
/// filled. By then nothing knows what to mask, so the page isn't read at all.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn a_filled_page_that_comes_back_is_not_read_until_it_is_opened_anew() {
    let open = |url: String| json!({"url":url,"intent":"navigate the test page","wait":"none","read_page":false,"severity":{"tier":1,"credential":false,"financial":false}});
    for by_the_fonso in [true, false] {
        let fixture = fixture(Page::default(), VaultState::default()).await;
        let old_refs = fixture.fill_arguments(false).await;
        assert_eq!(fixture.fill(false).await["outcome"], "ok");
        let asked = fixture.vault.requests().len();
        if by_the_fonso {
            let left = fixture
                .call("browser.navigate", open(format!("{SITE}/home")))
                .await;
            assert_eq!(left["outcome"], "ok", "{left}");
        } else {
            fixture.page.navigate_away();
        }
        // The page in between is an ordinary one.
        assert_eq!(fixture.screenshot().await["outcome"], "ok");
        assert_eq!(fixture.snapshot("ax").await["outcome"], "ok");

        for _ in 0..2 {
            fixture.page.go_back_to_filled_page();
            for mode in ["actionable", "ax", "dom_full"] {
                let read = fixture
                    .call("browser.snapshot", json!({"mode": mode}))
                    .await;
                assert_came_back(&read);
                assert!(!contains_password(&read), "{read}");
            }
            let picture = fixture.screenshot().await;
            assert_came_back(&picture);
            // Leaving it frees the next page, however often that happens.
            fixture.page.navigate_away();
            assert_eq!(fixture.screenshot().await["outcome"], "ok");
        }

        if !by_the_fonso {
            fixture.page.go_back_to_filled_page();
            let refilled = fixture.call("browser.fill_login", old_refs).await;
            assert_came_back(&refilled);
            assert_eq!(fixture.vault.requests().len(), asked);
        }

        fixture.page.go_back_to_filled_page();
        let anew = fixture
            .call("browser.navigate", open(format!("{SITE}/signin")))
            .await;
        assert_eq!(anew["outcome"], "ok", "{anew}");
        assert_eq!(fixture.snapshot("ax").await["outcome"], "ok");
        assert_eq!(fixture.screenshot().await["outcome"], "ok");
    }
}

/// Input that was sent is never answered as if it had been refused, or the Fonso does it
/// again. The page can't be read then, because the input led back to a filled page or
/// because the login has been on the page for too long.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn input_that_ends_on_a_filled_page_is_reported_as_sent() {
    for goes_back in [true, false] {
        for action in ["click", "type", "click_point"] {
            let window = Duration::from_millis(if goes_back { 600_000 } else { 300 });
            let fixture = fixture_with_window(Page::default(), VaultState::default(), window).await;
            fixture.page.lock().typing_works = true;
            assert_eq!(fixture.fill(false).await["outcome"], "ok");
            if goes_back {
                fixture.page.go_to_another_form();
            } else if action == "click_point" {
                // There is no picture of a page that holds a filled login.
                continue;
            }
            let read = if action == "click_point" {
                fixture.screenshot().await
            } else {
                fixture.snapshot("ax").await
            };
            if !goes_back {
                tokio::time::sleep(Duration::from_millis(400)).await;
            }

            let mut arguments = json!({"snapshot_id": read["snapshot_id"]});
            if action == "click_point" {
                for (field, value) in [("x_px", 0), ("y_px", 0)] {
                    arguments[field] = json!(value);
                }
                arguments["image_width_px"] = json!(1);
                arguments["image_height_px"] = json!(1);
            } else {
                arguments["ref"] = json!(named_ref(&read, "Email"));
            }
            match action {
                "type" => arguments["text"] = json!("ordinary"),
                _ => {
                    arguments["intent"] = json!("use the test page");
                    arguments["severity"] = json!({"tier":3,"credential":false,"financial":false});
                }
            }
            let reply = fixture.call(&format!("browser.{action}"), arguments).await;
            let case = format!("{action}, goes back: {goes_back}: {reply}");
            assert_eq!(reply["outcome"], "ok", "{case}");
            assert_eq!(
                reply["state_text"],
                "Sent; no change on the page yet. Don't repeat the action; read the page again.\nThe page could not be read after input. Take a snapshot before acting again.\n",
                "{case}"
            );
            assert!(!contains_password(&reply), "{case}");
            assert!(!reply.to_string().contains(USERNAME), "{case}");
            assert!(fixture.planes.browser.result_schema_findings().is_empty());

            let read = fixture
                .call("browser.snapshot", json!({"mode": "ax"}))
                .await;
            assert_eq!(reason_code(&read), "filled_login_expired", "{case}");
        }
    }
}

/// The same for a navigation that stays in the filled page.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn a_navigation_within_a_filled_page_that_came_back_is_reported_as_done() {
    let fixture = fixture(Page::default(), VaultState::default()).await;
    assert_eq!(fixture.fill(false).await["outcome"], "ok");
    fixture.page.navigate_away();
    assert_eq!(fixture.screenshot().await["outcome"], "ok");
    fixture.page.go_back_to_filled_page();
    assert_came_back(&fixture.screenshot().await);
    for read_page in [false, true] {
        let arguments = json!({"url":format!("{SITE}/signin#{read_page}"),"intent":"navigate the test page","wait":"none","read_page":read_page,"severity":{"tier":1,"credential":false,"financial":false}});
        let reply = fixture.call("browser.navigate", arguments).await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        assert_came_back(&reply["read_page"]);
        assert!(!contains_password(&reply), "{reply}");
        assert!(fixture.planes.browser.result_schema_findings().is_empty());
    }
}

// ---------------------------------------------------------------------------
// The person's approval
// ---------------------------------------------------------------------------

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn adopted_owner_frame_is_refused_before_insertion() {
    let fixture = fixture(Page::default(), VaultState::default()).await;
    let page = fixture.page.clone();
    fixture.vault.0.lock().unwrap().during_request =
        Some(Box::new(move || page.lock().adopted_owner = true));
    let reply = fixture.fill(false).await;
    assert_eq!(reason_code(&reply), "owner_frame_changed", "{reply}");
    assert_eq!(fixture.page.insertions(), 0);
    assert_eq!(fixture.vault.requests().len(), 1);
    assert!(!reply["remedy"]
        .as_str()
        .unwrap()
        .contains("some of it may be on the page"));
    assert!(
        !fixture
            .planes
            .browser
            .fill_window_open_for_test(&identity())
            .await
    );
    assert_eq!(fixture.screenshot().await["outcome"], "ok");
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn refused_live_field_checks_never_ask_the_vault_or_protect_the_page() {
    for page in [
        Page {
            adopted_owner: true,
            ..Page::default()
        },
        Page {
            mutate_before_set: true,
            ..Page::default()
        },
    ] {
        let fixture = fixture(page, VaultState::default()).await;
        let reply = fixture.fill(false).await;
        assert_eq!(reply["outcome"], "stale_snapshot", "{reply}");
        assert!(
            fixture.vault.requests().is_empty(),
            "a refused precheck asked the vault"
        );
        assert_eq!(fixture.page.insertions(), 0);
        assert!(!reply["remedy"]
            .as_str()
            .unwrap()
            .contains("some of it may be on the page"));
        assert!(
            !fixture
                .planes
                .browser
                .fill_window_open_for_test(&identity())
                .await
        );
        assert_eq!(fixture.screenshot().await["outcome"], "ok");
    }
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn an_unattempted_retry_preserves_an_earlier_fills_protection() {
    let fixture = fixture(Page::default(), VaultState::default()).await;
    assert_eq!(fixture.fill(false).await["outcome"], "ok");
    let page = fixture.page.clone();
    fixture.vault.0.lock().unwrap().during_request =
        Some(Box::new(move || page.lock().adopted_owner = true));
    let reply = fixture.fill(false).await;
    assert_eq!(reason_code(&reply), "owner_frame_changed", "{reply}");
    assert_eq!(
        fixture.page.insertions(),
        2,
        "the refused retry inserted a value"
    );
    assert!(
        fixture
            .planes
            .browser
            .fill_window_open_for_test(&identity())
            .await
    );
    assert_eq!(
        fixture.screenshot().await["outcome"],
        "authorization_denied"
    );
    fixture.page.lock().copied_text = Some(PASSWORD.into());
    assert!(!contains_password(&fixture.snapshot("ax").await));
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn insertion_revalidates_on_the_node_without_focus_commands() {
    let fixture = fixture(Page::default(), VaultState::default()).await;
    let page = fixture.page.clone();
    fixture.vault.0.lock().unwrap().during_request =
        Some(Box::new(move || page.lock().mutate_before_set = true));
    let reply = fixture.fill(false).await;
    assert_eq!(reason_code(&reply), "fill_insert_not_ready", "{reply}");
    assert_eq!(fixture.page.insertions(), 0);
    assert!(!fixture
        .page
        .lock()
        .commands
        .iter()
        .any(|method| matches!(method.as_str(), "DOM.focus" | "Input.insertText")));
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn partial_fill_with_failed_cleanup_keeps_protection() {
    let fixture = fixture(
        Page {
            fail_after_password: true,
            ..Default::default()
        },
        VaultState::default(),
    )
    .await;
    let reply = fixture.fill(false).await;
    assert_ne!(reply["outcome"], "ok", "{reply}");
    assert!(reply["remedy"]
        .as_str()
        .unwrap()
        .contains("some of it may be on the page"));
    assert_eq!(fixture.page.value(PASSWORD_NODE), PASSWORD);
    assert!(
        fixture
            .planes
            .browser
            .fill_window_open_for_test(&identity())
            .await
    );
    assert_eq!(
        fixture.screenshot().await["outcome"],
        "authorization_denied"
    );
    fixture.page.lock().copied_text = Some(PASSWORD.into());
    assert!(!contains_password(&fixture.snapshot("ax").await));
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn successive_fills_keep_every_released_secret() {
    let fixture = fixture(Page::default(), VaultState::default()).await;
    assert_eq!(fixture.fill(false).await["outcome"], "ok");
    fixture.vault.0.lock().unwrap().password = "second-password-canary".into();
    assert_eq!(fixture.fill(false).await["outcome"], "ok");
    fixture.page.lock().copied_text = Some(format!("{PASSWORD} second-password-canary"));
    let reply = fixture.snapshot("ax").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert!(!contains_password(&reply), "{reply}");
    assert!(
        !reply.to_string().contains("second-password-canary"),
        "{reply}"
    );
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn a_capture_crossing_the_cap_refuses_at_retention_and_output() {
    let fixture = fixture_with_window(
        Page::default(),
        VaultState::default(),
        Duration::from_millis(300),
    )
    .await;
    assert_eq!(fixture.fill(false).await["outcome"], "ok");
    {
        let mut page = fixture.page.lock();
        page.snapshot_delay = Duration::from_millis(400);
        page.copied_text = Some(PASSWORD.into());
    }
    let reply = fixture.call("browser.snapshot", json!({"mode":"ax"})).await;
    assert_eq!(reason_code(&reply), "filled_login_expired", "{reply}");
    assert!(!contains_password(&reply));
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn unreadable_or_removed_fields_never_end_protection() {
    let fixture = fixture(Page::default(), VaultState::default()).await;
    assert_eq!(fixture.fill(false).await["outcome"], "ok");
    fixture.page.lock().resolve_fails = true;
    assert_eq!(
        fixture.screenshot().await["outcome"],
        "authorization_denied"
    );
    {
        let mut page = fixture.page.lock();
        page.resolve_fails = false;
        page.form_removed = true;
        page.copied_text = Some(PASSWORD.into());
    }
    assert_eq!(
        fixture.screenshot().await["outcome"],
        "authorization_denied"
    );
    let reply = fixture.snapshot("ax").await;
    assert!(!contains_password(&reply));
    assert!(reply["state_text"]
        .as_str()
        .unwrap()
        .contains(REDACTED_PASSWORD));
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn subframe_navigation_keeps_parent_copies_redacted_and_the_tab_quarantined() {
    let fixture = fixture(
        Page {
            form_in: Place::Frame,
            frame: Some(FrameSpec {
                url: format!("{FRAME_SITE}/signin"),
                security_origin: Some(FRAME_SITE.into()),
            }),
            ..Default::default()
        },
        VaultState {
            saved_origin: FRAME_SITE.into(),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(fixture.fill(false).await["outcome"], "ok");
    assert_eq!(
        fixture.screenshot().await["outcome"],
        "authorization_denied"
    );
    {
        let mut page = fixture.page.lock();
        page.frame_generation += 1;
        page.values.clear();
        page.copied_text = Some(format!("Parent copied {PASSWORD}"));
    }
    let parent = fixture.snapshot("ax").await;
    assert!(!contains_password(&parent), "{parent}");
    assert!(parent["state_text"]
        .as_str()
        .unwrap()
        .contains(REDACTED_PASSWORD));
    assert_eq!(
        fixture.screenshot().await["outcome"],
        "authorization_denied"
    );
    fixture.page.navigate_away();
    assert_eq!(fixture.screenshot().await["outcome"], "ok");
    assert!(
        !fixture
            .planes
            .browser
            .fill_window_open_for_test(&identity())
            .await
    );
}

#[test]
fn resolve_node_transport_failure_is_indeterminate_not_empty() {
    let page = Shared::new(Page {
        resolve_fails: true,
        ..Default::default()
    });
    let mut driver = CdpNavigationDriver::new(
        Pipe {
            page,
            reads: VecDeque::new(),
        },
        CdpTransport::new(),
        CdpFrameDecoder::default(),
    );
    let state = driver.filled_fields_state(
        CONVERSATION,
        &[cerebellum::browser::fill::FilledField {
            identity: BackendNodeIdentity::new(TARGET, MAIN, PASSWORD_NODE).unwrap(),
            frame: None,
        }],
        1_000,
    );
    assert!(
        state.is_err(),
        "unreadable node was classified as {state:?}"
    );
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn echoes_of_username_totp_and_entity_encoded_password_are_redacted() {
    let password = "entity&<>\"'password";
    let fixture = fixture(
        Page::default(),
        VaultState {
            totp: true,
            password: password.into(),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(fixture.fill(true).await["outcome"], "ok");
    fixture.page.lock().copied_text = Some(format!(
        "{USERNAME} {TOTP} entity&amp;&lt;&gt;&quot;&#39;password"
    ));
    for mode in ["ax", "actionable", "dom_full"] {
        let reply = fixture.snapshot(mode).await;
        let text = reply.to_string();
        assert_eq!(reply["outcome"], "ok", "{reply}");
        for secret in [
            USERNAME,
            TOTP,
            password,
            "entity&amp;&lt;&gt;&quot;&#39;password",
        ] {
            assert!(!text.contains(secret), "{mode}: {reply}");
        }
    }
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn opaque_main_document_refuses_before_vault_access() {
    let fixture = fixture(
        Page {
            main_opaque: true,
            ..Default::default()
        },
        VaultState::default(),
    )
    .await;
    let reply = fixture.fill(false).await;
    assert_eq!(reason_code(&reply), "origin_opaque", "{reply}");
    assert!(fixture.vault.requests().is_empty());
    assert_eq!(fixture.page.insertions(), 0);
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn dom_full_capture_masks_type_mutated_nodes_by_identity() {
    assert_dom_full_capture_masks_type_mutated_nodes(None).await;
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn dom_full_capture_masks_type_mutated_nodes_after_a_cdp_pause() {
    // A descheduled fake browser must not turn this masking check into a
    // one-second performance test. Pause inside capture, after its clock starts.
    assert_dom_full_capture_masks_type_mutated_nodes(Some(Duration::from_millis(1_100))).await;
}

async fn assert_dom_full_capture_masks_type_mutated_nodes(pause: Option<Duration>) {
    let fixture = fixture(Page::default(), VaultState::default()).await;
    assert_eq!(fixture.fill(false).await["outcome"], "ok");
    {
        let mut page = fixture.page.lock();
        page.real_dom_capture = true;
        page.cdp_pause_once = pause.map(|pause| ("DOM.getDocument", pause));
    }
    let reply = fixture.snapshot("dom_full").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert!(
        !reply.to_string().contains("IDENTITY-MASK-CANARY"),
        "{reply}"
    );
    assert!(
        reply["state_text"]
            .as_str()
            .unwrap()
            .contains("type=button"),
        "{reply}"
    );
    assert!(fixture.page.lock().cdp_pause_once.is_none());
}

/// `approval_required` files one card carrying the vault's request id and
/// statement unchanged; approved while the call waits, the vault is asked
/// again and the login filled in the same call.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn an_approval_files_a_card_and_fills_once_approved_in_the_call() {
    let fixture = fixture(
        Page::default(),
        VaultState {
            needs_approval: true,
            approves_when_asked: true,
            ..Default::default()
        },
    )
    .await;
    fixture
        .carrier()
        .queue(vault_approval_answer("req_vault_1", "allow"));
    let reply = fixture.fill(false).await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(fixture.page.value(PASSWORD_NODE), PASSWORD);
    let questions = fixture.carrier().questions();
    assert_eq!(questions.len(), 1, "{questions:?}");
    let card = &questions[0]["params"];
    assert_eq!(
        card,
        &json!({"kind": "secret_use", "secret_use": {"items": [{"request_id": "req_vault_1", "statement_b64url": "eyJsb2dpbiI6IndvcmstbG9naW4ifQ"}]}}),
        "{card}"
    );
    assert!(!card.to_string().contains(PASSWORD));
    assert_eq!(fixture.vault.requests().len(), 2);
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn a_declined_approval_fills_nothing() {
    let fixture = fixture(
        Page::default(),
        VaultState {
            needs_approval: true,
            ..Default::default()
        },
    )
    .await;
    fixture
        .carrier()
        .queue(vault_approval_answer("req_vault_1", "decline"));
    let reply = fixture.fill(false).await;
    assert_eq!(reply["outcome"], "authorization_denied", "{reply}");
    assert_eq!(reply["detail"]["decision"], "declined", "{reply}");
    assert_eq!(fixture.page.insertions(), 0);
    assert_eq!(fixture.vault.requests().len(), 1);
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn a_changed_owner_after_approval_refuses_before_the_second_vault_request() {
    let fixture = fixture(
        Page::default(),
        VaultState {
            needs_approval: true,
            approves_when_asked: true,
            ..Default::default()
        },
    )
    .await;
    let page = fixture.page.clone();
    fixture.vault.0.lock().unwrap().during_request =
        Some(Box::new(move || page.lock().adopted_owner = true));
    fixture
        .carrier()
        .queue(vault_approval_answer("req_vault_1", "allow"));
    let reply = fixture.fill(false).await;
    assert_eq!(reason_code(&reply), "owner_frame_changed", "{reply}");
    assert_eq!(fixture.vault.requests().len(), 1);
    assert_eq!(fixture.page.insertions(), 0);
    assert!(
        !fixture
            .planes
            .browser
            .fill_window_open_for_test(&identity())
            .await
    );
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn dedicated_approval_requires_the_capability_and_maps_filing_refusals() {
    for (code, reason, outcome) in [
        (
            None,
            "secret_use_approval_unsupported",
            "consent_unavailable",
        ),
        (
            Some("elicitation_request_conflict"),
            "elicitation_request_conflict",
            "consent_unavailable",
        ),
        (
            Some("elicitation_invalid_request"),
            "elicitation_invalid_request",
            "consent_unavailable",
        ),
        (
            Some("elicitation_requester_refused"),
            "elicitation_requester_refused",
            "consent_unavailable",
        ),
        (
            Some("elicitation_expired"),
            "login_approval_not_given",
            "authorization_denied",
        ),
    ] {
        let fixture = fixture(
            Page::default(),
            VaultState {
                needs_approval: true,
                ..Default::default()
            },
        )
        .await;
        let carrier = fixture.carrier();
        if let Some(code) = code {
            carrier.refuse_next_request(code);
        } else {
            carrier.without_secret_use_approval();
        }
        let reply = fixture.fill(false).await;
        assert_eq!(reply["outcome"], outcome, "{reply}");
        assert_eq!(reason_code(&reply), reason, "{reply}");
        if code.is_none() {
            assert_eq!(
                reply["detail"]["reason"],
                "this version of Approvals can't ask about saved logins"
            );
            assert!(carrier
                .calls()
                .iter()
                .all(|(method, _)| method != "consent.request"));
        }
        if code == Some("elicitation_expired") {
            assert_eq!(reply["detail"]["decision"], "no_answer");
        }
        assert_eq!(fixture.vault.requests().len(), 1);
        assert_eq!(fixture.page.insertions(), 0);
    }
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn a_generic_allow_never_retries_the_vault_or_fills_a_login() {
    let fixture = fixture(
        Page::default(),
        VaultState {
            needs_approval: true,
            approves_when_asked: true,
            ..Default::default()
        },
    )
    .await;
    fixture
        .carrier()
        .queue(ScriptedAnswer::Answered(json!({"decision": "allow"})));
    let reply = fixture.fill(false).await;
    assert_eq!(reply["outcome"], "authorization_denied", "{reply}");
    assert_eq!(reply["detail"]["decision"], "no_answer", "{reply}");
    assert_eq!(fixture.vault.requests().len(), 1);
    assert_eq!(fixture.page.insertions(), 0);
}

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn a_dedicated_allow_cannot_fill_unless_the_vault_releases_material() {
    let fixture = fixture(
        Page::default(),
        VaultState {
            needs_approval: true,
            ..Default::default()
        },
    )
    .await;
    fixture
        .carrier()
        .queue(vault_approval_answer("req_vault_1", "allow"));
    let reply = fixture.fill(false).await;
    assert_eq!(reply["outcome"], "authorization_denied", "{reply}");
    assert_eq!(reason_code(&reply), "login_unavailable", "{reply}");
    assert_eq!(
        fixture.vault.requests().len(),
        2,
        "allow only cues a vault retry"
    );
    assert_eq!(fixture.page.insertions(), 0);
}

/// An approval given after the call stopped waiting fills nothing; the
/// agent's next call is what uses it.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn a_late_approval_fills_nothing_until_the_agent_calls_again() {
    let fixture = fixture(
        Page::default(),
        VaultState {
            needs_approval: true,
            ..Default::default()
        },
    )
    .await;
    let arguments = fixture.fill_arguments(false).await;
    let pending = reply_body(
        &fixture
            .send(
                json!({"name": "browser.fill_login", "arguments": arguments.clone()}),
                Some(Duration::from_millis(200)),
            )
            .await,
    );
    assert_eq!(pending["outcome"], "consent_pending", "{pending}");
    let ask_id = pending["ask_id"].as_str().unwrap().to_string();
    assert!(fixture
        .carrier()
        .answer_id(&ask_id, vault_approval_answer("req_vault_1", "allow")));
    // The vault records the approval from the person's signed answer.
    fixture.vault.0.lock().unwrap().approved = true;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let read = fixture.snapshot("ax").await;
    assert_eq!(
        fixture.page.insertions(),
        0,
        "a late approval filled the page"
    );
    assert_eq!(fixture.page.value(PASSWORD_NODE), "");
    assert!(
        !fixture
            .planes
            .browser
            .fill_window_open_for_test(&identity())
            .await
    );
    assert!(!contains_password(&read));

    let filled = fixture.fill(false).await;
    assert_eq!(filled["outcome"], "ok", "{filled}");
    assert_eq!(fixture.page.value(PASSWORD_NODE), PASSWORD);
    assert_eq!(fixture.carrier().questions().len(), 1, "no second card");
}

/// Bind a program's run route under the fixture's head scope, declaring that
/// its caller suspends on a held reply.
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn bind_program(planes: &Planes) {
    use subc_protocol::scope::{ParentState, ScopeAttributes, ScopeKind, ScopeParent, ScopeStamp};
    let head = stamp(AGENT);
    let bind = ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode: Some(subc_protocol::call_mode::CallMode::Codemode),
        route_channel: PROGRAM,
        epoch: EPOCH,
        target: RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
        identity: BindIdentity::new("run", "program-session"),
        principal: Some(subc_protocol::Principal::Reserved {
            module_id: "basal".into(),
        }),
        consumer_capabilities: Some(vec![
            cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.into(),
            cortexkit_role_tool_provider::HELD_REPLY_V1.into(),
        ]),
        admission_facts: None,
        scope: Some(
            ScopeStamp::new(head.owner.clone(), "program", 1, ScopeKind::Ephemeral)
                .with_attributes(
                    ScopeAttributes::new()
                        .with_agent_id(Some(AGENT.into()))
                        .with_run_id(Some("program-run".into())),
                )
                .with_owner_authorized(true)
                .with_parent(Some(ScopeParent::new(
                    head.owner,
                    head.scope_ref,
                    head.scope_epoch,
                )))
                .with_parent_state(Some(ParentState::Linked)),
        ),
    };
    let reply = program_exchange(planes, 0, serde_json::to_value(bind).unwrap()).await;
    assert_eq!(reply.header.ty, FrameType::Response);
}

#[cfg(any(not(windows), windows_agent_browser_reviewed))]
const PROGRAM: u16 = 10;

#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn program_exchange(planes: &Planes, channel: u16, body: Value) -> Frame {
    // The resumed fill keeps its request's correlation id, so a poll beside it
    // needs another one.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(900);
    let corr = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut frame = tool_frame(corr, body);
    frame.header.channel = channel;
    if channel == 0 {
        frame.header.epoch = 0;
    }
    let (tx, mut rx) = mpsc::channel(8);
    cerebellum::handle_frame_for_test(frame, &tx, planes)
        .await
        .unwrap();
    tokio::time::timeout(HANG_GUARD, rx.recv())
        .await
        .expect("the request replies")
        .unwrap()
}

/// A program suspended on a saved-login approval fills once when the person
/// approves, without the agent being told. When the program ends first, the
/// open card is handed to the agent instead.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn a_programs_saved_login_card_is_detached_only_when_the_program_ends() {
    for ended in [false, true] {
        let fixture = fixture(
            Page::default(),
            VaultState {
                needs_approval: true,
                ..Default::default()
            },
        )
        .await;
        bind_program(&fixture.planes).await;
        let mut arguments = fixture.fill_arguments(false).await;
        arguments["action"] = json!("fill_login");
        let held = program_exchange(
            &fixture.planes,
            PROGRAM,
            json!({"name":"browser_use","call_key":"fill","arguments":arguments}),
        )
        .await;
        let held: Value = serde_json::from_slice(&held.body).unwrap();
        assert_eq!(held["held"]["reason"], "consent", "{held}");
        assert_eq!(
            held["structuredContent"]["remedy"],
            "Wait for the person's answer. If the request was stopped, re-read before acting."
        );
        let ask_id = held["held"]["detail"]["ask_id"].as_str().unwrap();
        let detaches = || {
            fixture
                .carrier()
                .calls()
                .iter()
                .filter(|(method, _)| method == "consent.detach")
                .count()
        };
        assert_eq!(detaches(), 0);
        if ended {
            let withdrawn = program_exchange(
                &fixture.planes,
                PROGRAM,
                json!({"name":"tool.withdraw","arguments":{"call_key":"fill"}}),
            )
            .await;
            assert_eq!(reply_body(&withdrawn)["answer"], "withdrawn");
            assert_eq!(detaches(), 1);
        }
        assert!(fixture
            .carrier()
            .answer_id(ask_id, vault_approval_answer("req_vault_1", "allow")));
        fixture.vault.0.lock().unwrap().approved = true;
        let entry = tokio::time::timeout(HANG_GUARD, async {
            loop {
                let results = program_exchange(
                    &fixture.planes,
                    PROGRAM,
                    json!({"name":"late_results","arguments":{"since":null}}),
                )
                .await;
                let results: Value = serde_json::from_slice(&results.body).unwrap();
                let entries = results["entries"]
                    .as_array()
                    .unwrap_or_else(|| panic!("late results: {results}"));
                if let [entry] = entries.as_slice() {
                    break entry.clone();
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the program's call settles");
        assert_eq!(entry["call_key"], "fill", "{entry}");
        if ended {
            assert_eq!(entry["detail"]["consent"], "withdrawn", "{entry}");
            assert_eq!(fixture.page.insertions(), 0);
        } else {
            assert_eq!(
                entry["result"]["structuredContent"]["outcome"], "ok",
                "{entry}"
            );
            assert_eq!(fixture.page.value(PASSWORD_NODE), PASSWORD);
        }
        assert_eq!(detaches(), usize::from(ended));
        assert_eq!(fixture.carrier().questions().len(), 1);
    }
}

// ---------------------------------------------------------------------------
// What does not change
// ---------------------------------------------------------------------------

#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn typing_still_refuses_credential_fields() {
    let fixture = fixture(Page::default(), VaultState::default()).await;
    for filled in [false, true] {
        let snapshot = fixture.snapshot("ax").await;
        let reply = fixture
            .call(
                "browser.type",
                json!({"ref": named_ref(&snapshot, "Password"), "text": "typed"}),
            )
            .await;
        assert_eq!(reply["outcome"], "invalid_request", "{reply}");
        assert_eq!(reason_code(&reply), "credential_field");
        if !filled {
            assert_eq!(fixture.page.insertions(), 0);
            assert_eq!(fixture.fill(false).await["outcome"], "ok");
        }
    }
    assert_eq!(
        fixture.page.lock().inserted,
        vec![USERNAME_NODE, PASSWORD_NODE]
    );
}

/// The rollout switch is on, but only a plane given a source serves the fill:
/// production startup installs the real one, and test construction installs
/// none, so a test plane still refuses `browser.fill_login` as not admitted.
#[tokio::test]
async fn test_planes_do_not_serve_fill_login() {
    const { assert!(cerebellum::browser::fill::FILL_LOGIN_ENABLED) };
    let (tx, mut rx) = mpsc::channel(4);
    cerebellum::handle_tool_request_for_test(
        tool_frame(
            1,
            json!({"name": "browser.fill_login", "arguments": {"secret": SECRET}}),
        ),
        &tx,
        &Arc::new(HealthState::new()),
    )
    .await
    .unwrap();
    let refused: Value = serde_json::from_slice(&rx.recv().await.unwrap().body).unwrap();
    assert_eq!(refused["code"], "capability_not_admitted", "{refused}");
}

/// `browser_use` with `action: "fill_login"` is served by `browser.fill_login`:
/// the vault is asked once, the fields are filled, and the reply names the
/// fields and the site, never the values.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn browser_use_fill_login_reaches_the_fill() {
    let fixture = fixture(Page::default(), VaultState::default()).await;
    let mut arguments = fixture.fill_arguments(false).await;
    arguments["action"] = json!("fill_login");
    let frame = fixture
        .send(json!({"name": "browser_use", "arguments": arguments}), None)
        .await;
    let reply = reply_body(&frame);
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(reply["origin"], SITE);
    assert_eq!(reply["filled"], json!(["username", "password"]));
    assert_eq!(fixture.page.value(USERNAME_NODE), USERNAME);
    assert_eq!(fixture.page.value(PASSWORD_NODE), PASSWORD);
    assert_eq!(fixture.vault.requests().len(), 1);
    assert!(!contains_password(&reply));
    assert!(fixture.planes.browser.result_schema_findings().is_empty());
}

/// The person's browser has no fill path: `browser:"user"` is refused by
/// name before the vault or the page is reached.
#[tokio::test]
async fn browser_use_fill_login_refuses_the_persons_browser() {
    #[cfg(windows)]
    {
        let (tx, mut rx) = mpsc::channel(4);
        cerebellum::handle_tool_request_for_test(
            tool_frame(
                1,
                json!({"name":"browser_use", "arguments":{
                    "action":"fill_login", "browser":"user", "secret":SECRET,
                    "username_ref":"e1", "password_ref":"e2", "snapshot_id":"fixture"
                }}),
            ),
            &tx,
            &Arc::new(HealthState::new()),
        )
        .await
        .unwrap();
        let reply = rx.recv().await.unwrap();
        let body: Value = serde_json::from_slice(&reply.body).unwrap();
        let bridge_reviewed = cerebellum_bridge_protocol::bridge_enabled(option_env!(
            "CEREBELLUM_WINDOWS_USER_BROWSER_REVIEW_REVISION"
        ));
        if !cfg!(windows_agent_browser_reviewed) {
            assert_eq!(reply.header.ty, FrameType::Error, "{body}");
            assert_eq!(body["code"], "tool_disabled", "{body}");
        } else if !bridge_reviewed {
            assert_eq!(reply.header.ty, FrameType::Error, "{body}");
            assert_eq!(body["code"], "user_browser_not_supported", "{body}");
        } else {
            assert_eq!(reply.header.ty, FrameType::Response, "{body}");
            assert_eq!(body["outcome"], "invalid_request", "{body}");
            assert_eq!(body["detail"]["field"], "browser", "{body}");
            assert_eq!(reason_code(&body), "own_browser_only", "{body}");
        }
    }
    #[cfg(not(windows))]
    {
        let fixture = fixture(Page::default(), VaultState::default()).await;
        let mut arguments = fixture.fill_arguments(false).await;
        arguments["action"] = json!("fill_login");
        arguments["browser"] = json!("user");
        let frame = fixture
            .send(json!({"name": "browser_use", "arguments": arguments}), None)
            .await;
        let reply = reply_body(&frame);
        assert_eq!(reply["outcome"], "invalid_request", "{reply}");
        assert_eq!(reply["detail"]["field"], "browser", "{reply}");
        assert_eq!(reason_code(&reply), "own_browser_only", "{reply}");
        assert!(fixture.vault.requests().is_empty());
        assert_eq!(fixture.page.insertions(), 0);
    }
}

/// A named snapshot chooses which elements the refs name, as it does for
/// `browser.type`: an unknown or evicted one refuses exactly as type refuses
/// it, a snapshot of another kind is refused, and the snapshot that showed
/// the fields fills them. Every refusal comes before the vault is asked.
#[tokio::test]
#[cfg(any(not(windows), windows_agent_browser_reviewed))]
async fn a_named_snapshot_chooses_the_refs_and_an_unknown_one_refuses_as_type_does() {
    let fixture = fixture(Page::default(), VaultState::default()).await;
    let screenshot = fixture.screenshot().await;
    assert_eq!(screenshot["outcome"], "ok", "{screenshot}");
    let snapshot = fixture.snapshot("ax").await;
    let username_ref = named_ref(&snapshot, "Email");
    let arguments = |snapshot_id: &Value| {
        json!({
            "secret": SECRET,
            "username_ref": username_ref,
            "password_ref": named_ref(&snapshot, "Password"),
            "snapshot_id": snapshot_id,
        })
    };

    let unknown = json!("0123456789abcdef0123456789abcdef");
    let refused = fixture
        .call("browser.fill_login", arguments(&unknown))
        .await;
    assert_eq!(refused["outcome"], "stale_snapshot", "{refused}");
    assert_eq!(reason_code(&refused), "snapshot_evicted", "{refused}");
    let typed = fixture
        .call(
            "browser.type",
            json!({"ref": username_ref, "snapshot_id": unknown, "text": "x"}),
        )
        .await;
    for key in ["outcome", "detail"] {
        assert_eq!(refused[key], typed[key], "{key}: {refused} versus {typed}");
    }

    let other_kind = fixture
        .call("browser.fill_login", arguments(&screenshot["snapshot_id"]))
        .await;
    assert_eq!(other_kind["outcome"], "stale_snapshot", "{other_kind}");
    assert_eq!(
        reason_code(&other_kind),
        "snapshot_kind_mismatch",
        "{other_kind}"
    );
    assert!(fixture.vault.requests().is_empty());
    assert_eq!(fixture.page.insertions(), 0);

    let filled = fixture
        .call("browser.fill_login", arguments(&snapshot["snapshot_id"]))
        .await;
    assert_eq!(filled["outcome"], "ok", "{filled}");
    assert_eq!(filled["filled"], json!(["username", "password"]));
    assert_eq!(fixture.page.value(PASSWORD_NODE), PASSWORD);
    assert_eq!(fixture.vault.requests().len(), 1);
}
