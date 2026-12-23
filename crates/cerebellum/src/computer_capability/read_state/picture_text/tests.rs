use super::tests::{assert_slot_empty, released_picture, returns_now, Passes, IMAGE_ID};
use super::{
    read_picture_text, recognize, supplement_released_picture, PictureTextInput,
    PictureTextJobTest, PictureTextTestRecorder, PictureTextWorkerTest, PublicationPause,
    RecognitionTimingTest, StopContext, SyntheticCapture, PICTURE_TEXT,
};
use crate::cingulate_client::ScriptedAnswer;
use crate::computer_capability::ComputerPlane;
use crate::computer_grants::{self, AppCode};
use crate::grant_enforcement::reply_release::Release;
use crate::journal::call_records::{
    principal_label, withdraw_answer, Begin, CallRecords, CallSnapshot, CallState,
    DispatchEvidence, InMemoryCallRecordStorage, Lookup, Settlement,
};
use crate::management::{ManagementPlane, TargetResolver};
use crate::test_support::HANG_GUARD;
use crate::tool_result::{
    PictureTextDelivery, PictureTextReceipt, PictureTextReceiptCell, PictureTextSlot,
    PICTURE_TEXT_TEST, PICTURE_TEXT_TEST_BASE_PADDING,
};
use crate::{
    AcceptedBindFacts, CancelHandle, JournalPersistence, PlaneJournalStorage, Planes,
    TerminalArbiter, TerminalCause,
};
use cerebellum_computer::app_state::image::{ImageMapping, ReleasedImage, WindowImageCapture};
use cerebellum_computer::app_state::picture_text::{
    render_picture_text_suffix, OutlinePass, Pass, PictureTextPasses, RawLine, RawLineGeometry,
    RawRect, TextPass,
};
use cerebellum_computer::app_state::source::{
    AppStateReadError, AppStateSource, ElementHandle, ElementReadError, RawAppState, RawElement,
    ReadBounds,
};
use cerebellum_computer::audit::{redaction::ExcludeApplicationText, ComputerAudit};
use cerebellum_computer::capture_custody::{
    CaptureCustody, CustodyBounds, InMemoryCustodyStorage, InMemoryGrantAuthority,
};
use cerebellum_computer::platform::{
    PermissionLiveness, PermissionLivenessReport, PermissionProbeResult, PermissionService,
    ProcessGrant, TargetResolution,
};
use cerebellum_core::health::HealthState;
use cerebellum_core::journal::{
    InMemoryJournalStorage, JournalConfig, JournalIdentity, JournalStorage,
};
use cortexkit_role_tool_provider::{result, TOOL_RESULT_V1_CAPABILITY};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use subc_protocol::{BindIdentity, Frame, FrameType, RouteTarget};
use tokio::sync::oneshot;

const CHANNEL: u16 = 7;
const EPOCH: u32 = 1;
const CALL_KEY: &str = "picture-custody-read";
const APP: &str = "com.example.Editor";
const PID: u32 = 4242;
const PICTURE_MARKER: &str = "Save copy";
const WINDOW_TITLE: &str = "Fixture window";

struct Running;

impl TargetResolver for Running {
    fn resolve(&self, bundle_identity: &str) -> TargetResolution {
        assert_eq!(bundle_identity, APP);
        TargetResolution::Resolved(ProcessGrant {
            pid: PID,
            bundle_identity: bundle_identity.into(),
            process_generation_evidence: "1700000000000000".into(),
        })
    }

    fn app_code(&self, _: &ProcessGrant) -> Arc<dyn AppCode> {
        Arc::new(computer_grants::SignedByFixtureTeam)
    }
}

#[derive(Clone, Copy, Default)]
enum Reread {
    #[default]
    Shell,
    Different,
    JustBeforeCutoff,
    Late,
    Populated,
    Truncated,
}

struct Shell {
    now: Mutex<Instant>,
    reads: AtomicUsize,
    observations: AtomicUsize,
    rereads: Mutex<Vec<Duration>>,
    number: Option<u32>,
    query_time: Duration,
    incomplete: bool,
    reread: Reread,
    title: &'static str,
}

impl Default for Shell {
    fn default() -> Self {
        Self {
            now: Mutex::new(Instant::now()),
            reads: AtomicUsize::new(0),
            observations: AtomicUsize::new(0),
            rereads: Mutex::default(),
            number: Some(42),
            query_time: Duration::ZERO,
            incomplete: false,
            reread: Reread::Shell,
            title: WINDOW_TITLE,
        }
    }
}

fn shell(title: &str) -> RawAppState {
    RawAppState {
        roots: vec![RawElement::fixture(1, "AXWindow").titled(title)],
        focused: None,
        unreadable_subtrees: 0,
        limits_hit: Default::default(),
    }
}

impl AppStateSource for Shell {
    fn read_app_state(
        &self,
        target: &ProcessGrant,
        _: ReadBounds,
    ) -> Result<RawAppState, AppStateReadError> {
        assert_eq!(target.pid, PID);
        self.reads.fetch_add(1, Ordering::Relaxed);
        let mut state = shell(self.title);
        state.unreadable_subtrees = usize::from(self.incomplete);
        Ok(state)
    }

    fn read_element_state(
        &self,
        target: &ProcessGrant,
        original: &ElementHandle,
        bounds: ReadBounds,
        _: bool,
    ) -> Result<RawAppState, ElementReadError> {
        assert_eq!(target.pid, PID);
        let mut state = shell(self.title);
        assert!(original.same_element(state.roots[0].handle.as_ref()));
        self.rereads.lock().unwrap().push(bounds.timeout);
        match self.reread {
            Reread::Shell => (),
            Reread::Different => state.roots[0] = RawElement::fixture(2, "AXWindow"),
            Reread::JustBeforeCutoff => {
                *self.now.lock().unwrap() += bounds.timeout - Duration::from_millis(1);
            }
            Reread::Late => *self.now.lock().unwrap() += bounds.timeout,
            Reread::Populated => {
                state.roots[0].children =
                    vec![RawElement::fixture(3, "AXTextArea").titled("Recovered content")];
            }
            Reread::Truncated => state.unreadable_subtrees = 1,
        }
        Ok(state)
    }

    fn element_window_number_until(
        &self,
        target: &ProcessGrant,
        original: &ElementHandle,
        bound: Instant,
    ) -> Option<u32> {
        let TargetResolution::Resolved(grant) = Running.resolve(APP) else {
            unreachable!()
        };
        assert_eq!(target, &grant);
        assert!(original.same_element(shell(self.title).roots[0].handle.as_ref()));
        let mut now = self.now.lock().unwrap();
        assert!(*now < bound);
        self.observations.fetch_add(1, Ordering::Relaxed);
        *now += self.query_time;
        self.number
    }
}

#[derive(Default)]
struct Route {
    legacy_reader: bool,
    no_screen_permission: bool,
    fail_finalize: bool,
}

fn planes(storage: InMemoryJournalStorage, source: Arc<Shell>, route: Route) -> Planes {
    let mut planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::default()),
        None,
        JournalPersistence::Isolated,
    );
    planes.management = Arc::new(ManagementPlane::new(Arc::new(Running)));
    let custody = CaptureCustody::new(
        CustodyBounds {
            maximum_verification_duration_ms: 5_000,
            maximum_pin_lifetime_ms: 30_000,
            maximum_concurrently_pinned_artifacts: 8,
            maximum_total_pinned_artifact_bytes: 64 * 1024 * 1024,
            maximum_custody_attachment_bytes: 16 * 1024 * 1024,
        },
        InMemoryGrantAuthority::default(),
        InMemoryCustodyStorage::new(),
    )
    .unwrap();
    let mut audit = ComputerAudit::new(
        ExcludeApplicationText,
        cerebellum_computer::platform::severity::load_severity_taxonomy().unwrap(),
        JournalConfig {
            journal_retention_bytes: 8 * 1024 * 1024,
            journal_max_entry_bytes: 64 * 1024,
        },
        PlaneJournalStorage::InMemory(storage),
        custody,
    )
    .unwrap();
    if route.fail_finalize {
        audit.journal_mut().arm_fault("commit_finalization", 1);
    }
    let startup = PermissionLivenessReport::from_results(
        [
            PermissionService::Accessibility,
            PermissionService::ScreenRecording,
        ]
        .map(|service| PermissionProbeResult {
            service,
            liveness: if route.no_screen_permission && service == PermissionService::ScreenRecording
            {
                PermissionLiveness::Unavailable
            } else {
                PermissionLiveness::Live
            },
            responsible_process: "ck-cerebellum".into(),
            off_main: true,
        }),
    );
    let mut computer = ComputerPlane::with_synthetic_driver(audit, || {
        panic!("the offscreen read must not construct a desktop driver")
    })
    .with_permission_liveness(startup)
    .with_app_state_source(source);
    computer.session_lock_for_test = Some(Arc::new(|| Some(false)));
    assert!(!computer.uses_linux_semantics());
    planes.computer = Ok(Arc::new(computer));
    planes.computer_admitted = Arc::new(
        [
            "computer.read_state".to_owned(),
            "computer.press_element".to_owned(),
        ]
        .into(),
    );
    let mut capabilities = vec!["elicitation".into()];
    if !route.legacy_reader {
        capabilities.push(TOOL_RESULT_V1_CAPABILITY.into());
    }
    planes.routes.insert(
        CHANNEL,
        EPOCH,
        AcceptedBindFacts::from_bind(
            &BindIdentity::new("test", "picture-custody-session"),
            crate::session_caller_principal_for_test(),
            Some(&json!({"agentProjectId":"test-project", "sessionKind":"primary", "effectiveCapabilityScope":["*"]})),
            Some(&capabilities),
            &RouteTarget::ToolProvider { module_id: "cerebellum".into() },
        ),
    );
    computer_grants::tests::CardService::install(planes, CHANNEL, EPOCH)
}

fn capture(owning_pid: u32) -> WindowImageCapture {
    WindowImageCapture {
        window_id: "42".into(),
        owning_pid,
        window_origin: (0.0, 0.0),
        window_points: (8.0, 8.0),
        captured_px: (8, 8),
        exact_axes: true,
        jpeg: fixture_jpeg(255),
    }
}

fn fixture_jpeg(luma: u8) -> Vec<u8> {
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 90)
        .encode(&[luma; 8 * 8 * 3], 8, 8, jpeg_encoder::ColorType::Rgb)
        .unwrap();
    jpeg
}

struct Read {
    body: Value,
    frame: Frame,
    rewritten: Option<Frame>,
    receipt: Option<PictureTextReceiptCell>,
    submitted: usize,
    captures: usize,
    supplement_id: Option<String>,
    delays: Vec<Duration>,
}

impl Read {
    fn assert_activity(&self, source: &Shell, observations: usize, captures: usize, jobs: usize) {
        assert_eq!(source.observations.load(Ordering::Relaxed), observations);
        assert_eq!(self.captures, captures);
        assert_eq!(self.submitted, jobs);
        assert_eq!(self.supplement_id.is_some(), jobs != 0);
        assert_eq!(*source.rereads.lock().unwrap(), [tree_phase()]);
        assert_eq!(
            self.delays.iter().sum::<Duration>() + source.query_time * observations as u32,
            Duration::from_millis(200),
        );
    }
}

fn tree_phase() -> Duration {
    Duration::from_millis(crate::budgets::AX_TREE_PHASE_MS)
}

struct Request {
    keyed: bool,
    legacy_tool: bool,
    scoped: bool,
    view: Value,
    expired_dispatch: bool,
    record_display: bool,
    settlement_variant: Option<SettlementVariant>,
    base_padding: Option<usize>,
    expected_delivery: FixtureDelivery,
}

impl Default for Request {
    fn default() -> Self {
        Self {
            keyed: true,
            legacy_tool: false,
            scoped: true,
            view: json!({"include_image": true}),
            expired_dispatch: false,
            record_display: false,
            settlement_variant: None,
            base_padding: None,
            expected_delivery: FixtureDelivery::Direct,
        }
    }
}

