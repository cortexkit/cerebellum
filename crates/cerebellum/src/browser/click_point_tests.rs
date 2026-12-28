use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cerebellum_core::clock::SystemClock;
use cerebellum_core::dispatch_witness::DispatchWitness;
use serde_json::{json, Value};

use super::navigation::{BrowserImageFrame, CdpNavigationDriver};
use super::screenshot_frame::{CaptureRegion, ImageViewport};
use super::{BrowserCapability, BrowserPlane};
use crate::authorization::{ActionGrant, GrantStore, HazardClass, Severity};
use crate::browser_launch_readiness::{CdpPipeIo, PipeRead};
use crate::browser_session::{
    BrowserClickOutcome, BrowserClickPosition, BrowserInputEvent, BrowserSessions, CleanupStage,
    ClickDriveError, LaunchSlot, NavigationDriveError, OwnedBrowserProcess, ProcessControlFailure,
    SessionCleanup, SessionCleanupOutcome,
};
use crate::cdp::{CdpFrameDecoder, CdpTransport};
use crate::classification::{ClassificationUnavailable, NonTypeClassificationRecord};
use crate::snapshot_store::{CommittedDocument, SameDocumentChange};
use crate::{BrowserConfig, RouteIdentity};

const PAGE_URL: &str = "https://requested.example.com/page";
const ONE_BY_ONE_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

/// A long page with an equal button on every row, so a scroll changes neither the
/// document nor what kind of element lies under a point.
#[derive(Default)]
struct Page {
    scrolled_to: f64,
    /// Scroll once this many more reads of the page's position were answered.
    scroll_after_reads: Option<usize>,
    mouse_events: usize,
    guard_receipts: VecDeque<&'static str>,
    different_hit_after_stop: bool,
    hit_changed: bool,
    bare_body: bool,
    armed_body: bool,
}

struct PagePipe {
    page: Arc<Mutex<Page>>,
    reads: VecDeque<Vec<u8>>,
}

impl CdpPipeIo for PagePipe {
    fn write_frame(&mut self, bytes: &[u8]) -> io::Result<()> {
        let request: Value =
            serde_json::from_slice(bytes.strip_suffix(&[0]).unwrap_or(bytes)).unwrap();
        let mut page = self.page.lock().unwrap();
        let result = match request["method"].as_str().unwrap() {
            "Target.createTarget" => json!({"targetId":"target-own"}),
            "Target.attachToTarget" => json!({"sessionId":"session-own"}),
            "Page.getLayoutMetrics" => {
                let metrics = json!({"cssVisualViewport":{
                    "offsetX":0.0, "offsetY":0.0, "pageX":0.0, "pageY":page.scrolled_to,
                    "clientWidth":40.0, "clientHeight":20.0, "scale":1.0
                }});
                let left = page.scroll_after_reads.map(|left| left - 1);
                page.scroll_after_reads = left.filter(|left| *left > 0);
                if left == Some(0) {
                    page.scrolled_to += 600.0;
                }
                metrics
            }
            "Runtime.evaluate" => json!({"result":{"type":"number","value":1.0}}),
            "Page.captureScreenshot" => json!({"data":ONE_BY_ONE_PNG_B64}),
            "DOM.getNodeForLocation" => {
                json!({"backendNodeId":if page.hit_changed {43} else if page.bare_body {41} else {42},"frameId":"frame-main"})
            }
            "DOM.getFlattenedDocument" => json!({"nodes":[
                {"nodeId":1,"backendNodeId":1,"nodeType":9,"localName":"","nodeName":"#document"},
                {"nodeId":2,"backendNodeId":41,"parentId":1,"nodeType":1,"localName":"body","nodeName":"BODY","attributes":[]},
                {"nodeId":3,"backendNodeId":42,"parentId":2,"nodeType":1,"localName":"button","nodeName":"BUTTON","attributes":["type","button"]},
                {"nodeId":4,"backendNodeId":43,"parentId":2,"nodeType":1,"localName":"button","nodeName":"BUTTON","attributes":["type","button"]}
            ]}),
            "Page.createIsolatedWorld" => json!({"executionContextId":7}),
            "DOM.resolveNode" => {
                json!({"object":{"objectId":format!("node-{}", request["params"]["backendNodeId"])}})
            }
            "Runtime.callFunctionOn" => match request["params"]["arguments"][0]["value"].as_str() {
                Some("arm") => {
                    page.armed_body = request["params"]["objectId"] == "node-41"
                        && request["params"]["arguments"][4]["objectId"] == "node-41";
                    json!({"result":{"value":true}})
                }
                Some("read") => {
                    let receipt = page.guard_receipts.pop_front().unwrap_or(
                        if page.armed_body && page.hit_changed {
                            "stopped"
                        } else {
                            "reached"
                        },
                    );
                    page.hit_changed |= receipt == "stopped" && page.different_hit_after_stop;
                    json!({"result":{"value":receipt}})
                }
                mode => panic!("unexpected renderer call: {mode:?}"),
            },
            "Input.dispatchMouseEvent" => {
                page.mouse_events += 1;
                page.hit_changed |= page.bare_body && request["params"]["type"] == "mousePressed";
                json!({})
            }
            _ => json!({}),
        };
        drop(page);
        let mut reply = json!({"id":request["id"],"result":result});
        if let Some(session) = request.get("sessionId") {
            reply["sessionId"] = session.clone();
        }
        let mut bytes = serde_json::to_vec(&reply).unwrap();
        bytes.push(0);
        self.reads.push_back(bytes);
        Ok(())
    }

