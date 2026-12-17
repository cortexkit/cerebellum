use super::{PictureTextWorkerTest, PICTURE_TEXT};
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

#[derive(Default)]
struct Shell(AtomicUsize);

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
        Ok(shell())
    }

    fn read_element_state(
        &self,
        target: &ProcessGrant,
        _: &ElementHandle,
        _: ReadBounds,
        _: bool,
    ) -> Result<RawAppState, ElementReadError> {
        assert_eq!(target.pid, PID);
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(shell())
    }
}

fn planes(storage: InMemoryJournalStorage, source: Arc<Shell>, fail_finalize: bool) -> Planes {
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
    if fail_finalize {
        audit.journal_mut().arm_fault("commit_finalization", 1);
    }
    let startup = PermissionLivenessReport::from_results(
        [
            PermissionService::Accessibility,
            PermissionService::ScreenRecording,
        ]
        .map(|service| PermissionProbeResult {
            service,
            liveness: PermissionLiveness::Live,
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
    planes.routes.insert(
        CHANNEL,
        EPOCH,
        AcceptedBindFacts::from_bind(
            &BindIdentity::new("test", "picture-custody-session"),
            crate::session_caller_principal_for_test(),
            Some(&json!({"agentProjectId":"test-project", "sessionKind":"primary", "effectiveCapabilityScope":["*"]})),
            Some(&["elicitation".into(), TOOL_RESULT_V1_CAPABILITY.into()]),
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

async fn keyed_read(planes: &Planes, include_image: bool, capture: WindowImageCapture) -> Value {
    let (writer, mut replies) = tokio::sync::mpsc::channel(8);
    let corr = 1;
    let _cancellation = planes.cancellations.register((CHANNEL, EPOCH, corr));
    let request = Frame::build(
        FrameType::Request,
        crate::wire::control_flags(),
        CHANNEL,
        EPOCH,
        corr,
        serde_json::to_vec(&json!({
            "name": crate::flat_tools::COMPUTER_USE,
            "call_key": CALL_KEY,
            "arguments": {"action": "read_state", "target": APP, "include_image": include_image},
        }))
        .unwrap(),
    )
    .unwrap();
    let now = Arc::new(Mutex::new(Instant::now()));
    let delays = Arc::new(Mutex::new(Vec::new()));
    let fixture = PictureTextWorkerTest {
        now: Some(Arc::new({
            let now = now.clone();
            move || *now.lock().unwrap()
        })),
        sleep: Some(Arc::new({
            let delays = delays.clone();
            move |delay| {
                delays.lock().unwrap().push(delay);
                *now.lock().unwrap() += delay;
            }
        })),
        capture: RefCell::new(Some(capture)),
        ..Default::default()
    };
    let recorder = fixture.recorder.clone();
    let call = crate::call_context::ROUTE_GUARD.scope(
        Arc::new(planes.health.enter_request()),
        PICTURE_TEXT_TEST.scope(
            fixture,
            PICTURE_TEXT.scope(PictureTextSlot::default(), async {
                Box::pin(crate::tool_dispatch::handle_keyed_tool_request(
                    request, &writer, planes,
                ))
                .await
                .unwrap();
                PICTURE_TEXT.with(|slot| assert!(slot.supplement.borrow().is_none()));
                PICTURE_TEXT_TEST.with(|fixture| fixture.capture.borrow().is_none())
            }),
        ),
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
    let (capture_taken, frame) =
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
    assert!(capture_taken, "read did not reach the tree worker: {body}");
    let result: result::ToolResult = serde_json::from_slice(&frame.body).unwrap();
    result::validate(&result).unwrap();
    assert_eq!(recorder.submitted.load(Ordering::Relaxed), 0);
    assert_eq!(*delays.lock().unwrap(), [Duration::from_millis(200)]);
    let facts = planes.routes.get(CHANNEL, EPOCH).unwrap();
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
    body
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
    let source = Arc::new(Shell::default());
    let storage = InMemoryJournalStorage::new();
    let planes = planes(storage.clone(), source.clone(), false);
    let synthetic = capture(PID);
    let jpeg = cerebellum_core::serde_base64::encode(&synthetic.jpeg);
    let body = keyed_read(&planes, true, synthetic).await;
    assert_eq!(source.0.load(Ordering::Relaxed), 1);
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
    let planes = planes(storage.clone(), source.clone(), true);
    let body = keyed_read(&planes, true, capture(PID)).await;
    assert_eq!(source.0.load(Ordering::Relaxed), 1);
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
    let planes = planes(storage.clone(), Arc::new(Shell::default()), false);
    let body = keyed_read(&planes, false, capture(PID)).await;
    assert_eq!(body["structuredContent"]["outcome"], "completed");
    assert!(body["structuredContent"].get("image").is_none());
    assert_eq!(recorded_result(&storage)["image_returned"], false);
}

#[tokio::test]
async fn capture_owner_is_reported_without_changing_custody_release() {
    use super::super::{ImageReadPlan, LegacyReadBackend, ReadBackend};
    use cerebellum_computer::app_state::ReadStateSummary;

    for (owning_pid, expected_owner) in [(PID, true), (PID + 1, false)] {
        let storage = InMemoryJournalStorage::new();
        let planes = planes(storage.clone(), Arc::new(Shell::default()), false);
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
                    synthetic_capture: Some(synthetic),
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
