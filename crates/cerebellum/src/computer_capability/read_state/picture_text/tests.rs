use super::{tests::Passes, PictureTextWorkerTest, SyntheticCapture, PICTURE_TEXT};
use crate::cingulate_client::ScriptedAnswer;
use crate::computer_capability::ComputerPlane;
use crate::computer_grants::{self, AppCode};
use crate::journal::call_records::{principal_label, CallState, Lookup};
use crate::management::{ManagementPlane, TargetResolver};
use crate::test_support::HANG_GUARD;
use crate::tool_result::{PictureTextSlot, PICTURE_TEXT_TEST};
use crate::{AcceptedBindFacts, JournalPersistence, PlaneJournalStorage, Planes};
use cerebellum_computer::app_state::image::WindowImageCapture;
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
use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use subc_protocol::{BindIdentity, Frame, FrameType, RouteTarget};

const CHANNEL: u16 = 7;
const EPOCH: u32 = 1;
const CALL_KEY: &str = "picture-custody-read";
const APP: &str = "com.example.Editor";
const PID: u32 = 4242;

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
    observations: AtomicUsize,
    rereads: Mutex<Vec<Duration>>,
    number: Option<u32>,
    query_time: Duration,
    incomplete: bool,
    reread: Reread,
}

impl Default for Shell {
    fn default() -> Self {
        Self {
            now: Mutex::new(Instant::now()),
            observations: AtomicUsize::new(0),
            rereads: Mutex::default(),
            number: Some(42),
            query_time: Duration::ZERO,
            incomplete: false,
            reread: Reread::Shell,
        }
    }
}

fn shell() -> RawAppState {
    RawAppState {
        roots: vec![RawElement::fixture(1, "AXWindow").titled("Fixture window")],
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
        let mut state = shell();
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
        let mut state = shell();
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
        assert!(original.same_element(shell().roots[0].handle.as_ref()));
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
    computer.session_lock_for_test = Some(Some(false));
    assert!(!computer.uses_linux_semantics());
    planes.computer = Ok(Arc::new(computer));
    planes.computer_admitted = Arc::new(["computer.read_state".to_owned()].into());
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
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 90)
        .encode(&[255; 8 * 8 * 3], 8, 8, jpeg_encoder::ColorType::Rgb)
        .unwrap();
    WindowImageCapture {
        window_id: "42".into(),
        owning_pid,
        window_origin: (0.0, 0.0),
        window_points: (8.0, 8.0),
        captured_px: (8, 8),
        exact_axes: true,
        jpeg,
    }
}

struct Read {
    body: Value,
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
}

impl Default for Request {
    fn default() -> Self {
        Self {
            keyed: true,
            legacy_tool: false,
            scoped: true,
            view: json!({"include_image": true}),
            expired_dispatch: false,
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
    let serve = async {
        let handler = Box::pin(crate::tool_dispatch::handle_keyed_tool_request(
            request, &writer, planes,
        ));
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
        PICTURE_TEXT_TEST.scope(fixture, async {
            if options.scoped {
                PICTURE_TEXT
                    .scope(PictureTextSlot::default(), async {
                        serve.await.unwrap();
                        supplement_id()
                    })
                    .await
            } else {
                serve.await.unwrap();
                None
            }
        }),
    );
    let cards = planes.consent_test.as_ref().unwrap();
    let answer_and_receive = async {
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
    };
    let (supplement_id, frame) =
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
    let facts = planes.routes.get(CHANNEL, EPOCH).unwrap();
    if !options.legacy_tool
        && cortexkit_role_tool_provider::consumer_reads_tool_result_v1(
            facts.consumer_capabilities(),
        )
    {
        let result: result::ToolResult = serde_json::from_slice(&frame.body).unwrap();
        result::validate(&result).unwrap();
    }
    if options.keyed {
        let Lookup::Own(snapshot) = planes
            .calls
            .lookup(&principal_label(facts.principal.as_ref()), CALL_KEY)
        else {
            panic!("the keyed read did not settle");
        };
        // Replied requires the audit to record that this call dispatched the read.
        // A successful body alone is recorded as Unknown.
        assert_eq!(snapshot.state, CallState::Replied);
        assert_eq!(snapshot.reply.unwrap().result().unwrap(), body);
    }
    let delays = delays.lock().unwrap().clone();
    Read {
        body,
        submitted: recorder.submitted.load(Ordering::Relaxed),
        captures: recorder.captures.load(Ordering::Relaxed),
        supplement_id,
        delays,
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
    let completed: Vec<u8> = serde_json::from_value(row["completed_result"].clone()).unwrap();
    serde_json::from_slice(&completed).unwrap()
}

#[tokio::test]
async fn keyed_synthetic_capture_is_committed_finalized_registered_and_encoded() {
    admitted_capture(true).await;
}

#[tokio::test]
async fn unkeyed_synthetic_capture_submits_for_the_same_registered_image() {
    admitted_capture(false).await;
}

async fn admitted_capture(keyed: bool) {
    let source = Arc::new(Shell {
        reread: Reread::JustBeforeCutoff,
        query_time: Duration::from_millis(199),
        ..Default::default()
    });
    let storage = InMemoryJournalStorage::new();
    let planes = planes(storage.clone(), source.clone(), Route::default());
    let synthetic = capture(PID);
    let jpeg = cerebellum_core::serde_base64::encode(&synthetic.jpeg);
    let read = wire_read(
        &planes,
        &source,
        synthetic,
        Request {
            keyed,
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
        let mut raw = shell();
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