    fn read(&mut self, destination: &mut [u8]) -> io::Result<PipeRead> {
        let Some(bytes) = self.reads.pop_front() else {
            return Ok(PipeRead::WouldBlock);
        };
        destination[..bytes.len()].copy_from_slice(&bytes);
        Ok(PipeRead::Bytes(bytes.len()))
    }
}

struct Browser(CdpNavigationDriver<PagePipe>);

impl OwnedBrowserProcess for Browser {
    fn committed_document(
        &mut self,
        _: &str,
        _: u64,
    ) -> Result<CommittedDocument, NavigationDriveError> {
        Ok(CommittedDocument::new(PAGE_URL, 1, "loader-page"))
    }

    fn capture_image_frame(
        &mut self,
        context: &str,
        epoch: u64,
        deadline: u64,
        options: (bool, Option<usize>),
        region: Option<CaptureRegion>,
    ) -> Result<BrowserImageFrame, NavigationDriveError> {
        self.0
            .capture_image_frame(context, epoch, deadline, options, region)
    }

    fn expect_point_viewport(
        &mut self,
        viewport: Option<ImageViewport>,
    ) -> Result<(), NavigationDriveError> {
        self.0.expect_point_viewport(viewport);
        Ok(())
    }

    fn classify_point(
        &mut self,
        context: &str,
        position: BrowserClickPosition,
        epoch: u64,
        url: &str,
        deadline: u64,
    ) -> Result<Result<NonTypeClassificationRecord, ClassificationUnavailable>, NavigationDriveError>
    {
        self.0
            .classify_point(context, position, epoch, url, deadline)
    }