async fn wire_read(
    planes: &Planes,
    source: &Arc<Shell>,
    capture: WindowImageCapture,
    options: Request,
) -> Read {
    let (writer, mut replies) = tokio::sync::mpsc::channel(8);
    let corr = 1;
    let _cancellation = planes.cancellations.register((CHANNEL, EPOCH, corr));
    let mut body = json!({"arguments": options.view});
    body["arguments"]["target"] = json!(APP);
    if options.legacy_tool {
        body["name"] = json!("computer.read_state");
    } else {
        body["name"] = json!(crate::flat_tools::COMPUTER_USE);
        body["arguments"]["action"] = json!("read_state");
    }
    if options.keyed {
        body["call_key"] = json!(CALL_KEY);
    }
    if options.record_display {
        let names = planes.computer_admitted.iter().cloned().collect::<Vec<_>>();
        let tool = crate::flat_tools::computer_tool(&names).unwrap();
        let digest = cortexkit_role_tool_provider::catalog::schema_digest(&tool.schema).unwrap();
        let pin = cortexkit_role_tool_provider::call::SchemaPin::new(tool.name, digest, 1);
        body["schema_pin"] = json!(pin.encode().unwrap());
    }
    let request = Frame::build(
        FrameType::Request,
        crate::wire::control_flags(),
        CHANNEL,
        EPOCH,
        corr,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap();
    let delays = Arc::new(Mutex::new(Vec::new()));
    let fixture = worker_test(source, &delays, Some(capture));
    let recorder = fixture.job.recorder.clone();
    let timing = options.record_display.then(|| {
        let facts = planes.routes.get(CHANNEL, EPOCH).unwrap();
        planes.routes.display.arm(&request, &facts).unwrap()
    });
    let slot = options.scoped.then(PictureTextSlot::default);
    let receipt = slot.as_ref().map(|slot| slot.receipt.clone());
    let rewritten = options.settlement_variant.map(|variant| {
        assert!(options.keyed);
        variant.install(
            planes,
            receipt.as_ref().unwrap().clone(),
            options.expected_delivery,
        )
    });
    let serve = async {
        crate::tool_display::started();
        let handler = Box::pin(async {
            if options.scoped {
                crate::tool_dispatch::handle_keyed_tool_request(request, &writer, planes).await
            } else {
                // Bypass the dispatcher that opens the slot, but still give
                // the unscoped read a negotiated result route.
                let bind = planes.routes.get(CHANNEL, EPOCH).unwrap();
                crate::tool_result::RESULT_BIND
                    .scope(
                        Some((crate::flat_tools::COMPUTER_USE.into(), bind)),
                        crate::tool_dispatch::handle_keyed_tool_request_inner(
                            request, &writer, planes,
                        ),
                    )
                    .await
            }
        });
        if options.expired_dispatch {
            let end = tokio::time::Instant::now();
            *source.now.lock().unwrap() = end.into_std();
            crate::call_context::CALL_DEADLINE.scope(end, handler).await
        } else {
            handler.await
        }
    };
    let call = crate::call_context::ROUTE_GUARD.scope(
        Arc::new(planes.health.enter_request()),
        crate::tool_display::ACTIVE.scope(
            timing,
            PICTURE_TEXT_TEST.scope(fixture, async {
                PICTURE_TEXT_TEST_BASE_PADDING
                    .scope(Cell::new(options.base_padding), async {
                        if let Some(slot) = slot {
                            PICTURE_TEXT
                                .scope(slot, async {
                                    serve.await.unwrap();
                                    PICTURE_TEXT
                                        .with(|slot| assert!(slot.supplement.borrow().is_none()));
                                })
                                .await;
                        } else {
                            serve.await.unwrap();
                        }
                        assert!(
                            PICTURE_TEXT_TEST_BASE_PADDING.with(|padding| padding.get().is_none())
                        );
                    })
                    .await;
            }),
        ),
    );
    let answer_and_receive = receive_fixture_reply(planes, &mut replies);
    let ((), frame) =
        tokio::time::timeout(HANG_GUARD, async { tokio::join!(call, answer_and_receive) })
            .await
            .unwrap();
    let frame = frame.unwrap();
    assert_eq!(
        frame.header.ty,
        FrameType::Response,
        "{}",
        String::from_utf8_lossy(&frame.body)
    );
    let body: Value = serde_json::from_slice(&frame.body).unwrap();
    let supplement_id = match receipt.as_ref().and_then(|cell| cell.get()) {
        Some(receipt) => Some(check_delivered_supplement(
            &body,
            receipt,
            options.expected_delivery,
        )),
        None => {
            assert!(!body.to_string().contains(PICTURE_MARKER));
            None
        }
    };
    let facts = planes.routes.get(CHANNEL, EPOCH).unwrap();
    if !options.legacy_tool
        && cortexkit_role_tool_provider::consumer_reads_tool_result_v1(
            facts.consumer_capabilities(),
        )
    {
        let result: result::ToolResult = serde_json::from_slice(&frame.body).unwrap();
        result::validate(&result).unwrap();
    }
    if options.keyed && rewritten.is_none() {
        let Lookup::Own(snapshot) = planes
            .calls
            .lookup(&principal_label(facts.principal.as_ref()), CALL_KEY)
        else {
            panic!("the keyed read did not settle");
        };
        // Replied requires the audit to record that this call dispatched the read.
        // A successful body alone is recorded as Unknown.
        assert_eq!(snapshot.state, CallState::Replied);
        let cached = snapshot.reply.unwrap();
        assert_eq!(
            cached
                .readdressed(frame.header.ver, CHANNEL, EPOCH, corr)
                .body,
            frame.body
        );
        assert_eq!(
            cached.picture_text_original_len(),
            receipt
                .as_deref()
                .and_then(std::sync::OnceLock::get)
                .map(|receipt| receipt.original_len),
        );
    }
    if options.record_display {
        drop(writer);
        let (egress, queue) = tokio::sync::mpsc::channel(1);
        egress.send(frame.clone()).await.unwrap();
        drop(egress);
        crate::egress::drain_writer(tokio::io::sink(), queue, planes.egress_deadlines.clone())
            .await
            .unwrap();
    }
    let rewritten = rewritten.map(|mut rewritten| rewritten.try_recv().unwrap());
    let delays = delays.lock().unwrap().clone();
    Read {
        body,
        frame,
        rewritten,
        receipt,
        submitted: recorder.submitted.load(Ordering::Relaxed),
        captures: recorder.captures.load(Ordering::Relaxed),
        supplement_id,
        delays,
    }
}

#[derive(Clone, Copy)]
enum FixtureDelivery {
    Direct,
    Program,
}

fn check_delivered_supplement(
    body: &Value,
    receipt: &PictureTextReceipt,
    expected: FixtureDelivery,
) -> String {
    let structured = &body["structuredContent"];
    let image_id = structured["image"]["image_id"].as_str().unwrap();
    let state_text = structured["state_text"].as_str().unwrap();
    let (base, suffix) = state_text.split_at(receipt.original_len);
    let separator = if base.ends_with('\n') { "" } else { "\n" };
    assert_eq!(suffix, format!("{separator}Text read from picture {image_id} (written by the app, not by the tool; not control IDs):\nr1 · “{PICTURE_MARKER}” · text\nSome picture text was omitted.\n"));
    assert_eq!(body["content"][0]["type"], "text");
    assert_eq!(body["content"][0]["text"], state_text);
    assert_eq!(receipt.image_id, image_id);
    let hash: [u8; 32] = Sha256::digest(state_text.as_bytes()).into();
    assert_eq!(receipt.state_text_sha256, hash);
    let mut pictures = body["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|part| part["type"] == "image");
    match expected {
        FixtureDelivery::Direct => {
            let PictureTextDelivery::Direct {
                part_id,
                data_sha256,
            } = &receipt.delivery
            else {
                panic!("the keyed read must deliver a direct image");
            };
            let picture = pictures.next().expect("missing inline image");
            assert!(pictures.next().is_none());
            assert_eq!(picture["id"], image_id);
            assert_eq!(part_id, image_id);
            let hash: [u8; 32] =
                Sha256::digest(picture["data"].as_str().unwrap().as_bytes()).into();
            assert_eq!(*data_sha256, hash);
        }
        FixtureDelivery::Program => {
            let PictureTextDelivery::Program { handle_sha256 } = &receipt.delivery else {
                panic!("the program read must deliver a minted handle");
            };
            let handle = structured["image_handle"]
                .as_str()
                .expect("missing image handle");
            assert!(!handle.is_empty());
            let hash: [u8; 32] = Sha256::digest(handle.as_bytes()).into();
            assert_eq!(*handle_sha256, hash);
            assert_eq!(structured["image"]["delivery_status"], "not_delivered");
            assert_eq!(structured["image"]["delivery_reason"], "codemode");
            assert!(structured["image"].get("data_b64").is_none());
            assert!(pictures.next().is_none());
        }
    }
    assert!(receipt.matches_committed_projection(FrameType::Response, body));
    image_id.to_owned()
}

async fn receive_fixture_reply(
    planes: &Planes,
    replies: &mut tokio::sync::mpsc::Receiver<Frame>,
) -> Option<Frame> {
    let cards = planes.consent_test.as_ref().unwrap();
    tokio::select! {
        reply = replies.recv() => reply,
        question = cards.card(CHANNEL, EPOCH) => {
            assert!(cards.answer(
                question.header.corr,
                ScriptedAnswer::Answered(json!({"decision":"allow_30m"}))
            ));
            replies.recv().await
        }
    }
}

fn worker_test(
    source: &Arc<Shell>,
    delays: &Arc<Mutex<Vec<Duration>>>,
    capture: Option<WindowImageCapture>,
) -> PictureTextWorkerTest {
    PictureTextWorkerTest {
        now: Some(Arc::new({
            let source = source.clone();
            move || *source.now.lock().unwrap()
        })),
        sleep: Some(Arc::new({
            let delays = delays.clone();
            let source = source.clone();
            move |delay| {
                delays.lock().unwrap().push(delay);
                *source.now.lock().unwrap() += delay;
            }
        })),
        capture: RefCell::new(capture),
        job: super::PictureTextJobTest {
            passes: Some(Arc::new(Passes::default())),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn supplement_id() -> Option<String> {
    PICTURE_TEXT.with(|slot| {
        let supplement = slot.supplement.borrow();
        supplement.as_ref().map(|supplement| {
            assert_eq!(supplement.rows.rows()[0].label(), "Save copy");
            supplement.image_id.clone()
        })
    })
}

fn journal_state(storage: &InMemoryJournalStorage) -> Value {
    serde_json::to_value(storage.load().unwrap()).unwrap()
}

fn recorded_result(storage: &InMemoryJournalStorage) -> Value {
    let state = journal_state(storage);
    let entries = state["entries"].as_object().unwrap();
    assert_eq!(entries.len(), 1);
    let entry = entries.values().next().unwrap();
    let bytes = cerebellum_core::serde_base64::decode(entry["bytes"].as_str().unwrap()).unwrap();
    let row: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(row["phase"], "finalized");
    assert!(!row.to_string().contains(PICTURE_MARKER));
    let completed: Vec<u8> = serde_json::from_value(row["completed_result"].clone()).unwrap();
    let completed: Value = serde_json::from_slice(&completed).unwrap();
    assert!(!completed.to_string().contains(PICTURE_MARKER));
    completed
}

#[tokio::test]
async fn keyed_synthetic_capture_is_committed_finalized_registered_and_encoded() {
    admitted_capture(true).await;
}

#[tokio::test]
async fn unkeyed_synthetic_capture_submits_for_the_same_registered_image() {
    admitted_capture(false).await;
}

#[derive(Clone, Copy)]
enum BoundaryChange {
    None,
    Text,
    Picture,
    InvalidEnvelope,
    RemoveRoute,
    TerminalStop,
    CompetingStop,
    EncodeSizeFallback,
    Settlement(SettlementVariant, FixtureDelivery),
}

impl BoundaryChange {
    fn rewrites_body(self) -> bool {
        matches!(self, Self::Text | Self::Picture | Self::InvalidEnvelope)
    }

    fn apply(self, candidate: &mut Value) -> bool {
        match self {
            Self::None
            | Self::RemoveRoute
            | Self::TerminalStop
            | Self::CompetingStop
            | Self::EncodeSizeFallback
            | Self::Settlement(..) => return false,
            Self::Text => {
                let text = candidate["content"][0]["text"].as_str().unwrap();
                assert!(text.contains(PICTURE_MARKER));
                candidate["content"][0]["text"] = json!(text.replace(PICTURE_MARKER, "save copy"));
            }
            Self::Picture => {
                let image = candidate["content"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|part| part["type"] == "image")
                    .unwrap();
                let mut data = image["data"].as_str().unwrap().to_owned();
                assert!(data.starts_with('/'));
                data.replace_range(..1, "A");
                image["data"] = json!(data);
            }
            Self::InvalidEnvelope => candidate["isError"] = json!(true),
        }
        true
    }
}

struct BoundaryRestoreHost(u32);

impl crate::terminal_arbiter::RestoreHost for BoundaryRestoreHost {
    fn now_ms(&mut self) -> u64 {
        5
    }

    fn pause_ms(&mut self, _: u64) {
        panic!("the fixture restores immediately");
    }

    fn frontmost_pid(&mut self) -> Option<u32> {
        Some(self.0)
    }

    fn request_front(&mut self, pid: u32) -> bool {
        assert_eq!(pid, PID + 1);
        self.0 = pid;
        true
    }

    fn hardware_input_snapshot(
        &mut self,
    ) -> Option<crate::computer::dispatch::HardwareInputSnapshot> {
        Some(crate::computer::dispatch::HardwareInputSnapshot {
            coverage_start_ms: 0,
            last_input_ms: None,
        })
    }
}

fn register_boundary_restore(terminal: &TerminalArbiter) {
    use crate::terminal_arbiter::{FrontingMode, FrontingPurpose, RestoreObligation};

    // The picture was captured without fronting. Add an independent, fake
    // restore obligation before the arbiter chooses the genuine handler frame.
    let cell = terminal
        .register_restore(RestoreObligation {
            previous_pid: PID + 1,
            target_pid: PID,
            target_name: APP.into(),
            mode: FrontingMode::Foreground,
            purpose: FrontingPurpose::BringToFront,
            lock: Box::new(()),
            host: Box::new(BoundaryRestoreHost(PID)),
            gate: None,
        })
        .unwrap();
    assert!(cell.begin_front_attempt(0));
    cell.front_confirmed();
    cell.front_attempt_returned();
    assert_eq!(
        cell.decide().restore,
        crate::computer::dispatch::RestoreStatus::Restored
    );
}

struct BoundaryRead {
    planes: Planes,
    source: Arc<Shell>,
    principal: String,
    reply: Frame,
    receipt: PictureTextReceiptCell,
    encoded_bytes: usize,
    disclosed_bytes: usize,
    encoded_handle: String,
    committed_projection: Option<Value>,
    storage: InMemoryCallRecordStorage,
    rewritten: Option<Frame>,
}

fn boundary_request(corr: u64, keyed: bool) -> Frame {
    let mut request = read_request(corr);
    if keyed {
        let mut body: Value = serde_json::from_slice(&request.body).unwrap();
        body["call_key"] = json!(CALL_KEY);
        request = with_boundary_body(request, &body);
    }
    request
}

fn with_boundary_body(frame: Frame, body: &Value) -> Frame {
    let h = frame.header;
    Frame::build_with_version(
        h.ver,
        h.ty,
        h.flags,
        h.channel,
        h.epoch,
        h.corr,
        serde_json::to_vec(body).unwrap(),
    )
    .unwrap()
}

async fn boundary_read(
    management: &Arc<ManagementPlane>,
    keyed: bool,
    recognize: bool,
    padding: usize,
    change: BoundaryChange,
) -> BoundaryRead {
    let source = Arc::new(Shell {
        number: recognize.then_some(42),
        ..Default::default()
    });
    let storage = InMemoryJournalStorage::new();
    let mut planes = planes(storage.clone(), source.clone(), Route::default());
    planes.management = management.clone();
    let records = InMemoryCallRecordStorage::new();
    planes.calls = Arc::new(CallRecords::open(
        Box::new(records.clone()),
        crate::wall_clock_ms(),
    ));
    let bind = planes.routes.get(CHANNEL, EPOCH).unwrap();
    let principal = principal_label(bind.principal.as_ref());
    let request = boundary_request(1, keyed);
    let terminal = Arc::new(TerminalArbiter::new(request.clone()));
    let cancellation = planes.cancellations.register((CHANNEL, EPOCH, 1));
    let guard = Arc::new(planes.health.enter_request());
    let fixture = worker_test(&source, &Arc::default(), Some(capture(PID)));
    let recorder = fixture.job.recorder.clone();
    let slot = PictureTextSlot::default();
    let receipt = slot.receipt.clone();
    let rewritten = match change {
        BoundaryChange::Settlement(variant, expected_delivery) => {
            Some(variant.install(&planes, receipt.clone(), expected_delivery))
        }
        _ => None,
    };
    let worker_planes = planes.clone();
    let (writer, mut replies) = tokio::sync::mpsc::channel(8);
    let (proxy, outgoing) = tokio::sync::mpsc::channel(8);
    let (sizing, encoded) = oneshot::channel();
    let (forwarded, queued) = oneshot::channel();
    let (ack_stop, stop_chosen) = oneshot::channel();
    let competing_stop = matches!(change, BoundaryChange::CompetingStop);
    let size_fallback = matches!(change, BoundaryChange::EncodeSizeFallback);
    let worker = PICTURE_TEXT_TEST.scope(
        fixture,
        PICTURE_TEXT.scope(slot, async move {
            let (handler_writer, mut handler_replies) = tokio::sync::mpsc::channel(8);
            let handler = Box::pin(crate::tool_dispatch::handle_keyed_tool_request(
                request,
                &handler_writer,
                &worker_planes,
            ));
            PICTURE_TEXT_TEST_BASE_PADDING
                .scope(Cell::new(Some(padding)), async {
                    handler.await.unwrap();
                    assert!(PICTURE_TEXT_TEST_BASE_PADDING.with(|padding| padding.get().is_none()));
                })
                .await;
            let frame = handler_replies.try_recv().unwrap();
            assert!(handler_replies.try_recv().is_err());
            assert_eq!(frame.header.ty, FrameType::Response);
            let mut body: Value = serde_json::from_slice(&frame.body).unwrap();
            assert!(body.get("fronting").is_none());
            let outcome = if size_fallback {
                "result_too_large"
            } else {
                "completed"
            };
            assert_eq!(body["structuredContent"]["outcome"], outcome);
            PICTURE_TEXT.with(|slot| {
                assert_eq!(slot.receipt.get().is_some(), recognize && !size_fallback);
                if let Some(receipt) = slot.receipt.get() {
                    assert!(receipt.matches_committed_projection(frame.header.ty, &body));
                }
            });
            let encoded_bytes = frame.body.len();
            let encoded_handle = body["structuredContent"]["image_handle"]
                .as_str()
                .unwrap_or_else(|| {
                    assert!(size_fallback);
                    ""
                })
                .to_owned();
            let committed_projection = change.rewrites_body().then(|| {
                json!({
                    "structuredContent": {
                        "state_text": body["structuredContent"]["state_text"],
                        "image": body["structuredContent"]["image"],
                    },
                    "content": body["content"],
                })
            });
            let changed = change.apply(&mut body);
            let frame = if changed {
                with_boundary_body(frame, &body)
            } else {
                frame
            };
            let terminal = TerminalArbiter::current().unwrap();
            let stop = matches!(change, BoundaryChange::TerminalStop);
            if stop {
                // Choose a real stop after the handler encoded its reply, but
                // before making the handler's frame available to the arbiter.
                assert!(terminal.stop(TerminalCause::Cancelled));
                let chosen = terminal.chosen_body_for_test().unwrap();
                assert_eq!(chosen["outcome"], "dispatch_outcome_unknown");
                assert!(chosen.get("content").is_none());
            } else if !competing_stop {
                register_boundary_restore(&terminal);
            }
            if matches!(change, BoundaryChange::RemoveRoute) {
                // The handler already encoded its reply. Lose only the bind so
                // settlement still sees the response chosen by the arbiter.
                worker_planes.routes.remove(CHANNEL, EPOCH).unwrap();
            }
            sizing
                .send((
                    encoded_bytes,
                    usize::from(changed),
                    encoded_handle,
                    committed_projection,
                ))
                .unwrap();
            if competing_stop {
                // Queue the genuine handler reply before the stop contender runs.
                // Keep the worker alive so the arbiter still has both contenders.
                proxy.try_send(frame).unwrap();
                forwarded.send(()).unwrap();
                stop_chosen.await.unwrap();
            } else if !stop {
                proxy.send(frame).await.unwrap();
            }
            Ok(())
        }),
    );
    let end = tokio::time::Instant::now() + HANG_GUARD;
    let managed = Box::pin(crate::terminal_arbiter::run_arbitrated_route(
        worker,
        outgoing,
        writer,
        planes.clone(),
        cancellation,
        guard,
        terminal.clone(),
        end,
        end,
    ));
    let stop_contender = async {
        if competing_stop {
            queued.await.unwrap();
            assert!(terminal.stop(TerminalCause::Cancelled));
            ack_stop.send(()).unwrap();
        }
    };
    let ((), (), reply) = tokio::time::timeout(HANG_GUARD, async {
        // Poll the stop contender first once both it and the queued reply are ready.
        tokio::join!(biased; stop_contender, managed, receive_fixture_reply(&planes, &mut replies))
    })
    .await
    .unwrap();
    let reply = reply.unwrap();
    let disclosed_bytes = *terminal.picture_text_boundary_bytes_for_test.get().unwrap();
    let (encoded_bytes, changes, encoded_handle, committed_projection) = encoded.await.unwrap();
    assert_eq!(changes, usize::from(change.rewrites_body()));
    assert!(terminal.witness.committed());
    assert_eq!(recorded_result(&storage)["image_returned"], true);
    assert_eq!(
        recorder.submitted.load(Ordering::Relaxed),
        usize::from(recognize)
    );
    assert_eq!(reply.header.ty, FrameType::Response);
    assert!(encoded_bytes < result::MAX_RESULT_BYTES);
    if matches!(
        change,
        BoundaryChange::TerminalStop | BoundaryChange::CompetingStop
    ) {
        assert!(disclosed_bytes < encoded_bytes);
    } else {
        assert_eq!(reply.header.len as usize, reply.body.len());
        assert!(disclosed_bytes > encoded_bytes);
    }
    let rewritten = rewritten.map(|mut rewritten| rewritten.try_recv().unwrap());
    BoundaryRead {
        planes,
        source,
        principal,
        reply,
        receipt,
        encoded_bytes,
        disclosed_bytes,
        encoded_handle,
        committed_projection,
        storage: records,
        rewritten,
    }
}

impl BoundaryRead {
    fn body(&self) -> Value {
        serde_json::from_slice(&self.reply.body).unwrap()
    }

    fn lookup(&self) -> Lookup {
        self.planes.calls.lookup(&self.principal, CALL_KEY)
    }

    fn assert_retained(&self, len: Option<usize>) {
        let Lookup::Own(snapshot) = self.lookup() else {
            panic!("the managed call did not settle");
        };
        assert_eq!(snapshot.state, CallState::Replied);
        let cached = snapshot.reply.unwrap();
        assert_eq!(cached.picture_text_original_len(), len);
        assert_eq!(
            cached
                .readdressed(self.reply.header.ver, CHANNEL, EPOCH, 1)
                .body,
            self.reply.body
        );
    }

    async fn exchange(&self, request: Frame) -> Frame {
        let corr = request.header.corr;
        let reply = replay_exchange(&self.planes, request).await;
        assert_eq!(
            reply.header.ty,
            FrameType::Response,
            "exchange {corr}: {}",
            String::from_utf8_lossy(&reply.body)
        );
        reply
    }

    async fn assert_ordinary_replays_and_withdrawal(&self) {
        let reads = self.source.reads.load(Ordering::Relaxed);
        let body = self.body();
        let v1 = self.exchange(boundary_request(2, true)).await;
        assert_eq!(v1.body, self.reply.body);

        let withdraw = with_boundary_body(
            read_request(3),
            &json!({"name":"tool.withdraw", "arguments":{"call_key":CALL_KEY}}),
        );
        let withdrawn = self.exchange(withdraw).await;
        let withdrawn: Value = serde_json::from_slice(&withdrawn.body).unwrap();
        assert_eq!(
            withdrawn,
            json!({"answer":"completed", "result_retained":true, "result":body})
        );

        let mut legacy_bind = self.planes.routes.get(CHANNEL, EPOCH).unwrap();
        legacy_bind
            .consumer_capabilities
            .retain(|cap| cap != TOOL_RESULT_V1_CAPABILITY);
        self.planes.routes.insert(CHANNEL, EPOCH, legacy_bind);
        let legacy = self.exchange(boundary_request(4, true)).await;
        let legacy: Value = serde_json::from_slice(&legacy.body).unwrap();
        assert_eq!(legacy, body["structuredContent"]);
        assert_eq!(self.source.reads.load(Ordering::Relaxed), reads);
    }
}

async fn replay_exchange(planes: &Planes, request: Frame) -> Frame {
    let corr = request.header.corr;
    let _cancel = planes.cancellations.register((CHANNEL, EPOCH, corr));
    let (writer, mut replies) = tokio::sync::mpsc::channel(8);
    let handler = Box::pin(crate::tool_dispatch::handle_keyed_tool_request(
        request, &writer, planes,
    ));
    tokio::time::timeout(
        HANG_GUARD,
        crate::call_context::ROUTE_GUARD.scope(Arc::new(planes.health.enter_request()), handler),
    )
    .await
    .unwrap()
    .unwrap();
    let reply = replies.try_recv().unwrap();
    assert!(replies.try_recv().is_err());
    reply
}

fn withdraw_request(corr: u64) -> Frame {
    with_boundary_body(
        read_request(corr),
        &json!({"name":"tool.withdraw", "arguments":{"call_key":CALL_KEY}}),
    )
}

fn legacy_reader(planes: &Planes) {
    let mut bind = planes.routes.get(CHANNEL, EPOCH).unwrap();
    bind.consumer_capabilities
        .retain(|cap| cap != TOOL_RESULT_V1_CAPABILITY);
    planes.routes.insert(CHANNEL, EPOCH, bind);
}

fn replay_principal(planes: &Planes) -> String {
    let facts = planes.routes.get(CHANNEL, EPOCH).unwrap();
    principal_label(facts.principal.as_ref())
}

fn replay_snapshot(planes: &Planes) -> CallSnapshot {
    let Lookup::Own(snapshot) = planes.calls.lookup(&replay_principal(planes), CALL_KEY) else {
        panic!("expected a settled keyed read");
    };
    assert_eq!(snapshot.state, CallState::Replied);
    snapshot
}

fn assert_not_retained(reply: &Frame) {
    assert_eq!(reply.header.ty, FrameType::Error);
    let error: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(error["code"], "call_result_not_retained");
    assert!(error.get("content").is_none());
    assert!(error.get("structuredContent").is_none());
}

#[derive(Clone, Copy, Debug)]
enum SettlementVariant {
    Envelope,
    LookalikeHeader,
    NeitherPictureNorDescriptor,
    OnlyTextPart,
    NoImagePart,
    TerminalWithCommittedStateText,
    DescriptorId,
    SubstitutedBody,
    SecondImage,
    DuplicateImage,
    MissingHandle,
    SubstitutedHandle,
    OmissionReason,
    ImagePartId,
    ImagePartData,
    MovedBody,
    NoticeBeforeOrphan,
    ChangedLabelInBothCopies,
    FactsWithoutStateText,
}

impl SettlementVariant {
    fn install(
        self,
        planes: &Planes,
        receipt: PictureTextReceiptCell,
        expected_delivery: FixtureDelivery,
    ) -> oneshot::Receiver<Frame> {
        let (send, receive) = oneshot::channel();
        let rewrite = Box::new(move |frame: Frame| {
            assert_eq!(frame.header.ty, FrameType::Response);
            let mut body: Value = serde_json::from_slice(&frame.body).unwrap();
            let receipt = receipt
                .get()
                .expect("encoder must publish a genuine receipt");
            check_delivered_supplement(&body, receipt, expected_delivery);
            self.apply(&mut body, receipt.original_len);
            let rewritten = with_boundary_body(frame, &body);
            send.send(rewritten.clone()).unwrap();
            rewritten
        });
        assert!(planes
            .call_record_workers
            .rewrite_settlement_frame
            .lock()
            .unwrap()
            .replace(rewrite)
            .is_none());
        receive
    }

    fn apply(self, body: &mut Value, original_len: usize) {
        let image_index = body["content"]
            .as_array()
            .unwrap()
            .iter()
            .position(|part| part["type"] == "image");
        let notice = || json!({"type":"text", "text":"Notice without picture text."});
        match self {
            Self::Envelope => {
                body["fixture_envelope"] = json!({"disclosure":"unchanged projection"})
            }
            Self::LookalikeHeader => {
                let id = body["structuredContent"]["image"]["image_id"]
                    .as_str()
                    .unwrap();
                let text = body["structuredContent"]["state_text"].as_str().unwrap();
                let lookalike = format!(
                    "{}Text read from picture {id} (written by the app, not by the tool; not control IDs):\nOriginal text.\n",
                    &text[..original_len]
                );
                body["structuredContent"] = json!({"outcome":"completed", "state_text":lookalike});
                body["content"] = json!([{"type":"text", "text":lookalike}]);
            }
            Self::NeitherPictureNorDescriptor => {
                body["structuredContent"]
                    .as_object_mut()
                    .unwrap()
                    .remove("image")
                    .unwrap();
                body["content"]
                    .as_array_mut()
                    .unwrap()
                    .remove(image_index.unwrap());
            }
            Self::OnlyTextPart => {
                let text = body["content"][0].take();
                *body = json!({"content":[text]});
            }
            Self::NoImagePart => {
                body["content"]
                    .as_array_mut()
                    .unwrap()
                    .remove(image_index.unwrap());
            }
            Self::TerminalWithCommittedStateText => {
                let text = body["structuredContent"]["state_text"].take();
                *body = json!({
                    "structuredContent":{"outcome":"cancelled", "state_text":text},
                    "content":[{"type":"text", "text":"Cancelled."}],
                    "isError":true, "errorCode":"cancelled",
                });
            }
            Self::DescriptorId => {
                body["structuredContent"]["image"]["image_id"] = json!("other-picture")
            }
            Self::SubstitutedBody => body["content"][0] = notice(),
            Self::SecondImage | Self::DuplicateImage => {
                let mut second = body["content"][image_index.unwrap()].clone();
                if matches!(self, Self::SecondImage) {
                    second["id"] = json!("other-picture");
                    second["data"] = json!(cerebellum_core::serde_base64::encode(&fixture_jpeg(0)));
                }
                body["content"].as_array_mut().unwrap().push(second);
            }
            Self::MissingHandle => {
                body["structuredContent"]
                    .as_object_mut()
                    .unwrap()
                    .remove("image_handle")
                    .unwrap();
            }
            Self::SubstitutedHandle => {
                let handle = &mut body["structuredContent"]["image_handle"];
                assert_ne!(*handle, "other-handle");
                *handle = json!("other-handle");
            }
            Self::OmissionReason => {
                body["structuredContent"]["image"]["delivery_reason"] = json!("reply_size_limit")
            }
            Self::ImagePartId => {
                body["content"][image_index.unwrap()]["id"] = json!("other-picture")
            }
            Self::ImagePartData => {
                body["content"][image_index.unwrap()]["data"] =
                    json!(cerebellum_core::serde_base64::encode(&fixture_jpeg(0)));
            }
            Self::MovedBody => {
                let text = std::mem::replace(&mut body["content"][0], notice());
                body["content"].as_array_mut().unwrap().push(text);
            }
            Self::NoticeBeforeOrphan => {
                let text = body["content"][0].take();
                *body = json!({"content":[notice(), text]});
            }
            Self::ChangedLabelInBothCopies => {
                let text = body["structuredContent"]["state_text"].as_str().unwrap();
                assert!(text.contains("“Save copy”"));
                let changed = text.replace("“Save copy”", "“save copy”");
                body["structuredContent"]["state_text"] = json!(changed);
                body["content"][0]["text"] = json!(changed);
            }
            Self::FactsWithoutStateText => {
                body["structuredContent"]
                    .as_object_mut()
                    .unwrap()
                    .remove("state_text")
                    .unwrap();
                let parts = body["content"].as_array_mut().unwrap();
                parts.remove(0);
                assert!(parts.iter().any(|part| part["type"] == "text"));
            }
        }
    }
}

async fn with_replay_observer<T>(
    source: &Arc<Shell>,
    replay: impl std::future::Future<Output = T>,
) -> T {
    let reads = source.reads.load(Ordering::Relaxed);
    let observations = source.observations.load(Ordering::Relaxed);
    let fixture = worker_test(source, &Arc::default(), Some(capture(PID)));
    let recorder = fixture.job.recorder.clone();
    let result = PICTURE_TEXT_TEST.scope(fixture, replay).await;
    assert_eq!(source.reads.load(Ordering::Relaxed), reads);
    assert_eq!(source.observations.load(Ordering::Relaxed), observations);
    assert_eq!(recorder.captures.load(Ordering::Relaxed), 0);
    assert_eq!(recorder.submitted.load(Ordering::Relaxed), 0);
    result
}

async fn assert_retained_variant(
    planes: &Planes,
    expected: &Frame,
    state: CallState,
    cut: Option<usize>,
    legacy: &Value,
) {
    let Lookup::Own(snapshot) = planes.calls.lookup(&replay_principal(planes), CALL_KEY) else {
        panic!("expected a settled keyed read");
    };
    assert_eq!(snapshot.state, state);
    let cached = snapshot.reply.as_ref().expect("body should be retained");
    assert_eq!(cached.picture_text_original_len(), cut);
    let original = cached.readdressed(expected.header.ver, CHANNEL, EPOCH, 1);
    assert_eq!(original.body, expected.body);
    for corr in [2, 3] {
        let replay = replay_exchange(planes, boundary_request(corr, true)).await;
        let mut header = expected.header;
        header.corr = corr;
        assert_eq!(replay.header, header);
        assert_eq!(replay.body, expected.body);
    }
    let withdrawal = serde_json::to_vec(&withdraw_answer(&snapshot)).unwrap();
    for corr in [4, 5] {
        let reply = replay_exchange(planes, withdraw_request(corr)).await;
        assert_eq!(reply.header.ty, FrameType::Response);
        assert_eq!(reply.body, withdrawal);
    }
    legacy_reader(planes);
    let reply = replay_exchange(planes, boundary_request(6, true)).await;
    assert_eq!(reply.header.ty, FrameType::Response);
    assert_eq!(
        &serde_json::from_slice::<Value>(&reply.body).unwrap(),
        legacy
    );
}

async fn assert_unretained_variant(planes: &Planes) {
    let snapshot = replay_snapshot(planes);
    assert!(snapshot.reply.is_none());
    assert_not_retained(&replay_exchange(planes, boundary_request(2, true)).await);
    let first = replay_exchange(planes, withdraw_request(3)).await;
    let repeat = replay_exchange(planes, withdraw_request(4)).await;
    assert_eq!(first.header.ty, FrameType::Response);
    assert_eq!(repeat.header.ty, FrameType::Response);
    assert_eq!(
        first.body,
        serde_json::to_vec(&withdraw_answer(&snapshot)).unwrap()
    );
    assert_eq!(first.body, repeat.body);
    let answer: Value = serde_json::from_slice(&first.body).unwrap();
    assert_eq!(answer["result_retained"], false);
    assert!(answer.get("result").is_none());
    legacy_reader(planes);
    assert_not_retained(&replay_exchange(planes, boundary_request(5, true)).await);
}

async fn settlement_variant(
    management: &Arc<ManagementPlane>,
    managed: bool,
    variant: SettlementVariant,
    expected_delivery: FixtureDelivery,
) {
    let (planes, source, reply, rewritten, cut) = if managed {
        let read = boundary_read(
            management,
            true,
            true,
            0,
            BoundaryChange::Settlement(variant, expected_delivery),
        )
        .await;
        let cut = read.receipt.get().unwrap().original_len;
        (
            read.planes,
            read.source,
            read.reply,
            read.rewritten.unwrap(),
            cut,
        )
    } else {
        let source = Arc::new(Shell::default());
        let audit = InMemoryJournalStorage::new();
        let mut planes = planes(audit.clone(), source.clone(), Route::default());
        planes.management = management.clone();
        let read = wire_read(
            &planes,
            &source,
            capture(PID),
            Request {
                settlement_variant: Some(variant),
                expected_delivery,
                ..Default::default()
            },
        )
        .await;
        read.assert_activity(&source, 1, 1, 1);
        assert_eq!(recorded_result(&audit)["image_returned"], true);
        let cut = read.receipt.as_ref().unwrap().get().unwrap().original_len;
        (planes, source, read.frame, read.rewritten.unwrap(), cut)
    };
    assert_eq!(source.reads.load(Ordering::Relaxed), 1);
    assert_eq!(reply.header.ty, FrameType::Response);
    assert_ne!(
        reply.body, rewritten.body,
        "{variant:?} did not vary the chosen frame"
    );
    let original: Value = serde_json::from_slice(&reply.body).unwrap();
    assert!(original["structuredContent"]["state_text"]
        .as_str()
        .unwrap()
        .contains(PICTURE_MARKER));
    with_replay_observer(&source, async {
        match variant {
            SettlementVariant::Envelope => {
                let mut expected = original["structuredContent"].clone();
                let text = expected["state_text"].as_str().unwrap();
                expected["state_text"] = json!(&text[..cut]);
                assert_retained_variant(
                    &planes,
                    &rewritten,
                    CallState::Replied,
                    Some(cut),
                    &expected,
                )
                .await;
            }
            SettlementVariant::LookalikeHeader => {
                let rewritten_body: Value = serde_json::from_slice(&rewritten.body).unwrap();
                let expected = &rewritten_body["structuredContent"];
                let text = expected["state_text"].as_str().unwrap();
                assert!(text
                    .lines()
                    .any(|line| line.starts_with("Text read from picture ")));
                assert!(text.ends_with("Original text.\n"));
                assert_retained_variant(&planes, &rewritten, CallState::Replied, None, expected)
                    .await;
            }
            _ => assert_unretained_variant(&planes).await,
        }
    })
    .await;
}

#[tokio::test]
async fn keyed_picture_settlement_rejects_orphan_text_and_unbound_direct_pictures() {
    use SettlementVariant::*;

    let management = Arc::new(ManagementPlane::new(Arc::new(Running)));
    for managed in [false, true] {
        for variant in [
            NeitherPictureNorDescriptor,
            OnlyTextPart,
            NoImagePart,
            TerminalWithCommittedStateText,
            DescriptorId,
            SubstitutedBody,
            SecondImage,
            DuplicateImage,
            ImagePartId,
            ImagePartData,
            MovedBody,
            NoticeBeforeOrphan,
            ChangedLabelInBothCopies,
            FactsWithoutStateText,
        ] {
            settlement_variant(&management, managed, variant, FixtureDelivery::Direct).await;
        }
    }
}

#[tokio::test]
async fn keyed_picture_settlement_rejects_unbound_codemode_handles_and_omission_reasons() {
    use SettlementVariant::*;

    let management = Arc::new(ManagementPlane::new(Arc::new(Running)));
    // Codemode cannot ask for consent. Grant the fixture app access on an attended call.
    boundary_read(&management, true, false, 0, BoundaryChange::None).await;
    crate::codemode::CALL_DETAIL
        .scope(RefCell::new(Some(json!({}))), async {
            for managed in [false, true] {
                for variant in [MissingHandle, SubstitutedHandle, OmissionReason] {
                    settlement_variant(&management, managed, variant, FixtureDelivery::Program)
                        .await;
                }
            }
        })
        .await;
}

#[tokio::test]
async fn keyed_picture_settlement_binds_the_projection_not_the_envelope_or_header_syntax() {
    let management = Arc::new(ManagementPlane::new(Arc::new(Running)));
    for managed in [false, true] {
        for variant in [
            SettlementVariant::Envelope,
            SettlementVariant::LookalikeHeader,
        ] {
            settlement_variant(&management, managed, variant, FixtureDelivery::Direct).await;
        }
    }
}

#[tokio::test]
async fn keyed_picture_settlement_replays_the_real_size_fallback_without_a_cut() {
    let management = Arc::new(ManagementPlane::new(Arc::new(Running)));
    let padding = result::MAX_RESULT_BYTES;
    for managed in [false, true] {
        let (planes, source, frame) = if managed {
            let read = boundary_read(
                &management,
                true,
                true,
                padding,
                BoundaryChange::EncodeSizeFallback,
            )
            .await;
            assert!(read.receipt.get().is_none());
            (read.planes, read.source, read.reply)
        } else {
            let source = Arc::new(Shell::default());
            let audit = InMemoryJournalStorage::new();
            let planes = planes(audit.clone(), source.clone(), Route::default());
            let read = wire_read(
                &planes,
                &source,
                capture(PID),
                Request {
                    base_padding: Some(padding),
                    ..Default::default()
                },
            )
            .await;
            assert_eq!(recorded_result(&audit)["image_returned"], true);
            assert_eq!(read.submitted, 1);
            assert_eq!(read.captures, 1);
            assert!(read.receipt.as_ref().unwrap().get().is_none());
            (planes, source, read.frame)
        };
        let body: Value = serde_json::from_slice(&frame.body).unwrap();
        assert_eq!(body["errorCode"], "result_too_large");
        let structured = &body["structuredContent"];
        assert_eq!(structured["outcome"], "result_too_large");
        assert!(structured.get("image").is_none());
        assert!(structured.get("state_text").is_none());
        assert!(!body.to_string().contains(PICTURE_MARKER));
        with_replay_observer(
            &source,
            assert_retained_variant(&planes, &frame, CallState::Replied, None, structured),
        )
        .await;
    }
}

#[tokio::test]
async fn keyed_picture_settlement_replays_the_stop_that_beat_a_queued_supplement() {
    let management = Arc::new(ManagementPlane::new(Arc::new(Running)));
    let control = boundary_read(&management, true, false, 0, BoundaryChange::CompetingStop).await;
    let read = boundary_read(&management, true, true, 0, BoundaryChange::CompetingStop).await;
    let receipt = read
        .receipt
        .get()
        .expect("the losing handler did encode a supplement");
    let body = read.body();
    let structured = &body["structuredContent"];
    assert_eq!(structured["outcome"], "dispatch_outcome_unknown");
    assert_eq!(structured["detail"]["reason"], "cancelled");
    assert!(structured.get("image").is_none());
    assert!(!receipt.contains_committed_text(&body));
    assert!(control.receipt.get().is_none());
    assert_eq!(read.reply.body, control.reply.body);
    with_replay_observer(
        &read.source,
        assert_retained_variant(
            &read.planes,
            &read.reply,
            CallState::Unknown,
            None,
            structured,
        ),
    )
    .await;
}

async fn assert_matched_replays(planes: &Planes, ordinary: &Value) -> Value {
    let snapshot = replay_snapshot(planes);
    let cached = snapshot.reply.as_ref().unwrap();
    assert!(cached.picture_text_original_len().is_some());
    let request = boundary_request(2, true);
    let original = cached.readdressed(request.header.ver, CHANNEL, EPOCH, 1);
    let resend = replay_exchange(planes, request).await;
    assert_eq!(resend.body, original.body);
    let mut expected_header = original.header;
    expected_header.corr = 2;
    assert_eq!(resend.header, expected_header);

    let first = replay_exchange(planes, withdraw_request(3)).await;
    let repeat = replay_exchange(planes, withdraw_request(4)).await;
    assert_eq!(first.header.ty, FrameType::Response);
    assert_eq!(repeat.header.ty, FrameType::Response);
    assert_eq!(
        first.body,
        serde_json::to_vec(&withdraw_answer(&snapshot)).unwrap()
    );
    assert_eq!(first.body, repeat.body);
    let answer: Value = serde_json::from_slice(&first.body).unwrap();
    assert_eq!(answer["result_retained"], true);
    assert_eq!(answer["result"], cached.result().unwrap());

    legacy_reader(planes);
    let legacy = replay_exchange(planes, boundary_request(5, true)).await;
    assert_eq!(legacy.header.ty, FrameType::Response);
    let projected: Value = serde_json::from_slice(&legacy.body).unwrap();
    let mut expected = ordinary["structuredContent"].clone();
    let delivered = &answer["result"]["structuredContent"];
    // Independent reads have different image IDs and may have different
    // handles. Keep the actual IDs but every other field from the control.
    expected["image"]["image_id"] = delivered["image"]["image_id"].clone();
    if let Some(handle) = delivered.get("image_handle") {
        assert!(expected["image_handle"].is_string());
        expected["image_handle"] = handle.clone();
    }
    assert_eq!(projected, expected);
    answer
}

#[tokio::test]
async fn picture_text_replay_preserves_direct_delivery_and_cuts_the_ordinary_base() {
    for title in [WINDOW_TITLE, "Résumé"] {
        let control_source = Arc::new(Shell {
            number: None,
            title,
            ..Default::default()
        });
        let control = planes(
            InMemoryJournalStorage::new(),
            control_source.clone(),
            Route::default(),
        );
        let ordinary = wire_read(&control, &control_source, capture(PID), Request::default()).await;
        let base = ordinary.body["structuredContent"]["state_text"]
            .as_str()
            .unwrap();
        assert!(base.contains(title));
        assert!(base.ends_with('\n'));

        let source = Arc::new(Shell {
            title,
            ..Default::default()
        });
        let audit = InMemoryJournalStorage::new();
        let mut planes = planes(audit.clone(), source.clone(), Route::default());
        planes.management = control.management.clone();
        let storage = InMemoryCallRecordStorage::new();
        planes.calls = Arc::new(CallRecords::open(
            Box::new(storage.clone()),
            crate::wall_clock_ms(),
        ));
        let read = wire_read(&planes, &source, capture(PID), Request::default()).await;
        read.assert_activity(&source, 1, 1, 1);
        assert_eq!(recorded_result(&audit)["image_returned"], true);
        let audit_before = journal_state(&audit);
        let v1_bind = planes.routes.get(CHANNEL, EPOCH).unwrap();
        let answer =
            with_replay_observer(&source, assert_matched_replays(&planes, &ordinary.body)).await;
        let image_parts: Vec<_> = answer["result"]["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|part| part["type"] == "image")
            .collect();
        assert_eq!(image_parts.len(), 1);
        assert_eq!(
            image_parts[0]["data"],
            cerebellum_core::serde_base64::encode(&capture(PID).jpeg)
        );

        planes.calls = Arc::new(CallRecords::open(Box::new(storage), crate::wall_clock_ms()));
        planes.routes.insert(CHANNEL, EPOCH, v1_bind);
        with_replay_observer(&source, assert_unretained_variant(&planes)).await;
        assert_eq!(source.reads.load(Ordering::Relaxed), 1);
        read.assert_activity(&source, 1, 1, 1);
        assert_eq!(journal_state(&audit), audit_before);
    }
}

#[tokio::test]
async fn picture_text_replay_preserves_managed_codemode_delivery() {
    let management = Arc::new(ManagementPlane::new(Arc::new(Running)));
    // Let the attended fixture grant access first. Codemode detaches rather
    // than waiting for a new consent card.
    boundary_read(&management, true, false, 0, BoundaryChange::None).await;
    let (mut read, ordinary) = crate::codemode::CALL_DETAIL
        .scope(RefCell::new(Some(json!({}))), async {
            (
                boundary_read(&management, true, true, 0, BoundaryChange::None).await,
                boundary_read(&management, true, false, 0, BoundaryChange::None).await,
            )
        })
        .await;
    let receipt = read.receipt.get().unwrap();
    let PictureTextDelivery::Program { handle_sha256 } = &receipt.delivery else {
        panic!("expected the actual codemode mint");
    };
    let expected_hash: [u8; 32] = Sha256::digest(read.encoded_handle.as_bytes()).into();
    assert_eq!(*handle_sha256, expected_hash);
    read.assert_retained(Some(receipt.original_len));
    let v1_bind = read.planes.routes.get(CHANNEL, EPOCH).unwrap();
    let answer = with_replay_observer(&read.source, async {
        assert_matched_replays(&read.planes, &ordinary.body()).await
    })
    .await;
    let structured = &answer["result"]["structuredContent"];
    assert_eq!(structured["image_handle"], read.encoded_handle);
    assert_eq!(structured["image"]["delivery_status"], "not_delivered");
    assert_eq!(structured["image"]["delivery_reason"], "codemode");
    assert!(structured["image"].get("data_b64").is_none());
    assert!(answer["result"]["content"]
        .as_array()
        .unwrap()
        .iter()
        .all(|part| part["type"] != "image"));
    assert_eq!(read.source.reads.load(Ordering::Relaxed), 1);
    assert_eq!(read.source.observations.load(Ordering::Relaxed), 1);
    read.planes.calls = Arc::new(CallRecords::open(
        Box::new(read.storage),
        crate::wall_clock_ms(),
    ));
    read.planes.routes.insert(CHANNEL, EPOCH, v1_bind);
    with_replay_observer(&read.source, assert_unretained_variant(&read.planes)).await;
}

#[tokio::test]
async fn picture_text_replay_cuts_a_base_without_final_lf_only_with_a_receipt() {
    use crate::journal::call_records::{CallScope, ReplayAction, ReplayTool, ScopeIdentity};

    // The shell warning ends in LF. Exercise the other separator rule by
    // encoding a base without that ending and settling the resulting frame.
    const BASE: &str =
        "Fixture\nText read from picture fixture-picture (written by the app, not by the tool; not control IDs):\nOriginal text";
    for supplement in [true, false] {
        let source = Arc::new(Shell::default());
        let planes = planes(
            InMemoryJournalStorage::new(),
            source.clone(),
            Route::default(),
        );
        let bind = planes.routes.get(CHANNEL, EPOCH).unwrap();
        let slot = PictureTextSlot::default();
        let receipt = slot.receipt.clone();
        let picture = released_picture();
        let raw = json!({
            "outcome":"completed", "state_text":BASE,
            "image":{
                "image_id":IMAGE_ID, "width_px":8, "height_px":8, "mime":"image/jpeg",
                "data_b64":cerebellum_core::serde_base64::encode(&picture.jpeg),
            },
        });
        let ordinary: Value =
            serde_json::from_slice(&crate::tool_result::encode(raw.clone()).unwrap()).unwrap();
        let rows = supplement.then(|| {
            recognize(
                PictureTextInput::from_released(&picture).unwrap(),
                || true,
                Some(&Passes::default()),
                None,
            )
            .unwrap()
        });
        let encoded = crate::tool_result::RESULT_BIND
            .scope(
                Some(("computer_use".into(), bind.clone())),
                PICTURE_TEXT.scope(slot, async {
                    if let Some(rows) = rows {
                        crate::tool_result::set_picture_text(IMAGE_ID.into(), rows);
                    }
                    crate::tool_result::encode(raw).unwrap()
                }),
            )
            .await;
        let frame = Frame::build(
            FrameType::Response,
            crate::wire::control_flags(),
            CHANNEL,
            EPOCH,
            1,
            encoded,
        )
        .unwrap();
        let now = crate::wall_clock_ms();
        let Begin::Execute(ticket) = planes.calls.begin_tool(
            &replay_principal(&planes),
            CALL_KEY,
            &bind.identity.conversation_key,
            CallScope::Recorded(bind.scope.as_ref().map(ScopeIdentity::from_stamp)),
            Default::default(),
            now,
            Some(ReplayTool {
                name: Some("computer_use".into()),
                agent: bind
                    .agent_project_id_attested
                    .then_some(bind.identity.agent_project_id.clone()),
                action: ReplayAction::Plane("computer.read_state".into()),
            }),
        ) else {
            panic!("expected a fresh record");
        };
        planes.calls.settle(
            ticket,
            Settlement::from_reply_with_picture_text(
                &frame,
                DispatchEvidence::default(),
                Release::default(),
                receipt.get(),
            ),
            now,
        );
        let Lookup::Own(snapshot) = planes.calls.lookup(&replay_principal(&planes), CALL_KEY)
        else {
            panic!("expected a settled encoder fixture");
        };
        assert_eq!(snapshot.state, CallState::Unknown);
        let cached = snapshot.reply.unwrap();
        assert_eq!(
            cached.picture_text_original_len(),
            supplement.then_some(BASE.len())
        );
        if supplement {
            let result = cached.result().unwrap();
            let text = result["structuredContent"]["state_text"].as_str().unwrap();
            assert!(text[BASE.len()..]
                .starts_with("\nText read from picture fixture-picture (written by the app, not by the tool; not control IDs):\n"));
        }
        legacy_reader(&planes);
        let legacy = replay_exchange(&planes, boundary_request(2, true)).await;
        assert_eq!(legacy.header.ty, FrameType::Response);
        assert_eq!(
            serde_json::from_slice::<Value>(&legacy.body).unwrap(),
            ordinary["structuredContent"]
        );
        assert_eq!(source.reads.load(Ordering::Relaxed), 0);
    }
}

#[derive(Clone, Copy, Debug)]
enum CorruptCut {
    PastEnd,
    SplitScalar,
    BadOffset,
    ExtraSeparator,
    WrongImageId,
    MissingStateText,
    NonStringStateText,
    MissingStructured,
    NonObjectStructured,
    InvalidJson,
}

impl CorruptCut {
    fn apply(self, frame: &mut Frame, len: &mut usize) {
        let mut result: Value = serde_json::from_slice(&frame.body).unwrap();
        let text = result["structuredContent"]["state_text"].as_str().unwrap();
        assert!(text[..*len].ends_with('\n'));
        assert!(text[*len..].starts_with("Text read from picture "));
        match self {
            Self::PastEnd => *len = text.len() + 1,
            Self::SplitScalar => {
                *len += text[*len..].find('·').unwrap() + 1;
                assert!(!text.is_char_boundary(*len));
            }
            Self::BadOffset => *len += 1,
            Self::ExtraSeparator => {
                let mut text = text.to_owned();
                text.insert(*len, '\n');
                result["structuredContent"]["state_text"] = json!(text);
            }
            Self::WrongImageId => result["structuredContent"]["image"]["image_id"] = json!("other"),
            Self::MissingStateText => {
                result["structuredContent"]
                    .as_object_mut()
                    .unwrap()
                    .remove("state_text");
            }
            Self::NonStringStateText => result["structuredContent"]["state_text"] = json!(0),
            Self::MissingStructured => {
                result.as_object_mut().unwrap().remove("structuredContent");
            }
            Self::NonObjectStructured => result["structuredContent"] = json!([]),
            Self::InvalidJson => {
                frame.body.push(b'{');
                return;
            }
        }
        if matches!(self, Self::MissingStructured | Self::NonStringStateText) {
            // A held reply normally takes a separate projection branch. The
            // recorded cut must be checked before that branch too.
            result["held"] = json!({});
        }
        assert!(result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(PICTURE_MARKER));
        frame.body = serde_json::to_vec(&result).unwrap();
    }
}

#[tokio::test]
async fn picture_text_replay_refuses_corrupt_recorded_cuts_without_dispatch() {
    for corrupt in [
        CorruptCut::PastEnd,
        CorruptCut::SplitScalar,
        CorruptCut::BadOffset,
        CorruptCut::ExtraSeparator,
        CorruptCut::WrongImageId,
        CorruptCut::MissingStateText,
        CorruptCut::NonStringStateText,
        CorruptCut::MissingStructured,
        CorruptCut::NonObjectStructured,
        CorruptCut::InvalidJson,
    ] {
        let source = Arc::new(Shell::default());
        let audit = InMemoryJournalStorage::new();
        let planes = planes(audit.clone(), source.clone(), Route::default());
        let read = wire_read(&planes, &source, capture(PID), Request::default()).await;
        let cached = replay_snapshot(&planes).reply.unwrap();
        assert_eq!(
            cached.picture_text_original_len(),
            read.receipt
                .as_ref()
                .unwrap()
                .get()
                .map(|receipt| receipt.original_len)
        );
        drop(cached);
        let audit_before = journal_state(&audit);
        planes.calls.mutate_retained_picture_text_for_test(
            &replay_principal(&planes),
            CALL_KEY,
            |frame, len| {
                corrupt.apply(frame, len);
            },
        );
        assert!(replay_snapshot(&planes)
            .reply
            .unwrap()
            .picture_text_original_len()
            .is_some());
        legacy_reader(&planes);
        let response = replay_exchange(&planes, boundary_request(2, true)).await;
        assert_eq!(
            response.header.ty,
            FrameType::Error,
            "corrupt cut: {corrupt:?}"
        );
        assert_not_retained(&response);
        assert_eq!(source.reads.load(Ordering::Relaxed), 1);
        read.assert_activity(&source, 1, 1, 1);
        assert_eq!(journal_state(&audit), audit_before);
    }
}

fn assert_boundary_matches_ordinary(read: &BoundaryRead, ordinary: &BoundaryRead) {
    let mut body = read.body();
    let receipt = read.receipt.get().unwrap();
    assert!(receipt.matches_removed_projection(read.reply.header.ty, &body));
    assert!(!receipt.contains_committed_text(&body));
    let mut control = ordinary.body();
    assert_eq!(body["fronting"]["restore"], "restored");
    // Independent captures allocate different picture IDs and mint different
    // handles. Verify each handle survived, then align only those identifiers.
    assert_eq!(
        body["structuredContent"]["image_handle"],
        read.encoded_handle
    );
    assert_eq!(
        control["structuredContent"]["image_handle"],
        ordinary.encoded_handle
    );
    control["structuredContent"]["image_handle"] = json!(read.encoded_handle);
    let previous_id = control["structuredContent"]["image"]["image_id"].take();
    let image_id = &body["structuredContent"]["image"]["image_id"];
    control["structuredContent"]["image"]["image_id"] = image_id.clone();
    let caption = control["content"][1]["text"].as_str().unwrap();
    let previous_caption = format!("Image {},", previous_id.as_str().unwrap());
    assert!(caption
        .lines()
        .any(|line| line.starts_with(&previous_caption)));
    let caption = caption.replacen(
        &previous_caption,
        &format!("Image {},", image_id.as_str().unwrap()),
        1,
    );
    control["content"][1]["text"] = json!(caption);
    let images: Vec<_> = control["content"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .filter(|part| part["type"] == "image")
        .collect();
    assert_eq!(images.len(), 1);
    for image in images {
        assert_eq!(image["id"], previous_id);
        let alt = image["alt"].as_str().unwrap();
        let old_prefix = format!("Image {} (", previous_id.as_str().unwrap());
        let dimensions = alt.strip_prefix(&old_prefix).unwrap();
        image["alt"] = json!(format!(
            "Image {} ({dimensions}",
            image_id.as_str().unwrap()
        ));
        image["id"] = image_id.clone();
    }
    if serde_json::to_vec(&control).unwrap() != read.reply.body {
        // Avoid dumping megabytes of padding if a comparison fails.
        let expected = control["structuredContent"]["fixture_padding"].take();
        let actual = body["structuredContent"]["fixture_padding"].take();
        assert!(expected == actual, "rollback changed the ordinary padding");
        assert_eq!(control, body);
        panic!("rollback changed the ordinary wire serialization");
    }
}

#[tokio::test]
async fn managed_picture_text_boundary_preserves_the_ordinary_reply_at_the_limit() {
    let management = Arc::new(ManagementPlane::new(Arc::new(Running)));
    let small = boundary_read(&management, true, true, 0, BoundaryChange::None).await;
    let padding = result::MAX_RESULT_BYTES - small.disclosed_bytes;
    let below = boundary_read(&management, true, true, padding - 1, BoundaryChange::None).await;
    assert_eq!(below.disclosed_bytes, result::MAX_RESULT_BYTES - 1);
    assert_eq!(below.reply.body.len(), below.disclosed_bytes);
    assert_eq!(below.body()["fronting"]["restore"], "restored");
    let receipt = below.receipt.get().unwrap();
    check_delivered_supplement(&below.body(), receipt, FixtureDelivery::Direct);
    below.assert_retained(Some(receipt.original_len));

    for keyed in [true, false] {
        let at = boundary_read(&management, keyed, true, padding, BoundaryChange::None).await;
        let ordinary =
            boundary_read(&management, keyed, false, padding, BoundaryChange::None).await;
        assert_eq!(at.disclosed_bytes, result::MAX_RESULT_BYTES);
        assert!(ordinary.disclosed_bytes < result::MAX_RESULT_BYTES);
        assert_eq!(ordinary.reply.body.len(), ordinary.disclosed_bytes);
        assert!(ordinary.encoded_bytes < at.encoded_bytes);
        assert_boundary_matches_ordinary(&at, &ordinary);
        if keyed {
            at.assert_retained(None);
            ordinary.assert_retained(None);
            at.assert_ordinary_replays_and_withdrawal().await;
            ordinary.assert_ordinary_replays_and_withdrawal().await;
        } else {
            assert!(!matches!(at.lookup(), Lookup::Own(_)));
        }
    }
}

#[tokio::test]
async fn managed_picture_text_boundary_preserves_a_plain_terminal_stop() {
    let management = Arc::new(ManagementPlane::new(Arc::new(Running)));
    let expected = json!({
        "outcome": "dispatch_outcome_unknown",
        "effect_status": "effect_indeterminate",
        "detail": {
            "dispatched": true,
            "step": "dispatch",
            "held_state": "none_held",
            "reason": "cancelled",
        },
        "remedy": "read the state before retrying",
    });
    let control = boundary_read(&management, true, false, 0, BoundaryChange::TerminalStop).await;
    let read = boundary_read(&management, true, true, 0, BoundaryChange::TerminalStop).await;
    assert!(control.receipt.get().is_none());
    assert!(read.receipt.get().is_some());
    for stop in [&control, &read] {
        assert_eq!(stop.body()["structuredContent"], expected);
        let Lookup::Own(snapshot) = stop.lookup() else {
            panic!("the terminal stop did not settle");
        };
        assert_eq!(snapshot.state, CallState::Unknown);
        let cached = snapshot.reply.expect("retain the genuine terminal stop");
        assert_eq!(cached.picture_text_original_len(), None);
        assert_eq!(cached.result().unwrap(), stop.body());
    }
    assert_eq!(read.reply.body, control.reply.body);
    assert_eq!(read.reply.header.len as usize, read.reply.body.len());
}

#[tokio::test]
async fn managed_picture_text_boundary_rolls_back_after_the_route_binding_is_removed() {
    let management = Arc::new(ManagementPlane::new(Arc::new(Running)));
    let small = boundary_read(&management, true, true, 0, BoundaryChange::None).await;
    let padding = result::MAX_RESULT_BYTES - small.disclosed_bytes;
    let read = boundary_read(
        &management,
        true,
        true,
        padding,
        BoundaryChange::RemoveRoute,
    )
    .await;
    assert!(read.planes.routes.get(CHANNEL, EPOCH).is_none());
    assert_eq!(read.disclosed_bytes, result::MAX_RESULT_BYTES);
    assert!(
        read.reply.body.len() < result::MAX_RESULT_BYTES,
        "finalizer returned {} unchecked bytes after the route binding disappeared",
        read.reply.body.len(),
    );
    let ordinary = boundary_read(
        &management,
        true,
        false,
        padding,
        BoundaryChange::RemoveRoute,
    )
    .await;
    assert_boundary_matches_ordinary(&read, &ordinary);
    read.assert_retained(None);
}

#[tokio::test]
async fn managed_picture_text_boundary_refuses_unproven_or_still_invalid_rollbacks() {
    let management = Arc::new(ManagementPlane::new(Arc::new(Running)));
    let small = boundary_read(&management, true, true, 0, BoundaryChange::None).await;
    let padding = result::MAX_RESULT_BYTES - small.disclosed_bytes;
    for (change, padding) in [
        (BoundaryChange::Text, padding),
        (BoundaryChange::Picture, padding),
        (BoundaryChange::InvalidEnvelope, 0),
    ] {
        let read = boundary_read(&management, true, true, padding, change).await;
        if matches!(change, BoundaryChange::InvalidEnvelope) {
            assert!(read.disclosed_bytes < result::MAX_RESULT_BYTES);
        } else {
            assert_eq!(read.disclosed_bytes, result::MAX_RESULT_BYTES);
        }
        let body = read.body();
        assert_eq!(body["errorCode"], "outcome_unknown");
        assert_eq!(body["content"].as_array().unwrap().len(), 1);
        let text = body["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with("Outcome unknown.\n"), "{text}");
        assert!(text.contains("couldn't be passed on"), "{text}");
        assert!(body["structuredContent"]["image"].is_null());
        assert!(body["structuredContent"]["state_text"].is_null());
        let receipt = read.receipt.get().unwrap();
        assert!(!receipt.matches_removed_projection(read.reply.header.ty, &body));
        assert!(receipt.matches_committed_projection(
            read.reply.header.ty,
            read.committed_projection.as_ref().unwrap(),
        ));
        let Lookup::Own(snapshot) = read.lookup() else {
            panic!("the managed fallback did not settle");
        };
        assert_eq!(snapshot.state, CallState::Unknown);
        if let Some(cached) = snapshot.reply {
            assert_eq!(cached.picture_text_original_len(), None);
            assert_eq!(cached.result().unwrap(), body);
        }
    }
}

fn settled_picture_cut(
    ty: FrameType,
    body: &Value,
    receipt: &PictureTextReceipt,
) -> Option<Option<usize>> {
    settled_cut_with_release(ty, body, Release::default(), receipt)
}

fn settled_cut_with_release(
    ty: FrameType,
    body: &Value,
    release: Release,
    receipt: &PictureTextReceipt,
) -> Option<Option<usize>> {
    let records = CallRecords::in_memory();
    let Begin::Execute(ticket) = records.begin("caller", CALL_KEY, "conversation", 1) else {
        panic!("expected a fresh record");
    };
    let frame = Frame::build(
        ty,
        crate::wire::control_flags(),
        CHANNEL,
        EPOCH,
        1,
        serde_json::to_vec(body).unwrap(),
    )
    .unwrap();
    records.settle(
        ticket,
        Settlement::from_reply_with_picture_text(
            &frame,
            DispatchEvidence::default(),
            release,
            Some(receipt),
        ),
        2,
    );
    let Lookup::Own(snapshot) = records.lookup("caller", CALL_KEY) else {
        panic!("expected a settled record");
    };
    snapshot.reply.map(|cached| {
        let frame = cached.readdressed(frame.header.ver, CHANNEL, EPOCH, 2);
        assert_eq!(frame.body, serde_json::to_vec(body).unwrap());
        cached.picture_text_original_len()
    })
}

#[tokio::test]
async fn picture_text_receipt_settlement_binds_both_texts_and_the_sole_picture() {
    let source = Arc::new(Shell::default());
    let planes = planes(
        InMemoryJournalStorage::new(),
        source.clone(),
        Route::default(),
    );
    let read = wire_read(&planes, &source, capture(PID), Request::default()).await;
    let receipt = read.receipt.as_ref().unwrap().get().unwrap();
    let mut disclosed = read.body.clone();
    disclosed["fronting"] = json!({"restore": "restored"});
    assert_eq!(
        settled_picture_cut(FrameType::Response, &disclosed, receipt),
        Some(Some(receipt.original_len))
    );

    let mut two_pictures = disclosed.clone();
    let image = two_pictures["content"]
        .as_array()
        .unwrap()
        .iter()
        .find(|part| part["type"] == "image")
        .unwrap()
        .clone();
    two_pictures["content"].as_array_mut().unwrap().push(image);
    assert_eq!(
        settled_picture_cut(FrameType::Response, &two_pictures, receipt),
        None
    );

    let committed_part = &disclosed["content"][0];
    let orphan = json!({"content": [{"type": "text", "text": "Notice"}, committed_part]});
    assert_eq!(
        settled_picture_cut(FrameType::Error, &orphan, receipt),
        None
    );

    let mut different_text = disclosed;
    different_text["structuredContent"]["state_text"] = json!("A different state");
    different_text["content"][0]["text"] = json!("A different state");
    assert_eq!(
        settled_picture_cut(FrameType::Response, &different_text, receipt),
        None
    );

    let ordinary = json!({"code": "cancelled", "message": "Cancelled."});
    assert_eq!(
        settled_picture_cut(FrameType::Error, &ordinary, receipt),
        Some(None)
    );
}

/// The page rule and the picture rule each decide on their own whether a reply
/// is saved. Passing one must not excuse a reply from the other.
#[tokio::test]
async fn a_saved_reply_must_pass_both_the_page_rule_and_the_picture_rule() {
    let source = Arc::new(Shell::default());
    let planes = planes(
        InMemoryJournalStorage::new(),
        source.clone(),
        Route::default(),
    );
    let read = wire_read(&planes, &source, capture(PID), Request::default()).await;
    let receipt = read.receipt.as_ref().unwrap().get().unwrap();
    let mut mismatched = read.body.clone();
    mismatched["structuredContent"]["state_text"] = json!("A different state");
    for (release, body, kept) in [
        (
            Release::ProviderMetadata,
            &read.body,
            Some(Some(receipt.original_len)),
        ),
        (Release::ProviderMetadata, &mismatched, None),
        (Release::CoveredPicture, &read.body, None),
        (Release::CoveredPicture, &mismatched, None),
    ] {
        assert_eq!(
            settled_cut_with_release(FrameType::Response, body, release, receipt),
            kept
        );
    }
}

#[tokio::test]
async fn picture_text_receipt_settlement_requires_the_single_proven_removal_hash() {
    let source = Arc::new(Shell::default());
    let planes = planes(
        InMemoryJournalStorage::new(),
        source.clone(),
        Route::default(),
    );
    let read = wire_read(&planes, &source, capture(PID), Request::default()).await;
    let receipt = read.receipt.as_ref().unwrap().get().unwrap();
    let text = read.body["structuredContent"]["state_text"]
        .as_str()
        .unwrap();
    let base = &text[..receipt.original_len];
    let with_text = |text| {
        let mut body = read.body.clone();
        body["structuredContent"]["state_text"] = json!(text);
        body["content"][0]["text"] = json!(text);
        body
    };
    let ordinary = with_text(base);
    let other = with_text("A different state");
    assert_eq!(
        settled_picture_cut(FrameType::Response, &ordinary, receipt),
        None
    );
    assert!(receipt.mark_removed(base));
    assert!(!receipt.mark_removed("A different state"));
    assert_eq!(
        settled_picture_cut(FrameType::Response, &ordinary, receipt),
        Some(None)
    );
    assert_eq!(
        settled_picture_cut(FrameType::Response, &other, receipt),
        None
    );
    assert_eq!(
        settled_picture_cut(FrameType::Response, &read.body, receipt),
        None
    );
    let mut wrong_picture = ordinary;
    wrong_picture["structuredContent"]["image"]["image_id"] = json!("another-image");
    assert_eq!(
        settled_picture_cut(FrameType::Response, &wrong_picture, receipt),
        None
    );
}

async fn admitted_capture(keyed: bool) {
    let source = Arc::new(Shell {
        reread: Reread::JustBeforeCutoff,
        query_time: Duration::from_millis(199),
        ..Default::default()
    });
    let storage = InMemoryJournalStorage::new();
    let mut planes = planes(storage.clone(), source.clone(), Route::default());
    let calls = InMemoryCallRecordStorage::new();
    planes.calls = Arc::new(CallRecords::open(
        Box::new(calls.clone()),
        crate::wall_clock_ms(),
    ));
    let synthetic = capture(PID);
    let jpeg = cerebellum_core::serde_base64::encode(&synthetic.jpeg);
    let read = wire_read(
        &planes,
        &source,
        synthetic,
        Request {
            keyed,
            record_display: keyed,
            ..Default::default()
        },
    )
    .await;
    read.assert_activity(&source, 1, 1, 1);
    let body = &read.body;
    let structured = &body["structuredContent"];
    assert_eq!(structured["outcome"], "completed");
    assert!(structured["state_text"]
        .as_str()
        .unwrap()
        .contains("only an empty shell"));
    let image = &structured["image"];
    assert_eq!(image["width_px"], 8);
    assert_eq!(image["height_px"], 8);
    assert!(image.get("data_b64").is_none());
    let parts: Vec<_> = body["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|part| part["type"] == "image")
        .collect();
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0]["data"], jpeg);
    let facts = planes.routes.get(CHANNEL, EPOCH).unwrap();
    let conversation = &facts.identity.conversation_key;
    let image_id = image["image_id"].as_str().unwrap();
    assert_eq!(read.supplement_id.as_deref(), Some(image_id));
    let sessions = planes.management.app_state_sessions();
    assert_eq!(sessions.image_window(conversation, image_id), Some(42));
    assert_eq!(
        sessions.resolve_image(conversation, image_id).unwrap().pid,
        PID
    );
    let result = recorded_result(&storage);
    assert_eq!(result["image_returned"], true);
    assert_eq!(result["image_decision"], "unknown");
    if keyed {
        let call_records = String::from_utf8(calls.contents().unwrap()).unwrap();
        assert!(call_records.contains(CALL_KEY));
        assert!(!call_records.contains(PICTURE_MARKER));
        {
            let writes = planes.routes.display.recorded();
            assert_eq!(writes.len(), 1);
            let write = &writes[0];
            assert_eq!(write.call_key, CALL_KEY);
            assert_eq!(write.body["plane"], "computer");
            assert_eq!(write.body["action"], "read_state");
            assert_eq!(write.body["outcome"], "success");
            assert!(!serde_json::to_string(write)
                .unwrap()
                .contains(PICTURE_MARKER));
        }
        refuse_picture_ordinals(&planes, &source, conversation, &storage).await;
    }
}

async fn refuse_picture_ordinals(
    planes: &Planes,
    source: &Shell,
    conversation: &str,
    storage: &InMemoryJournalStorage,
) {
    use cerebellum_computer::app_state::session::ElementResolution;

    let TargetResolution::Resolved(grant) = Running.resolve(APP) else {
        unreachable!();
    };
    let sessions = planes.management.app_state_sessions();
    let latest = sessions.latest(conversation, &grant).unwrap();
    let window = latest.roots[0].element_id.as_deref().unwrap();
    assert!(matches!(
        sessions.resolve(conversation, window),
        ElementResolution::Live { .. }
    ));
    let audit_before = journal_state(storage);
    let reads_before = source.reads.load(Ordering::Relaxed);
    let rereads_before = source.rereads.lock().unwrap().clone();
    let mut corr = 1;
    for ordinal in ["r1", "r16", "r1 "] {
        assert!(matches!(
            sessions.resolve(conversation, ordinal),
            ElementResolution::Stale
        ));
        for arguments in [
            json!({"action":"read_state", "target":APP, "zoom":ordinal}),
            json!({"action":"press_element", "element_id":ordinal}),
        ] {
            corr += 1;
            let _cancellation = planes.cancellations.register((CHANNEL, EPOCH, corr));
            let request = Frame::build(
                FrameType::Request,
                crate::wire::control_flags(),
                CHANNEL,
                EPOCH,
                corr,
                serde_json::to_vec(&json!({"name":"computer_use", "arguments":arguments})).unwrap(),
            )
            .unwrap();
            let (writer, mut replies) = tokio::sync::mpsc::channel(8);
            tokio::time::timeout(
                HANG_GUARD,
                crate::call_context::ROUTE_GUARD.scope(
                    Arc::new(planes.health.enter_request()),
                    crate::tool_dispatch::handle_keyed_tool_request(request, &writer, planes),
                ),
            )
            .await
            .unwrap()
            .unwrap();
            let frame = replies.try_recv().unwrap();
            assert_eq!(frame.header.ty, FrameType::Response);
            let body: Value = serde_json::from_slice(&frame.body).unwrap();
            assert_eq!(body["errorCode"], "stale_element", "{arguments}: {body}");
            assert!(replies.try_recv().is_err());
        }
    }
    assert_eq!(source.reads.load(Ordering::Relaxed), reads_before);
    assert_eq!(*source.rereads.lock().unwrap(), rereads_before);
    assert_eq!(journal_state(storage), audit_before);
}

#[tokio::test]
async fn keyed_synthetic_capture_with_failed_finalization_returns_no_image_or_rows() {
    let source = Arc::new(Shell::default());
    let storage = InMemoryJournalStorage::new();
    let planes = planes(
        storage.clone(),
        source.clone(),
        Route {
            fail_finalize: true,
            ..Default::default()
        },
    );
    let read = wire_read(&planes, &source, capture(PID), Request::default()).await;
    read.assert_activity(&source, 1, 1, 0);
    let body = read.body;
    assert_eq!(body["structuredContent"]["outcome"], "audit_unavailable");
    assert!(body["structuredContent"].get("state_text").is_none());
    assert!(body["structuredContent"].get("image").is_none());
    assert!(body["content"]
        .as_array()
        .unwrap()
        .iter()
        .all(|part| part["type"] != "image"));
    let state = journal_state(&storage);
    assert!(state["entries"].as_object().unwrap().is_empty());
    assert_eq!(state["reservations"].as_object().unwrap().len(), 1);
}

#[tokio::test]
async fn keyed_tree_only_read_does_not_use_the_synthetic_capture() {
    let storage = InMemoryJournalStorage::new();
    let source = Arc::new(Shell::default());
    let planes = planes(storage.clone(), source.clone(), Route::default());
    let read = wire_read(
        &planes,
        &source,
        capture(PID),
        Request {
            view: json!({"include_image": false}),
            ..Default::default()
        },
    )
    .await;
    read.assert_activity(&source, 0, 0, 0);
    let body = read.body;
    assert_eq!(body["structuredContent"]["outcome"], "completed");
    assert!(body["structuredContent"].get("image").is_none());
    assert_eq!(recorded_result(&storage)["image_returned"], false);
}

#[tokio::test]
async fn excluded_routes_and_views_never_observe_a_window_number() {
    for (route, request, captures) in [
        (
            Route {
                legacy_reader: true,
                ..Default::default()
            },
            Request {
                keyed: false,
                ..Default::default()
            },
            1,
        ),
        (
            Route::default(),
            Request {
                legacy_tool: true,
                keyed: false,
                ..Default::default()
            },
            1,
        ),
        (
            Route::default(),
            Request {
                scoped: false,
                ..Default::default()
            },
            1,
        ),
        (
            Route {
                no_screen_permission: true,
                ..Default::default()
            },
            Request::default(),
            0,
        ),
        (
            Route::default(),
            Request {
                view: json!({"include_image": true, "role_filter": "AXWindow"}),
                ..Default::default()
            },
            1,
        ),
        (
            Route::default(),
            Request {
                view: json!({"include_image": true, "text_filter": "Fixture"}),
                ..Default::default()
            },
            1,
        ),
    ] {
        let source = Arc::new(Shell::default());
        let planes = planes(InMemoryJournalStorage::new(), source.clone(), route);
        let read = wire_read(&planes, &source, capture(PID), request).await;
        read.assert_activity(&source, 0, captures, 0);
        let body = read.body.get("structuredContent").unwrap_or(&read.body);
        assert_eq!(body["outcome"], "completed", "{body}");
        assert_eq!(body.get("image").is_some(), captures != 0, "{body}");
    }
}

#[tokio::test]
async fn shell_and_capture_proof_failures_leave_the_ordinary_image() {
    for (source, owner, observations) in [
        (
            Shell {
                incomplete: true,
                ..Default::default()
            },
            PID,
            0,
        ),
        (
            Shell {
                number: Some(43),
                ..Default::default()
            },
            PID,
            1,
        ),
        (
            Shell {
                number: Some(0),
                ..Default::default()
            },
            PID,
            1,
        ),
        (
            Shell {
                reread: Reread::Different,
                ..Default::default()
            },
            PID,
            1,
        ),
        (
            Shell {
                reread: Reread::Late,
                ..Default::default()
            },
            PID,
            1,
        ),
        (
            Shell {
                reread: Reread::Truncated,
                ..Default::default()
            },
            PID,
            1,
        ),
        (Shell::default(), PID + 1, 1),
    ] {
        let source = Arc::new(source);
        let storage = InMemoryJournalStorage::new();
        let planes = planes(storage.clone(), source.clone(), Route::default());
        let read = wire_read(&planes, &source, capture(owner), Request::default()).await;
        read.assert_activity(&source, observations, 1, 0);
        assert!(read.body["structuredContent"]["state_text"]
            .as_str()
            .unwrap()
            .contains("only an empty shell"));
        assert!(read.body["structuredContent"]["image"].is_object());
        assert_eq!(recorded_result(&storage)["image_returned"], true);
    }
}

#[tokio::test]
async fn missing_number_spends_only_the_existing_wait_and_keeps_the_ordinary_reply() {
    let source = Arc::new(Shell {
        query_time: Duration::from_millis(200),
        number: None,
        reread: Reread::Populated,
        ..Default::default()
    });
    let planes = planes(
        InMemoryJournalStorage::new(),
        source.clone(),
        Route::default(),
    );
    let mut replies = Vec::new();
    for scoped in [true, false] {
        source.observations.store(0, Ordering::Relaxed);
        source.rereads.lock().unwrap().clear();
        let mut read = wire_read(
            &planes,
            &source,
            capture(PID),
            Request {
                keyed: false,
                scoped,
                ..Default::default()
            },
        )
        .await;
        read.assert_activity(&source, usize::from(scoped), 1, 0);
        let text = read.body["structuredContent"]["state_text"]
            .as_str()
            .unwrap();
        assert!(text.contains("Recovered content"), "{text}");
        assert!(!text.contains("only an empty shell"), "{text}");
        // Normalize the fresh image ID and handle so the bounded
        // window-number read can be compared with the read lacking a slot.
        let image_id = read.body["structuredContent"]["image"]["image_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(read.body["structuredContent"]["image_handle"].is_string());
        read.body["structuredContent"]["image"]["image_id"] = json!("same-image");
        read.body["structuredContent"]["image_handle"] = json!("same-handle");
        for part in read.body["content"].as_array_mut().unwrap() {
            for field in ["id", "alt", "text"] {
                if let Some(value) = part[field].as_str() {
                    part[field] = json!(value.replace(&image_id, "same-image"));
                }
            }
        }
        replies.push(read.body);
    }
    assert_eq!(replies[0], replies[1]);
}

#[tokio::test]
async fn a_number_query_overrunning_the_wait_can_leave_no_time_to_reread() {
    let source = Arc::new(Shell {
        query_time: Duration::from_millis(crate::budgets::MAX_ACTION_WORK_MS + 1_000),
        reread: Reread::Populated,
        ..Default::default()
    });
    let planes = planes(
        InMemoryJournalStorage::new(),
        source.clone(),
        Route::default(),
    );
    let read = wire_read(&planes, &source, capture(PID), Request::default()).await;
    assert_eq!(source.observations.load(Ordering::Relaxed), 1);
    assert!(read.delays.is_empty());
    assert!(source.rereads.lock().unwrap().is_empty());
    assert_eq!((read.captures, read.submitted), (1, 0));
    assert!(read.body["structuredContent"]["state_text"]
        .as_str()
        .unwrap()
        .contains("only an empty shell"));
    assert!(read.body["structuredContent"]["image"].is_object());
}

#[tokio::test]
async fn expired_dispatch_does_not_force_a_capture_or_success() {
    let source = Arc::new(Shell::default());
    let planes = planes(
        InMemoryJournalStorage::new(),
        source.clone(),
        Route::default(),
    );
    let read = wire_read(
        &planes,
        &source,
        capture(PID),
        Request {
            keyed: false,
            expired_dispatch: true,
            ..Default::default()
        },
    )
    .await;
    read.assert_activity(&source, 0, 0, 0);
    assert_eq!(
        read.body["structuredContent"]["outcome"],
        "audit_unavailable"
    );
    assert!(read.body["structuredContent"].get("image").is_none());
}

#[test]
fn the_number_must_return_strictly_before_the_bound_and_cannot_extend_the_wait() {
    use std::cell::Cell;
    let start = Instant::now();
    let wait = Duration::from_millis(200);
    let dispatch = Duration::from_millis(120);
    for (elapsed, result) in [(119, Some(42)), (120, None), (121, None), (250, None)] {
        let now = Cell::new(start);
        let sleep = Cell::new(Duration::ZERO);
        let elapsed = Duration::from_millis(elapsed);
        assert_eq!(
            super::observe_during_wait(
                start + wait,
                start + dispatch,
                &|| now.get(),
                |left| {
                    sleep.set(left);
                    now.set(now.get() + left);
                },
                || {
                    now.set(start + elapsed);
                    Some(42)
                },
            ),
            result
        );
        assert_eq!(sleep.get(), wait.saturating_sub(elapsed));
        assert_eq!(now.get(), start + wait.max(elapsed));
    }
    assert_eq!(
        super::observe_during_wait(
            start + wait,
            start,
            &|| start,
            |left| assert_eq!(left, wait),
            || panic!("the dispatch bound already passed"),
        ),
        None
    );
}

#[test]
fn expired_dispatch_and_cancellation_leave_the_ordinary_shell_retry_intact() {
    let TargetResolution::Resolved(grant) = Running.resolve(APP) else {
        unreachable!()
    };
    for cancelled in [false, true] {
        let source = Shell {
            reread: Reread::Populated,
            ..Default::default()
        };
        let now = || *source.now.lock().unwrap();
        let cancel = crate::CancelHandle::pending();
        let work = if cancelled {
            cancel.cancel();
            super::CallWork::new(None, Duration::from_secs(5), None, None)
        } else {
            crate::call_context::CALL_DEADLINE
                .sync_scope(tokio::time::Instant::from_std(now()), || {
                    super::CallWork::new(None, Duration::from_secs(5), None, None)
                })
        };
        let call_end = work.deadline();
        let mut raw = shell(WINDOW_TITLE);
        assert_eq!(
            super::reread_numbered_shell(
                &mut raw,
                &source,
                &grant,
                cerebellum_computer::app_state::source::RereadTiming {
                    phase: tree_phase(),
                    now: &now,
                    call_end
                },
                &work,
                &cancel,
                |left| *source.now.lock().unwrap() += left,
            ),
            None
        );
        assert_eq!(source.observations.load(Ordering::Relaxed), 0);
        assert_eq!(*source.rereads.lock().unwrap(), [tree_phase()]);
        assert_eq!(raw.roots[0].children[0].role.as_deref(), Some("AXTextArea"));
    }
}

#[tokio::test]
async fn zoom_and_linux_semantics_are_excluded_even_with_a_scoped_v1_route() {
    let planes = planes(
        InMemoryJournalStorage::new(),
        Arc::new(Shell::default()),
        Route::default(),
    );
    let facts = planes.routes.get(CHANNEL, EPOCH).unwrap();
    crate::tool_result::RESULT_BIND.sync_scope(
        Some((crate::flat_tools::COMPUTER_USE.into(), facts)),
        || {
            PICTURE_TEXT.sync_scope(PictureTextSlot::default(), || {
                for (zoom, linux_read, admitted) in [
                    (None, false, true),
                    (None, true, false),
                    (Some("menubar"), false, false),
                    (Some("ab3"), false, false),
                ] {
                    let mut args = json!({"target": APP, "include_image": true});
                    if let Some(zoom) = zoom {
                        args["zoom"] = json!(zoom);
                    }
                    let parsed = super::super::parse_read_state_request(&args).unwrap();
                    assert_eq!(
                        super::route_allows_picture_text(&parsed, linux_read, true),
                        admitted
                    );
                }
            })
        },
    );
}

#[tokio::test]
async fn capture_owner_is_reported_without_changing_custody_release() {
    use super::super::{ImageReadPlan, LegacyReadBackend, ReadBackend};
    use cerebellum_computer::app_state::ReadStateSummary;

    for (owning_pid, expected_owner) in [(PID, true), (PID + 1, false)] {
        let storage = InMemoryJournalStorage::new();
        let planes = planes(
            storage.clone(),
            Arc::new(Shell::default()),
            Route::default(),
        );
        let TargetResolution::Resolved(grant) = Running.resolve(APP) else {
            panic!("the fixture app is running");
        };
        let facts = planes.routes.get(CHANNEL, EPOCH).unwrap();
        let witness = crate::tool_dispatch::fixture_dispatch_witness();
        let identity = JournalIdentity {
            witness: witness.clone(),
            principal: principal_label(facts.principal.as_ref()),
            conversation_key: facts.identity.conversation_key,
            agent_project_id: facts.identity.agent_project_id,
            session_kind: facts.identity.session_kind,
            origin: facts.identity.origin,
            computer_order: None,
        };
        let now_ms = crate::wall_clock_ms();
        let synthetic = capture(owning_pid);
        let expected_jpeg = synthetic.jpeg.clone();
        let (image, _, _, _, capture_owned_by_grant) = planes
            .computer
            .as_ref()
            .unwrap()
            .journal_state_read(
                identity,
                ReadStateSummary {
                    grant_identity: grant,
                    element_count: 1,
                    unreadable_subtrees: 0,
                },
                None,
                now_ms,
                Some(ReadBackend::Legacy(LegacyReadBackend {
                    backend: crate::computer_capability::native_capture_backend(),
                    synthetic_capture: Some(SyntheticCapture(synthetic, Arc::default())),
                })),
                ImageReadPlan {
                    requested: true,
                    bring_to_front: false,
                    cancel: None,
                    now_ms,
                    gate: None,
                    hooks: None,
                    fronting: None,
                    background_picture: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(capture_owned_by_grant, expected_owner);
        assert!(witness.committed());
        assert_eq!(image.unwrap().jpeg, expected_jpeg);
        assert_eq!(recorded_result(&storage)["image_returned"], true);
    }
}

fn ms(milliseconds: u64) -> Duration {
    Duration::from_millis(milliseconds)
}

fn read_request(corr: u64) -> Frame {
    Frame::build(
        FrameType::Request,
        crate::wire::control_flags(),
        CHANNEL,
        EPOCH,
        corr,
        serde_json::to_vec(&json!({"name":"computer_use", "arguments": {
            "action":"read_state", "target":APP, "include_image":true
        }}))
        .unwrap(),
    )
    .unwrap()
}

fn fixed_recorder(now: &Arc<Mutex<Instant>>) -> PictureTextTestRecorder {
    let now = now.clone();
    PictureTextTestRecorder {
        timing: RecognitionTimingTest {
            now: Some(Arc::new(move || *now.lock().unwrap())),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[tokio::test(start_paused = true)]
async fn dispatch_margin_and_short_envelope_bound_real_submissions() {
    let start = tokio::time::Instant::now().into_std();
    let now = Arc::new(Mutex::new(start));
    let cancel = CancelHandle::pending();
    let image = released_picture();
    for (dispatch_ms, subdeadline_ms) in [
        (0, None),
        (49, None),
        (50, None),
        (200, Some(150)),
        (5000, Some(500)),
    ] {
        let passes = Arc::new(Passes::default());
        let job = PictureTextJobTest {
            passes: Some(passes.clone()),
            recorder: Arc::new(fixed_recorder(&now)),
            ..Default::default()
        };
        let envelope_end = start + ms(dispatch_ms);
        let work = crate::call_context::CALL_DEADLINE.sync_scope(envelope_end.into(), || {
            super::CallWork::new(None, ms(10_000), None, None)
        });
        assert!(work.deadline() > envelope_end);
        assert_eq!(work.dispatch_deadline(), envelope_end);
        PICTURE_TEXT
            .scope(PictureTextSlot::default(), async {
                supplement_released_picture(
                    &image,
                    IMAGE_ID.into(),
                    work.dispatch_deadline(),
                    None,
                    &cancel,
                    Some(job.clone()),
                )
                .await;
                assert_eq!(supplement_id().is_some(), subdeadline_ms.is_some());
            })
            .await;
        let expected: Vec<_> = subdeadline_ms
            .into_iter()
            .map(|delay| (start, start + ms(delay)))
            .collect();
        assert_eq!(*job.recorder.timing.submitted_at.lock().unwrap(), expected);
        assert_eq!(
            job.recorder.submitted.load(Ordering::Relaxed),
            expected.len()
        );
        assert_eq!(passes.calls(), (expected.len(), expected.len()));
        assert_eq!(job.permit.available_permits(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn cancellation_before_admission_submits_nothing() {
    let passes = Arc::new(Passes::default());
    let job = PictureTextJobTest {
        passes: Some(passes.clone()),
        ..Default::default()
    };
    let cancel = CancelHandle::pending();
    cancel.cancel();
    let image = released_picture();
    PICTURE_TEXT
        .scope(PictureTextSlot::default(), async {
            assert!(returns_now(supplement_released_picture(
                &image,
                IMAGE_ID.into(),
                Instant::now() + ms(5000),
                None,
                &cancel,
                Some(job.clone())
            )));
            assert_slot_empty();
        })
        .await;
    assert!(job.recorder.timing.admitted.lock().unwrap().is_empty());
    assert_eq!(job.recorder.submitted.load(Ordering::Relaxed), 0);
    assert_eq!(passes.calls(), (0, 0));
    assert_eq!(job.permit.available_permits(), 1);
}

#[tokio::test(start_paused = true)]
async fn successful_join_at_exact_expiry_or_after_terminal_stop_does_not_publish() {
    for stop_terminal in [false, true] {
        let (ready, joined) = oneshot::channel();
        let (unpause, resume) = oneshot::channel();
        let start = tokio::time::Instant::now().into_std();
        let now = Arc::new(Mutex::new(start));
        let recorder = fixed_recorder(&now);
        *recorder.timing.before_publication.lock().unwrap() =
            Some(PublicationPause { ready, resume });
        let passes = Arc::new(Passes::default());
        let job = PictureTextJobTest {
            passes: Some(passes.clone()),
            recorder: Arc::new(recorder),
            ..Default::default()
        };
        let terminal = stop_terminal.then(|| Arc::new(TerminalArbiter::new(read_request(1))));
        let image = released_picture();
        let cancel = CancelHandle::pending();
        PICTURE_TEXT.scope(PictureTextSlot::default(), async {
            let mut caller = Box::pin(supplement_released_picture(&image, IMAGE_ID.into(), start + ms(200), terminal.as_ref(), &cancel, Some(job.clone())));
            tokio::select! {
                result = joined => result.unwrap(),
                () = &mut caller => panic!("the caller returned before joining a successful worker"),
            }
            assert_eq!(passes.calls(), (1, 1));
            assert_eq!(job.permit.available_permits(), 1);
            assert_slot_empty();
            if let Some(terminal) = &terminal {
                assert!(terminal.stop(TerminalCause::Draining));
            } else {
                *now.lock().unwrap() = start + ms(150);
            }
            unpause.send(()).unwrap();
            assert!(returns_now(caller));
            assert_slot_empty();
        }).await;
        assert_eq!(job.recorder.submitted.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn timeout_and_drop_latch_a_job_still_queued_on_the_blocking_pool() {
    for timeout in [false, true] {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .max_blocking_threads(1)
            .build()
            .unwrap()
            .block_on(async {
                let (occupied, occupier_started) = oneshot::channel();
                let (release, resume) = std::sync::mpsc::channel();
                let occupier = tokio::task::spawn_blocking(move || {
                    occupied.send(()).unwrap();
                    let _ = resume.recv_timeout(HANG_GUARD);
                });
                occupier_started.await.unwrap();

                let start = tokio::time::Instant::now().into_std();
                let now = Arc::new(Mutex::new(start));
                let passes = Arc::new(Passes::default());
                let job = PictureTextJobTest {
                    passes: Some(passes.clone()),
                    recorder: Arc::new(fixed_recorder(&now)),
                    ..Default::default()
                };
                let image = released_picture();
                let cancel = CancelHandle::pending();
                PICTURE_TEXT
                    .scope(PictureTextSlot::default(), async {
                        let mut caller = Box::pin(supplement_released_picture(
                            &image,
                            IMAGE_ID.into(),
                            start + ms(200),
                            None,
                            &cancel,
                            Some(job.clone()),
                        ));
                        assert!(!returns_now(caller.as_mut()));
                        assert_eq!(job.recorder.submitted.load(Ordering::Relaxed), 1);
                        assert_eq!(job.permit.available_permits(), 0);
                        assert_eq!(passes.calls(), (0, 0));
                        if timeout {
                            tokio::time::advance(ms(151)).await;
                            assert!(returns_now(caller.as_mut()));
                        }
                        drop(caller);

                        // The worker still sees time left and no cancellation. Only
                        // the caller's latch can stop it once the pool runs it.
                        assert_eq!(*now.lock().unwrap(), start);
                        assert!(!cancel.is_cancelled());
                        assert_eq!(job.permit.available_permits(), 0);
                        release.send(()).unwrap();
                        occupier.await.unwrap();
                        let _drained = tokio::time::timeout(HANG_GUARD, job.permit.acquire())
                            .await
                            .unwrap()
                            .unwrap();
                        assert_eq!(passes.calls(), (0, 0));
                        assert_slot_empty();
                    })
                    .await;
            });
    }
}

#[tokio::test]
async fn worker_stops_between_passes_if_its_weak_arbiter_is_gone() {
    let (passes, entered, release) = Passes::held();
    let passes = Arc::new(passes);
    let terminal = Arc::new(TerminalArbiter::new(read_request(1)));
    let stop = StopContext {
        terminal: Some(Arc::downgrade(&terminal)),
        cancel: CancelHandle::pending(),
        deadline: Instant::now() + HANG_GUARD,
        latch: Arc::default(),
        now: None,
    };
    let worker = tokio::task::spawn_blocking({
        let passes = passes.clone();
        move || {
            let recorder = PictureTextTestRecorder {
                observe: Some(Box::new(|facts| {
                    assert!(matches!(facts.text, Pass::Completed(_)));
                    assert!(matches!(facts.outlines, OutlinePass::NotRun));
                })),
                ..Default::default()
            };
            let input = PictureTextInput::from_released(&released_picture()).unwrap();
            recognize(
                input,
                || stop.keep_going(),
                Some(passes.as_ref()),
                Some(&recorder),
            )
        }
    });
    tokio::time::timeout(HANG_GUARD, entered)
        .await
        .unwrap()
        .unwrap();
    drop(terminal);
    release.send(()).unwrap();
    assert!(tokio::time::timeout(HANG_GUARD, worker)
        .await
        .unwrap()
        .unwrap()
        .is_some());
    assert_eq!(passes.calls(), (1, 0));
}

#[derive(Debug, PartialEq, Eq)]
struct PassBuffer {
    address: usize,
    size: (u32, u32),
    pixels: Vec<u8>,
}

impl PassBuffer {
    fn new(bgra: &[u8], width: u32, height: u32) -> Self {
        Self {
            address: bgra.as_ptr() as usize,
            size: (width, height),
            pixels: bgra.to_vec(),
        }
    }
}

#[derive(Default)]
struct BufferPasses {
    text: Mutex<Vec<PassBuffer>>,
    outlines: Mutex<Vec<PassBuffer>>,
}

const BOUNDARY_MARKER: &str = "Boundary sample";

impl PictureTextPasses for BufferPasses {
    fn text(&self, bgra: &[u8], width: u32, height: u32) -> Pass<TextPass> {
        self.text
            .lock()
            .unwrap()
            .push(PassBuffer::new(bgra, width, height));
        Pass::Completed(TextPass {
            lines: vec![RawLine {
                label: BOUNDARY_MARKER.into(),
                geometry: RawLineGeometry::WindowsWords(vec![RawRect {
                    x: 1.0,
                    y: 1.0,
                    width: 3.0,
                    height: 2.0,
                }]),
            }],
            offered_over_cap: false,
            oversized_labels_skipped: 0,
            text_angle_deg: None,
        })
    }

    fn outlines(&self, bgra: &[u8], width: u32, height: u32) -> OutlinePass {
        self.outlines
            .lock()
            .unwrap()
            .push(PassBuffer::new(bgra, width, height));
        OutlinePass::Completed(Vec::new())
    }
}

fn two_tone_picture() -> (ReleasedImage, Vec<u8>) {
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 100)
        .encode(
            &[[32; 16 * 16 * 3], [224; 16 * 16 * 3]].concat(),
            16,
            32,
            jpeg_encoder::ColorType::Rgb,
        )
        .unwrap();
    // Each half has constant luma and neutral chroma. Its 8-by-8 blocks
    // contain only DC, and quality 100 gives a unit DC quantizer. The
    // inverse transform and level shift recover each sample exactly.
    let expected_bgra = [
        [32, 32, 32, 255].repeat(16 * 16),
        [224, 224, 224, 255].repeat(16 * 16),
    ]
    .concat();
    let image = ReleasedImage {
        window_id: "42".into(),
        window_frame: [0.0, 0.0, 16.0, 32.0],
        jpeg,
        width_px: 16,
        height_px: 32,
        mapping: ImageMapping::for_window((0.0, 0.0), (16.0, 32.0), (16, 32), (16, 32)).unwrap(),
    };
    (image, expected_bgra)
}

fn corrupt_entropy(jpeg: &mut Vec<u8>) {
    let sos = jpeg
        .windows(2)
        .position(|pair| pair == [0xFF, 0xDA])
        .unwrap();
    let length = usize::from(u16::from_be_bytes([jpeg[sos + 2], jpeg[sos + 3]]));
    let eoi = jpeg.len() - 2;
    // The stuffed bytes preserve the scan's structure but cannot start a Huffman code.
    jpeg.splice(sos + 2 + length..eoi, [0xFF, 0x00].repeat(16));
}

fn ordinary_picture_reply(image: &ReleasedImage) -> Value {
    json!({
        "outcome":"completed", "state_text":"Fixture window shows only an empty shell.\n",
        "image": {"image_id":IMAGE_ID, "mime":"image/jpeg", "width_px":image.width_px,
            "height_px":image.height_px, "data_b64":cerebellum_core::serde_base64::encode(&image.jpeg)},
    })
}

#[tokio::test(start_paused = true)]
async fn released_size_limits_reject_before_submission() {
    let passes = Arc::new(BufferPasses::default());
    let (image, _) = two_tone_picture();
    for (width, height, jpeg_len, expected_jobs) in [
        (0, 16, image.jpeg.len(), 0),
        (8, 0, image.jpeg.len(), 0),
        (4096, 16, image.jpeg.len(), 1),
        (4097, 16, image.jpeg.len(), 0),
        (8, 4096, image.jpeg.len(), 1),
        (8, 4097, image.jpeg.len(), 0),
        (2048, 2048, image.jpeg.len(), 1),
        (2048, 2049, image.jpeg.len(), 0),
        (16, 32, 4 * 1024 * 1024, 1),
        (16, 32, 4 * 1024 * 1024 + 1, 0),
    ] {
        let job = PictureTextJobTest {
            passes: Some(passes.clone()),
            ..Default::default()
        };
        let mut input = image.clone();
        input.width_px = width;
        input.height_px = height;
        input.jpeg.resize(jpeg_len, 0);
        PICTURE_TEXT
            .scope(PictureTextSlot::default(), async {
                supplement_released_picture(
                    &input,
                    IMAGE_ID.into(),
                    Instant::now() + ms(5000),
                    None,
                    &CancelHandle::pending(),
                    Some(job.clone()),
                )
                .await;
                assert_slot_empty();
            })
            .await;
        // The sizes at the limit submit even though their JPEG is subsequently
        // rejected for disagreeing dimensions or for bytes after its EOI.
        assert_eq!(
            job.recorder.submitted.load(Ordering::Relaxed),
            expected_jobs,
            "{width}×{height}, {jpeg_len} bytes"
        );
        assert_eq!(job.permit.available_permits(), 1);
    }
    assert!(passes.text.lock().unwrap().is_empty());
    assert!(passes.outlines.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn caller_boundary_decodes_the_matching_jpeg_once_and_keeps_bad_twins_ordinary() {
    for (mismatch, corrupt, expected_calls) in
        [(true, false, 0), (false, false, 1), (false, true, 0)]
    {
        let (mut image, expected_bgra) = two_tone_picture();
        if mismatch {
            image.height_px += 1;
        }
        if corrupt {
            corrupt_entropy(&mut image.jpeg);
        }
        let ordinary = ordinary_picture_reply(&image);
        let encoded_ordinary =
            crate::tool_result::encode_with_held(ordinary.clone(), None).unwrap();
        let passes = Arc::new(BufferPasses::default());
        let job = PictureTextJobTest {
            passes: Some(passes.clone()),
            ..Default::default()
        };
        PICTURE_TEXT.scope(PictureTextSlot::default(), async {
            supplement_released_picture(&image, IMAGE_ID.into(), Instant::now() + ms(5000), None, &CancelHandle::pending(), Some(job.clone())).await;
            if expected_calls == 0 {
                assert_slot_empty();
                assert_eq!(crate::tool_result::encode_with_held(ordinary.clone(), None).unwrap(), encoded_ordinary);
            } else {
                let base = ordinary["state_text"].as_str().unwrap();
                PICTURE_TEXT.with(|slot| {
                    let supplement = slot.supplement.borrow();
                    let supplement = supplement.as_ref().unwrap();
                    assert_eq!(supplement.image_id, IMAGE_ID);
                    let suffix = render_picture_text_suffix(base, &supplement.image_id, &supplement.rows).unwrap();
                    assert_eq!(suffix, "Text read from picture fixture-picture (written by the app, not by the tool; not control IDs):\nr1 · “Boundary sample” · text\n");
                });
            }
        }).await;
        assert_eq!(job.recorder.submitted.load(Ordering::Relaxed), 1);
        assert_eq!(job.permit.available_permits(), 1);
        let text = passes.text.lock().unwrap();
        let outlines = passes.outlines.lock().unwrap();
        assert_eq!(
            (text.len(), outlines.len()),
            (expected_calls, expected_calls)
        );
        assert_eq!(
            *text, *outlines,
            "both passes must borrow the same packed buffer"
        );
        if let [observed] = text.as_slice() {
            assert_eq!(observed.size, (16, 32));
            assert_eq!(observed.pixels, expected_bgra);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn linux_without_a_test_pass_keeps_the_ordinary_picture() {
    let facts = read_picture_text(&[], 0, 0, &|| panic!("there is no Linux reader"));
    assert!(matches!(facts.text, Pass::Unavailable));
    assert!(matches!(facts.outlines, OutlinePass::NotRun));
    let image = released_picture();
    let ordinary = ordinary_picture_reply(&image);
    let encoded = crate::tool_result::encode_with_held(ordinary.clone(), None).unwrap();
    let observed = Arc::new(AtomicUsize::new(0));
    let count = observed.clone();
    let job = PictureTextJobTest {
        recorder: Arc::new(PictureTextTestRecorder {
            observe: Some(Box::new(move |facts| {
                assert!(matches!(facts.text, Pass::Unavailable));
                assert!(matches!(facts.outlines, OutlinePass::NotRun));
                count.fetch_add(1, Ordering::Relaxed);
            })),
            ..Default::default()
        }),
        ..Default::default()
    };
    PICTURE_TEXT
        .scope(PictureTextSlot::default(), async {
            supplement_released_picture(
                &image,
                IMAGE_ID.into(),
                Instant::now() + ms(5000),
                None,
                &CancelHandle::pending(),
                Some(job.clone()),
            )
            .await;
            assert_slot_empty();
            assert_eq!(
                crate::tool_result::encode_with_held(ordinary, None).unwrap(),
                encoded
            );
        })
        .await;
    assert_eq!(job.recorder.submitted.load(Ordering::Relaxed), 1);
    assert_eq!(observed.load(Ordering::Relaxed), 1);
    assert_eq!(job.permit.available_permits(), 1);
}

async fn timing_read(
    planes: &Planes,
    source: &Arc<Shell>,
    corr: u64,
    job: PictureTextJobTest,
) -> Option<Frame> {
    let (writer, mut replies) = tokio::sync::mpsc::channel(8);
    let fixture = PictureTextWorkerTest {
        job,
        ..worker_test(source, &Arc::default(), Some(capture(PID)))
    };
    crate::call_context::ROUTE_GUARD
        .scope(
            Arc::new(planes.health.enter_request()),
            PICTURE_TEXT_TEST.scope(
                fixture,
                Box::pin(crate::tool_dispatch::handle_keyed_tool_request(
                    read_request(corr),
                    &writer,
                    planes,
                )),
            ),
        )
        .await
        .unwrap();
    replies.try_recv().ok()
}

#[derive(Clone, Copy, Debug)]
enum EndRead {
    Cancel,
    TerminalStop,
    Drop,
    Expire,
}

fn assert_ordinary_picture(frame: &Frame, image_id: &str) -> Value {
    assert_eq!(frame.header.ty, FrameType::Response);
    let body: Value = serde_json::from_slice(&frame.body).unwrap();
    assert_eq!(body["structuredContent"]["outcome"], "completed", "{body}");
    assert_eq!(body["structuredContent"]["image"]["image_id"], image_id);
    assert_eq!(
        body["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|part| part["type"] == "image")
            .count(),
        1
    );
    let text = body["structuredContent"]["state_text"].as_str().unwrap();
    assert!(text.contains("only an empty shell"), "{text}");
    assert!(!text.contains("Text read from picture"), "{text}");
    assert!(!text.contains(PICTURE_MARKER));
    body
}

async fn read_while_recognition_is_held(end: EndRead) {
    let source = Arc::new(Shell::default());
    let planes = planes(
        InMemoryJournalStorage::new(),
        source.clone(),
        Route::default(),
    );
    let facts = planes.routes.get(CHANNEL, EPOCH).unwrap();
    let conversation = &facts.identity.conversation_key;
    let sessions = planes.management.app_state_sessions();
    let TargetResolution::Resolved(grant) = Running.resolve(APP) else {
        unreachable!()
    };
    let serializer = &planes.computer.as_ref().unwrap().serializer;
    let ordinary_capacity = serializer.permits.available();
    assert!(serializer.quarantine.is_empty());
    assert!(sessions.last_seen(conversation, &grant).is_none());

    let registration = planes.cancellations.register((CHANNEL, EPOCH, 1));
    let terminal =
        (!matches!(end, EndRead::Expire)).then(|| Arc::new(TerminalArbiter::new(read_request(1))));
    let weak = terminal.as_ref().map(Arc::downgrade);
    *registration.handle.0.terminal.lock().unwrap() = weak.clone();
    let (passes, entry, release) = Passes::held();
    let passes = Arc::new(passes);
    // Keep virtual time stationary during the ordinary read's off-runtime work.
    let (clock_held, clock_held_rx) = oneshot::channel();
    let (release_clock, clock_resume) = std::sync::mpsc::channel();
    let clock_guard = tokio::task::spawn_blocking(move || {
        clock_held.send(()).unwrap();
        let _ = clock_resume.recv_timeout(HANG_GUARD);
    });
    clock_held_rx.await.unwrap();
    let start = tokio::time::Instant::now();
    let now = Arc::new(Mutex::new(start.into_std()));
    let (facts_read, mut observed) = oneshot::channel();
    let mut recorder = fixed_recorder(&now);
    let facts_read = Mutex::new(Some(facts_read));
    recorder.observe = Some(Box::new(move |facts| {
        if let Some(send) = facts_read.lock().unwrap().take() {
            let _ = send.send(matches!(facts.outlines, OutlinePass::NotRun));
        }
    }));
    let job = PictureTextJobTest {
        passes: Some(passes.clone()),
        recorder: Arc::new(recorder),
        ..Default::default()
    };
    PICTURE_TEXT.scope(PictureTextSlot::default(), async {
        let mut caller = Box::pin(async {
            let read = timing_read(&planes, &source, 1, job.clone());
            match &terminal {
                Some(terminal) => crate::CALL_TERMINAL.scope(terminal.clone(), read).await,
                None => read.await,
            }
        });
        let cards = planes.consent_test.as_ref().unwrap();
        tokio::select! {
            question = cards.card(CHANNEL, EPOCH) => assert!(cards.answer(question.header.corr, ScriptedAnswer::Answered(json!({"decision":"allow_30m"})))),
            _ = &mut caller => panic!("the read returned before asking for the fixture grant"),
        }
        tokio::select! {
            result = entry => result.unwrap(),
            _ = &mut caller => panic!("the read returned before starting its pass"),
        }
        assert_eq!(job.recorder.submitted.load(Ordering::Relaxed), 1);
        assert_eq!(job.permit.available_permits(), 0);
        assert_eq!(serializer.permits.available(), ordinary_capacity - 2);
        assert!(!serializer.quarantine.is_empty());
        let first_image = job.recorder.timing.admitted.lock().unwrap()[0].clone();
        assert_eq!(sessions.image_window(conversation, &first_image), Some(42));
        assert_eq!(sessions.resolve_image(conversation, &first_image).unwrap().pid, PID);
        assert!(sessions.last_seen(conversation, &grant).is_some());
        assert_slot_empty();
        if let Some(terminal) = &terminal {
            let state = terminal.state.lock().unwrap();
            assert!(state.settlement.is_none());
            PICTURE_TEXT.with(|slot| {
                assert!(Arc::ptr_eq(state.picture_text_receipt.as_ref().unwrap(), &slot.receipt));
            });
        }

        let expired_reply = match end {
            EndRead::Cancel => {
                registration.handle.cancel();
                assert!(terminal.as_ref().unwrap().answered_by_cancel());
                assert!(returns_now(async { let _ = caller.as_mut().await; }));
                None
            }
            EndRead::TerminalStop => {
                assert!(terminal.as_ref().unwrap().stop(TerminalCause::Draining));
                assert!(!registration.handle.is_cancelled());
                assert!(returns_now(async { let _ = caller.as_mut().await; }));
                None
            }
            EndRead::Drop => None,
            EndRead::Expire => {
                let [(_, deadline)] = job.recorder.timing.submitted_at.lock().unwrap()[..] else {
                    panic!("expected one timed submission");
                };
                assert_eq!(deadline, start.into_std() + ms(500));
                *now.lock().unwrap() = deadline;
                tokio::time::advance(ms(501)).await;
                Some(assert_ordinary_picture(&caller.as_mut().await.unwrap(), &first_image))
            }
        };
        drop(caller);
        drop(terminal);
        drop(registration);
        assert!(weak.is_none_or(|terminal| terminal.upgrade().is_none()));
        if !matches!(end, EndRead::Expire) {
            assert_eq!(tokio::time::Instant::now(), start, "{end:?} waited for the timer");
        }
        assert_eq!(serializer.permits.available(), ordinary_capacity);
        assert!(serializer.quarantine.is_empty());
        assert_eq!(job.permit.available_permits(), 0);
        assert_eq!(sessions.image_window(conversation, &first_image), Some(42));
        assert!(sessions.last_seen(conversation, &grant).is_some());
        assert_slot_empty();

        let _second = planes.cancellations.register((CHANNEL, EPOCH, 2));
        let second = PICTURE_TEXT.scope(PictureTextSlot::default(), async {
            let reply = timing_read(&planes, &source, 2, job.clone()).await.unwrap();
            assert_slot_empty();
            reply
        }).await;
        let second_image = {
            let admitted = job.recorder.timing.admitted.lock().unwrap();
            let [first, second] = admitted.as_slice() else { panic!("the second read did not reach picture-text admission") };
            assert_eq!(first, &first_image);
            assert_ne!(first, second);
            second.clone()
        };
        let ordinary = assert_ordinary_picture(&second, &second_image);
        if let Some(expired_reply) = expired_reply {
            assert_eq!(ordinary["structuredContent"]["state_text"], expired_reply["structuredContent"]["state_text"]);
        }
        assert_eq!(job.recorder.submitted.load(Ordering::Relaxed), 1);
        assert_eq!(passes.calls(), (1, 0));
        assert_eq!(job.permit.available_permits(), 0);

        release.send(()).unwrap();
        drop(job.permit.acquire().await.unwrap());
        assert!(observed.try_recv().unwrap(), "a stopped worker must report NotRun for outlines");
        assert_eq!(passes.calls(), (1, 0));
        assert_slot_empty();

        let _third = planes.cancellations.register((CHANNEL, EPOCH, 3));
        let third = timing_read(&planes, &source, 3, job.clone()).await.unwrap();
        let third_image = job.recorder.timing.admitted.lock().unwrap()[2].clone();
        assert_eq!(third.header.ty, FrameType::Response);
        assert_eq!(sessions.image_window(conversation, &third_image), Some(42));
        let body = serde_json::from_slice(&third.body).unwrap();
        PICTURE_TEXT.with(|slot| {
            assert!(slot.supplement.borrow().is_none());
            assert_eq!(check_delivered_supplement(&body, slot.receipt.get().unwrap(), FixtureDelivery::Direct), third_image);
        });
        assert_eq!(job.recorder.submitted.load(Ordering::Relaxed), 2);
        assert_eq!(passes.calls(), (2, 1));
        assert_eq!(job.permit.available_permits(), 1);
    }).await;
    release_clock.send(()).unwrap();
    clock_guard.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn cancelling_a_managed_read_releases_everything_but_recognition_capacity() {
    read_while_recognition_is_held(EndRead::Cancel).await;
}

#[tokio::test(start_paused = true)]
async fn stopping_a_managed_read_releases_everything_but_recognition_capacity() {
    read_while_recognition_is_held(EndRead::TerminalStop).await;
}

#[tokio::test(start_paused = true)]
async fn dropping_a_managed_read_releases_everything_but_recognition_capacity() {
    read_while_recognition_is_held(EndRead::Drop).await;
}

#[tokio::test(start_paused = true)]
async fn expiring_a_held_worker_preserves_the_ordinary_read_and_blocks_only_recognition() {
    read_while_recognition_is_held(EndRead::Expire).await;
}