    fn click_point_classified(
        &mut self,
        context: &str,
        position: BrowserClickPosition,
        epoch: u64,
        url: &str,
        expected: &NonTypeClassificationRecord,
        deadline: u64,
        input_dispatched: &mut dyn FnMut(BrowserInputEvent),
    ) -> Result<BrowserClickOutcome, ClickDriveError> {
        self.0.click_point_classified(
            context,
            position,
            epoch,
            url,
            expected,
            deadline,
            input_dispatched,
        )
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

struct NoopCleanup;

impl SessionCleanup for NoopCleanup {
    fn after_reap(&mut self) -> Result<SessionCleanupOutcome, CleanupStage> {
        Ok(SessionCleanupOutcome::Complete)
    }
}

struct Fixture {
    plane: BrowserPlane,
    route: RouteIdentity,
    page: Arc<Mutex<Page>>,
}

impl Fixture {
    async fn new() -> Self {
        let mut route = RouteIdentity::from_accepted_bind(
            &subc_protocol::BindIdentity::new("test", "point-click"),
            &Some(subc_protocol::Principal::Direct),
            Some(&json!({"agentProjectId":"point-click-agent","sessionKind":"primary"})),
        );
        route.witness = DispatchWitness::armed();
        let page = Arc::new(Mutex::new(Page::default()));
        let sessions = BrowserSessions::default();
        let LaunchSlot::Acquired { .. } = sessions.acquire_launch_slot(&route.conversation_key)
        else {
            panic!("expected to acquire the launch slot");
        };
        // Replies are ready at once, so this only bounds a hang.
        let deadline_ms = 10_000;
        let clock = Arc::new(SystemClock::new());
        let config = BrowserConfig {
            executable_path: None,
            expected_identity: None,
            launch_handshake_deadline_ms: 100,
            termination_grace_period_ms: 100,
            browser_idle_timeout_ms: 30_000,
            browser_exit_observation_deadline_ms: 100,
            navigation_settle_deadline_ms: deadline_ms,
        };
        sessions
            .establish_ready(
                &route.conversation_key,
                route.profile_disposition,
                &config,
                clock.as_ref(),
                Box::new(Browser(CdpNavigationDriver::new(
                    PagePipe {
                        page: Arc::clone(&page),
                        reads: VecDeque::new(),
                    },
                    CdpTransport::new(),
                    CdpFrameDecoder::default(),
                ))),
                Box::new(NoopCleanup),
            )
            .expect("the acquired launch slot accepts a ready process");
        let grant = ActionGrant::new(
            "point-click-grant",
            1,
            route.conversation_key.clone(),
            Severity::new(4, true, true),
            ["https://requested.example.com"],
        )
        .with_disclosed_hazards([HazardClass::UnverifiedFormContents]);
        let plane = BrowserPlane::with_session_gate(sessions, clock, deadline_ms)
            .with_grants_installed(GrantStore::new([grant]));
        plane.open_context(route.clone()).await.unwrap();
        plane
            .same_document_url(&route, PAGE_URL, SameDocumentChange::ReplaceState)
            .await
            .unwrap();
        Self { plane, route, page }
    }

    async fn picture(&self, arguments: Value) -> String {
        let reply = self
            .plane
            .dispatch(&self.route, BrowserCapability::Screenshot, &arguments)
            .await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        reply["snapshot_id"].as_str().unwrap().to_owned()
    }

    async fn whole_and_part(&self) -> [String; 2] {
        let whole = self.picture(json!({})).await;
        let part = self
            .picture(json!({
                "snapshot_id": whole,
                "region": {"x":0,"y":0,"width":1,"height":1}
            }))
            .await;
        [whole, part]
    }

    async fn click(&self, snapshot_id: &str) -> Value {
        self.plane
            .dispatch(
                &self.route,
                BrowserCapability::ClickPoint,
                &json!({
                    "snapshot_id": snapshot_id,
                    "x_px": 0,
                    "y_px": 0,
                    "image_width_px": 1,
                    "image_height_px": 1,
                    "intent": "press the button in the picture",
                    "severity": {"tier": 2, "credential": false, "financial": false}
                }),
            )
            .await
    }

    async fn assert_refused_without_a_press(&self, snapshot_id: &str) {
        let refused = self.click(snapshot_id).await;
        assert_eq!(refused["outcome"], "stale_snapshot", "{refused}");
        assert_eq!(
            refused["detail"]["reason_code"], "viewport_transform_changed",
            "{refused}"
        );
        assert!(
            refused["remedy"]
                .as_str()
                .is_some_and(|remedy| remedy.contains("Take a new screenshot")),
            "{refused}"
        );
        assert_eq!(self.page.lock().unwrap().mouse_events, 0);
        assert_eq!(
            self.plane
                .snapshot_pin_count_for_test(&self.route, snapshot_id)
                .await,
            0
        );
    }
}

#[tokio::test]
async fn a_point_of_a_picture_is_refused_after_the_page_scrolled() {
    let fixture = Fixture::new().await;
    let pictures = fixture.whole_and_part().await;
    fixture.page.lock().unwrap().scrolled_to = 600.0;
    for picture in &pictures {
        fixture.assert_refused_without_a_press(picture).await;
    }

    // Back where the pictures were taken, both show the page as it is again.
    fixture.page.lock().unwrap().scrolled_to = 0.0;
    for (index, picture) in pictures.iter().enumerate() {
        let clicked = fixture.click(picture).await;
        assert_eq!(clicked["outcome"], "ok", "{clicked}");
        assert_eq!(fixture.page.lock().unwrap().mouse_events, 2 * (index + 1));
    }
}

#[tokio::test]
async fn a_scroll_between_the_check_of_a_point_and_its_press_stops_the_press() {
    // The position is read when the target is classified, when it is classified
    // again for the press, and once more right before the press.
    for reads in [1, 2] {
        let fixture = Fixture::new().await;
        let [whole, _] = fixture.whole_and_part().await;
        fixture.page.lock().unwrap().scroll_after_reads = Some(reads);
        fixture.assert_refused_without_a_press(&whole).await;
        assert_eq!(fixture.page.lock().unwrap().scroll_after_reads, None);
    }
}

#[tokio::test]
async fn press_guard_rechecks_the_picture_once_after_a_stopped_press() {
    for (receipts, outcome) in [
        (["stopped", "reached"], "ok"),
        (["stopped", "stopped"], "target_moved"),
    ] {
        let fixture = Fixture::new().await;
        let picture = fixture.picture(json!({})).await;
        fixture.page.lock().unwrap().guard_receipts = receipts.into();
        let reply = fixture.click(&picture).await;
        assert_eq!(reply["outcome"], outcome, "{reply}");
        assert_eq!(fixture.page.lock().unwrap().mouse_events, 4);
        if outcome == "target_moved" {
            assert_eq!(reply["detail"]["dispatched"], false, "{reply}");
            assert_eq!(
                reply["remedy"],
                crate::tool_result::refusal_text::TARGET_MOVED
            );
        }
    }
}

#[tokio::test]
async fn press_guard_does_not_repeat_input_the_frame_never_saw() {
    let fixture = Fixture::new().await;
    let picture = fixture.picture(json!({})).await;
    fixture
        .page
        .lock()
        .unwrap()
        .guard_receipts
        .push_back("unseen");
    let reply = fixture.click(&picture).await;
    assert_eq!(reply["outcome"], "dispatch_outcome_unknown", "{reply}");
    assert_eq!(reply["effect_status"], "effect_indeterminate", "{reply}");
    assert_eq!(fixture.page.lock().unwrap().mouse_events, 2);
}

#[tokio::test]
async fn press_guard_does_not_rebind_a_picture_to_an_equal_looking_control() {
    let fixture = Fixture::new().await;
    let picture = fixture.picture(json!({})).await;
    {
        let mut page = fixture.page.lock().unwrap();
        page.guard_receipts.push_back("stopped");
        page.different_hit_after_stop = true;
    }
    let reply = fixture.click(&picture).await;
    assert_eq!(reply["outcome"], "target_moved", "{reply}");
    assert_eq!(reply["detail"]["dispatched"], false, "{reply}");
    assert_eq!(fixture.page.lock().unwrap().mouse_events, 2);
}

#[tokio::test]
async fn press_guard_a_button_inserted_inside_the_body_after_the_last_look_gets_no_press() {
    let fixture = Fixture::new().await;
    fixture.page.lock().unwrap().bare_body = true;
    let picture = fixture.picture(json!({})).await;
    let reply = fixture.click(&picture).await;
    assert_eq!(reply["outcome"], "target_moved", "{reply}");
    assert_eq!(reply["detail"]["dispatched"], false, "{reply}");
    let page = fixture.page.lock().unwrap();
    assert!(
        page.armed_body,
        "the approved and seen nodes must both be the body"
    );
    assert_eq!(
        page.mouse_events, 2,
        "the now-stale picture cannot authorize another press"
    );
}
