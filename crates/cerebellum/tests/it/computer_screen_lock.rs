//! A locked screen, refused by name.
//!
//! macOS hides every application's interface from the accessibility API while
//! the screen is locked, though the windows stay listed. Unchecked, a state
//! read returns an empty tree that looks like an empty application, an element
//! lookup finds nothing, and keystrokes land nowhere anyone can confirm. These
//! tests inject the lock state through the platform driver and drive
//! `ComputerPlane::serve` in withholding mode, so every reply shown here also
//! passed its row's result schema.

use super::support;
use crate::support::HANG_GUARD;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cerebellum::cingulate_client::ScriptedAnswer;
use cerebellum::computer_capability::apps::TargetResolver;
use cerebellum::computer_capability::image_freshness::{ImageFreshnessSource, WindowVisibility};
use cerebellum::computer_capability::{
    servable, ComputerPlane, ResultSchemaEnforcement, ServeContext,
};
use cerebellum::computer_grants::{AppCode, ConsentContext, GrantNeed};
use cerebellum::management::ManagementPlane;
use cerebellum_computer::app_state::image::ImageMapping;
use cerebellum_computer::app_state::session::RegisteredImage;
use cerebellum_computer::app_state::source::{AppStateSource, ReadBounds};
use cerebellum_computer::capture::InMemoryCaptureBackend;
use cerebellum_computer::platform::{
    AccessibilityTreeRequest, AccessibilityTreeResult, AttendancePreconditionRequest,
    AttendancePreconditionResult, CapabilityAdvertisementContext, CapabilityDeclaration,
    DispatchResult, DriverError, EffectObservationRequest, EffectObservationResult, EffectStatus,
    ElementResolutionRequest, ElementResolutionResult, FocusQueryRequest, FocusQueryResult,
    FrontingSnapshot, GlobalDispatchRequest, GlobalScrollGuard, HeldStateDisposition,
    InputObservationRequest, InputObservationResult, InputObserverLiveness, PlatformDriver,
    ProcessEventRefusal, ProcessGrant, SemanticDispatchRequest, SequencePostFailure,
    SyntheticAction, SyntheticDispatchRequest, TargetResolution,
};
use cerebellum_core::clock::FakeClock;
use serde_json::{json, Value};
use support::computer::{
    caller, focused_text_desk, grant, identity, relayed, Desk, InjectedCode, ScriptedCarrier,
    GRANTEE, TARGET_BUNDLE_ID,
};

/// What the platform reports about the screen, shared by every driver the
/// plane builds so a test can lock the screen between two reads of it.
#[derive(Clone)]
struct LockState(Arc<Mutex<(Option<bool>, Option<usize>)>>);

impl LockState {
    fn new(state: Option<bool>) -> Self {
        Self(Arc::new(Mutex::new((state, None))))
    }

    fn set(&self, state: Option<bool>) {
        *self.0.lock().unwrap() = (state, None);
    }

    /// Lock the screen once it has been read `readings` more times.
    fn lock_after(&self, readings: usize) {
        self.0.lock().unwrap().1 = Some(readings);
    }

    fn read(&self) -> Option<bool> {
        let mut state = self.0.lock().unwrap();
        match state.1 {
            Some(0) => *state = (Some(true), None),
            Some(left) => state.1 = Some(left - 1),
            None => {}
        }
        state.0
    }
}

/// A driver reporting the injected lock state and recording every dispatch
/// it is asked for, semantic, per-process or global. Any recorded dispatch
/// means something was posted.
#[derive(Clone)]
struct LockDriver {
    lock: LockState,
    posted: Arc<Mutex<Vec<&'static str>>>,
    sequence: Arc<Mutex<Sequence>>,
}

/// A stand-in for a native event sequence: it asks for a stop before every
/// post, as the native ones do, and releases what it holds when it stops.
#[derive(Default)]
struct Sequence {
    /// Lock the screen once this many posts were made.
    lock_after_posts: Option<u64>,
    posts: u64,
    releases: u64,
}

impl LockDriver {
    /// Post `events` presses or wheel steps, each press with its release.
    fn post(
        &self,
        events: u64,
        held: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<DispatchResult, DriverError> {
        let mut pressed = false;
        let steps = if held { events * 2 } else { events };
        for step in 0..steps {
            if cancelled() {
                let mut sequence = self.sequence.lock().unwrap();
                sequence.releases += u64::from(pressed);
                return Err(DriverError::SyntheticDispatchFailed(SequencePostFailure {
                    posts_returned: step,
                    refusal: ProcessEventRefusal::Cancelled,
                    held_state: if pressed {
                        HeldStateDisposition::Released { posts_returned: 1 }
                    } else {
                        HeldStateDisposition::NoneHeld
                    },
                }));
            }
            let mut sequence = self.sequence.lock().unwrap();
            sequence.posts += 1;
            pressed = held && !pressed;
            if sequence.lock_after_posts == Some(sequence.posts) {
                self.lock.set(Some(true));
            }
        }
        Ok(DispatchResult {
            accepted_by_platform: true,
            effect_status: EffectStatus::EffectIndeterminate,
            unreadable_subtrees: 0,
            delivery_posts_returned: steps,
            delivery_generation_verifications: steps + 1,
        })
    }
}

impl PlatformDriver for LockDriver {
    fn capability_declarations(
        &self,
        _context: &CapabilityAdvertisementContext,
    ) -> Vec<CapabilityDeclaration> {
        Vec::new()
    }
    fn read_accessibility_tree(
        &mut self,
        _request: AccessibilityTreeRequest,
    ) -> Result<AccessibilityTreeResult, DriverError> {
        Err(DriverError::Unsupported("test reads no tree"))
    }
    fn resolve_element(
        &mut self,
        _request: ElementResolutionRequest,
    ) -> Result<ElementResolutionResult, DriverError> {
        Err(DriverError::Unsupported("test resolves no element"))
    }
    fn dispatch_semantic(
        &mut self,
        _leave: cerebellum_computer::dispatch::MayAct,
        _request: SemanticDispatchRequest,
    ) -> Result<DispatchResult, DriverError> {
        self.posted.lock().unwrap().push("semantic");
        Err(DriverError::Unsupported(
            "test dispatches nothing semantically",
        ))
    }
    fn dispatch_per_pid(
        &mut self,
        _leave: cerebellum_computer::dispatch::MayAct,
        request: SyntheticDispatchRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<DispatchResult, DriverError> {
        self.posted.lock().unwrap().push("per_pid");
        let presses = match &request.action {
            SyntheticAction::TypeText { text } => text.chars().count() as u64,
            _ => 1,
        };
        self.post(presses, true, cancelled)
    }
    fn accept_global_scroll_guard(&mut self, _guard: GlobalScrollGuard) -> bool {
        true
    }
    fn dispatch_global(
        &mut self,
        _leave: cerebellum_computer::dispatch::MayAct,
        _request: GlobalDispatchRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<DispatchResult, DriverError> {
        self.posted.lock().unwrap().push("global");
        self.post(3, false, cancelled)
    }
    fn query_focus(
        &mut self,
        _request: FocusQueryRequest,
    ) -> Result<FocusQueryResult, DriverError> {
        Ok(FocusQueryResult {
            matches_target: true,
        })
    }
    fn fronting_snapshot(
        &mut self,
        _target: &ProcessGrant,
    ) -> Result<FrontingSnapshot, DriverError> {
        Err(DriverError::Unsupported("test captures no fronting state"))
    }
    fn input_observer_liveness(&self) -> InputObserverLiveness {
        InputObserverLiveness {
            session_tap_live: true,
            raw_hid_live: true,
            self_echo_filter_live: true,
        }
    }
    fn observe_input(
        &mut self,
        _request: InputObservationRequest,
    ) -> Result<InputObservationResult, DriverError> {
        Ok(InputObservationResult {
            human_or_ambiguous_input: false,
            detection_latency_ms: 1,
        })
    }
    fn observe_effect(
        &mut self,
        _request: EffectObservationRequest,
    ) -> Result<EffectObservationResult, DriverError> {
        Ok(EffectObservationResult {
            status: EffectStatus::EffectIndeterminate,
            failure_reason: Some("post_condition_undeclarable".to_string()),
        })
    }
    fn verify_attendance(
        &mut self,
        _request: AttendancePreconditionRequest,
    ) -> Result<AttendancePreconditionResult, DriverError> {
        Ok(AttendancePreconditionResult {
            valid: true,
            lease_generation: Some("lease-1".to_string()),
            age_ms: Some(1),
        })
    }
    fn session_locked(&self) -> Option<bool> {
        self.lock.read()
    }
}

/// A resolver that counts how often an application name was resolved, so a
/// test can show a refused call never got as far as resolving its target.
#[derive(Clone, Default)]
struct CountingResolver(Arc<AtomicUsize>);

impl TargetResolver for CountingResolver {
    fn resolve(&self, _bundle_identity: &str) -> TargetResolution {
        self.0.fetch_add(1, Ordering::SeqCst);
        TargetResolution::Resolved(grant())
    }

    fn app_code(&self, _grant: &ProcessGrant) -> Arc<dyn AppCode> {
        Arc::new(InjectedCode::default())
    }
}

type Plane = ComputerPlane<InMemoryCaptureBackend, LockDriver>;

struct Rig {
    lock: LockState,
    posted: Arc<Mutex<Vec<&'static str>>>,
    sequence: Arc<Mutex<Sequence>>,
    resolves: Arc<AtomicUsize>,
    desk: Desk,
    plane: Plane,
    management: Arc<ManagementPlane>,
    activity: cerebellum_core::activity::ActivityLog,
}

/// The fixture application frontmost with a plain text field focused, no
/// grant held, and the screen in `lock`.
fn rig(lock: Option<bool>) -> Rig {
    let lock = LockState::new(lock);
    let posted = Arc::new(Mutex::new(Vec::new()));
    let desk = focused_text_desk();
    let sequence = Arc::<Mutex<Sequence>>::default();
    let driver = LockDriver {
        lock: lock.clone(),
        posted: Arc::clone(&posted),
        sequence: Arc::clone(&sequence),
    };
    let activity = cerebellum_core::activity::ActivityLog::in_memory();
    let plane = ComputerPlane::with_synthetic_driver_and_result_schema_enforcement(
        ResultSchemaEnforcement::Withhold,
        move || driver.clone(),
    )
    .with_activity(activity.clone())
    .with_permission_liveness(super::support::computer::live_permissions())
    .with_app_state_source(desk.source())
    // Admitted so a keystroke into a background target reaches the fronting
    // question; no test here fronts anything unless it asks for that.
    .with_fronting_bracket_admitted(true);
    let resolver = CountingResolver::default();
    let resolves = Arc::clone(&resolver.0);
    Rig {
        lock,
        posted,
        sequence,
        resolves,
        desk,
        plane,
        management: Arc::new(ManagementPlane::new(Arc::new(resolver))),
        activity,
    }
}

async fn serve(rig: &Rig, name: &str, arguments: &Value, consent: ConsentContext) -> Value {
    serve_capturing(
        rig,
        name,
        arguments,
        consent,
        InMemoryCaptureBackend::default(),
    )
    .await
}

async fn serve_capturing(
    rig: &Rig,
    name: &str,
    arguments: &Value,
    consent: ConsentContext,
    backend: InMemoryCaptureBackend,
) -> Value {
    let clock = FakeClock::new();
    let reply = rig
        .plane
        .serve(
            servable(name).expect("the row is served"),
            arguments,
            ServeContext {
                cancel: cerebellum::CancelHandle::pending(),
                grantee: GRANTEE,
                identity: identity(),
                management: &rig.management,
                consent,
                clock: &clock,
                now_ms: 10,
            },
            |_| backend,
        )
        .await
        .unwrap_or_else(|error| panic!("{name} replied outside its row: {error:?}"));
    assert!(
        rig.plane.result_schema_findings().is_empty(),
        "{name}: {:?}",
        rig.plane.result_schema_findings()
    );
    reply
}

/// One well-formed request for every served row.
fn every_row() -> Vec<(&'static str, Value)> {
    let point = json!({"x": 1, "y": 1});
    vec![
        ("computer.read_state", json!({"target": TARGET_BUNDLE_ID})),
        ("computer.press_element", json!({"element_id": "e1"})),
        (
            "computer.press_point",
            json!({"image_id": "i1", "x": 1, "y": 1}),
        ),
        (
            "computer.write_text",
            json!({"element_id": "e1", "text": "hi", "write_mode": "replace_value"}),
        ),
        (
            "computer.type",
            json!({"target": TARGET_BUNDLE_ID, "text": "hi"}),
        ),
        (
            "computer.keys",
            json!({"target": TARGET_BUNDLE_ID, "keys": ["s"]}),
        ),
        (
            "computer.takeover_move",
            json!({"image_id": "i1", "to": point}),
        ),
        (
            "computer.takeover_drag",
            json!({"image_id": "i1", "from": point, "to": point}),
        ),
        (
            "computer.takeover_scroll",
            json!({"target": TARGET_BUNDLE_ID, "axis": "vertical", "amount_lines": 1}),
        ),
        (
            "computer.wait",
            json!({
                "app": TARGET_BUNDLE_ID,
                "predicate": {"kind": "element_present", "element": {"Identifier": "ready"}},
                "timeout_ms": 0,
            }),
        ),
    ]
}

fn assert_screen_locked(name: &str, reply: &Value) {
    assert_eq!(reply["outcome"], "screen_locked", "{name}: {reply}");
    assert_eq!(reply["reason"], "screen_locked", "{name}: {reply}");
    let remedy = reply["remedy"].as_str().unwrap_or_default();
    assert!(
        remedy.contains("unlocked") && remedy.contains("browser_use"),
        "{name}: the remedy names neither way on: {reply}"
    );
    assert!(
        remedy.contains("don't retry in a loop"),
        "{name}: the remedy does not say to wait for the unlock: {reply}"
    );
    assert_eq!(
        remedy.contains("macOS"),
        cfg!(target_os = "macos"),
        "{name}: the remedy explains another system: {reply}"
    );
    assert!(
        reply.get("screen_lock_state").is_none(),
        "{name}: a known lock state is not disclosed as unknown: {reply}"
    );
}

async fn until(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(HANG_GUARD, async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the condition came true");
}

fn prepare_scroll_recipient(desk: &Desk) {
    let mut state = desk.state();
    state.real_cursor = Some((10.0, 20.0));
    state.system_wide_hit = Some((2, Some(grant().pid)));
    state.element_windows.insert(2, 77);
    state.pointer_window_override = Some(Some(77));
}

/// A locked screen refuses every row by name, and the refusal comes first:
/// no application is resolved, nobody is asked, no element is read, pressed,
/// written or hit-tested, nothing is posted, and each call logs only a refusal.
///
/// The carrier would answer every question with an allow, so a call that did
/// reach the consent step would be admitted and show up here as a question
/// and a resolution rather than hang.
#[tokio::test]
async fn a_locked_screen_refuses_every_row_before_resolving_asking_or_posting() {
    let rig = rig(Some(true));
    prepare_scroll_recipient(&rig.desk);
    let carrier = ScriptedCarrier::answering(&["allow_30m"; 20]);
    for (name, arguments) in every_row() {
        let reply = serve(&rig, name, &arguments, relayed(&carrier)).await;
        assert_screen_locked(name, &reply);
    }

    assert!(
        carrier.questions().is_empty(),
        "a locked call asked the person"
    );
    assert_eq!(
        rig.resolves.load(Ordering::SeqCst),
        0,
        "a locked call resolved its application"
    );
    assert!(
        rig.posted.lock().unwrap().is_empty(),
        "a locked call posted"
    );
    {
        let desk = rig.desk.state();
        assert!(desk.presses.is_empty(), "a locked call pressed");
        assert!(desk.writes.is_empty(), "a locked call wrote");
        assert!(desk.hit_scopes.is_empty(), "a locked call hit-tested");
        assert_eq!(desk.focus_reads, 0, "a locked call read focus");
        assert_eq!(desk.cursor_reads, 0, "a locked call read the real cursor");
        assert_eq!(
            desk.pointer_recipient_queries, 0,
            "a locked call queried a pointer recipient"
        );
        assert!(
            desk.pointer_prewarm_deadlines.is_empty(),
            "a locked call prepared the recipient helper"
        );
    }
    let rows = super::support::computer::activity_rows(&rig.activity);
    for (name, _) in every_row() {
        let notes: Vec<_> = rows.iter().filter(|row| row["what"] == name).collect();
        assert_eq!(notes.len(), 1, "{name}: {notes:?}");
        assert_eq!(notes[0]["do"], "note");
        assert_eq!(notes[0]["how"], "screen_locked");
    }
}

/// The screen locks while the call waits for the person's answer: the answer
/// is kept, the call refuses `screen_locked` without acting, and once the
/// screen is unlocked the retry goes through on the grant just made, with no
/// second question.
#[tokio::test]
async fn a_lock_during_the_consent_wait_refuses_after_the_answer_and_the_grant_survives() {
    for name in ["computer.type", "computer.read_state", "computer.wait"] {
        let rig = rig(Some(false));
        let carrier = ScriptedCarrier::default();
        let arguments = every_row()
            .into_iter()
            .find(|(row, _)| *row == name)
            .unwrap()
            .1;

        let answering = {
            let carrier = carrier.clone();
            let lock = rig.lock.clone();
            async move {
                until(|| carrier.questions().len() == 1).await;
                lock.set(Some(true));
                assert!(
                    carrier.answer_next(ScriptedAnswer::Answered(json!({"decision": "allow_30m"})))
                );
            }
        };
        let (reply, ()) = tokio::join!(serve(&rig, name, &arguments, relayed(&carrier)), answering);
        assert_screen_locked(name, &reply);
        assert!(rig.posted.lock().unwrap().is_empty(), "{name} posted");
        assert_eq!(rig.desk.state().focus_reads, 0, "{name} read focus");

        let need = GrantNeed::App {
            bundle_identity: TARGET_BUNDLE_ID.to_string(),
            display_name: TARGET_BUNDLE_ID.to_string(),
            code: Arc::new(InjectedCode::default()),
        };
        assert!(
            rig.management
                .apps
                .computer_grants()
                .holds(&caller(), &need),
            "{name}: the answer given during the wait was lost"
        );

        if name == "computer.type" {
            rig.lock.set(Some(false));
            let retried = serve(&rig, name, &arguments, relayed(&carrier)).await;
            assert_eq!(retried["outcome"], "delivery_unconfirmed", "{retried}");
            assert_eq!(*rig.posted.lock().unwrap(), ["per_pid"]);
            assert_eq!(carrier.questions().len(), 1, "the retry asked again");
        }
    }
}

/// Lock the screen once the pending question appears, then answer it allow.
async fn lock_then_allow(
    carrier: &ScriptedCarrier,
    lock: &LockState,
    question: usize,
    choice: &str,
) {
    until(|| carrier.questions().len() == question).await;
    lock.set(Some(true));
    assert!(carrier.answer_next(ScriptedAnswer::Answered(json!({"decision": choice}))));
}

/// The element- and point-addressed rows ask for their application's grant
/// on the session's own process, and are re-checked after that wait too:
/// nothing is pressed, written or hit-tested once the screen locked.
#[tokio::test]
async fn a_lock_during_the_wait_of_an_element_or_point_action_refuses_before_acting() {
    for name in [
        "computer.press_element",
        "computer.write_text",
        "computer.press_point",
    ] {
        let rig = rig(Some(false));
        let conversation = identity().conversation_key;
        let sessions = rig.management.apps.app_state_sessions();
        // A read recorded straight into the session, so its ids and image
        // exist without the read having asked for (and held) the grant.
        let raw = rig
            .desk
            .read_app_state(&grant(), ReadBounds::default())
            .expect("the desk reads");
        let read = sessions.observe(&conversation, &grant(), &raw);
        let field = read.roots[0].children[0]
            .element_id
            .clone()
            .expect("the text field is numbered");
        // Registered with its window, and the hit element placed in that
        // window, so only the lock stands between the point and a press.
        let image_id = sessions.register_window_image(
            &conversation,
            RegisteredImage {
                bundle_identity: TARGET_BUNDLE_ID.to_string(),
                pid: grant().pid,
                process_generation: grant().process_generation_evidence,
                width_px: 100,
                height_px: 100,
                mapping: ImageMapping::for_window(
                    (0.0, 0.0),
                    (100.0, 100.0),
                    (100, 100),
                    (100, 100),
                )
                .expect("a whole-window mapping"),
            },
            77,
        );
        rig.desk.state().application_hit = Some((2, Some(grant().pid)));
        rig.desk.state().element_windows.insert(2, 77);
        let arguments = match name {
            "computer.press_element" => json!({"element_id": field}),
            "computer.write_text" => {
                json!({"element_id": field, "text": "hi", "write_mode": "replace_value"})
            }
            _ => json!({"image_id": image_id, "x": 5, "y": 5}),
        };

        let carrier = ScriptedCarrier::default();
        let (reply, ()) = tokio::join!(
            serve(&rig, name, &arguments, relayed(&carrier)),
            lock_then_allow(&carrier, &rig.lock, 1, "allow_30m")
        );
        assert_screen_locked(name, &reply);
        let desk = rig.desk.state();
        assert!(desk.presses.is_empty(), "{name} pressed");
        assert!(desk.writes.is_empty(), "{name} wrote");
        assert!(desk.hit_scopes.is_empty(), "{name} hit-tested");
        assert!(rig.posted.lock().unwrap().is_empty(), "{name} posted");
    }
}

/// A shortcut sent to a background app can temporarily bring it to the front,
/// requiring whole-computer permission. That approval still never permits
/// synthesizing keystrokes while the screen is locked.
#[tokio::test]
async fn a_lock_after_takeover_is_granted_refuses_background_chords_before_posting() {
    let rig = rig(Some(false));
    support::computer::grant_app(&rig.management).await;
    rig.desk.state().frontmost = Some(grant().pid + 1);
    let carrier = ScriptedCarrier::default();
    let consent = relayed(&carrier);
    let cancel = cerebellum::CancelHandle::pending();
    let (admitted, ()) = tokio::join!(
        rig.management
            .apps
            .computer_grants()
            .require(&GrantNeed::Takeover, &consent, &cancel),
        lock_then_allow(&carrier, &rig.lock, 1, "computer_30m")
    );
    admitted.unwrap();
    let reply = serve(
        &rig,
        "computer.keys",
        &json!({"target": TARGET_BUNDLE_ID, "keys": ["command", "a"]}),
        relayed(&carrier),
    )
    .await;
    assert_screen_locked("computer.keys", &reply);
    assert_eq!(carrier.questions().len(), 1);
    assert!(rig.posted.lock().unwrap().is_empty(), "the shortcut posted");
}

/// The takeover grant's wait is re-checked the same way: a pointer row whose
/// question was answered after the screen locked posts nothing.
/// Its initial unlocked placement must not be repeated after that wait.
#[tokio::test]
async fn a_lock_during_the_takeover_wait_refuses_before_placing_or_posting() {
    let rig = rig(Some(false));
    prepare_scroll_recipient(&rig.desk);
    let carrier = ScriptedCarrier::default();
    let arguments = json!({"target": TARGET_BUNDLE_ID, "axis": "vertical", "amount_lines": 1});
    let answering = {
        let carrier = carrier.clone();
        let lock = rig.lock.clone();
        let desk = rig.desk.clone();
        async move {
            until(|| carrier.questions().len() == 1).await;
            let queries_before_lock = {
                let state = desk.state();
                (
                    state.cursor_reads,
                    state.pointer_recipient_queries,
                    state.hit_scopes.len(),
                )
            };
            assert!(
                queries_before_lock.0 > 0 && queries_before_lock.1 > 0,
                "the unlocked placement must identify its recipient before asking"
            );
            lock.set(Some(true));
            assert!(carrier.answer_next(ScriptedAnswer::Answered(
                json!({"decision": "computer_30m"})
            )));
            queries_before_lock
        }
    };
    let (reply, queries_before_lock) = tokio::join!(
        serve(
            &rig,
            "computer.takeover_scroll",
            &arguments,
            relayed(&carrier)
        ),
        answering
    );
    assert_screen_locked("computer.takeover_scroll", &reply);
    {
        let state = rig.desk.state();
        assert_eq!(
            (
                state.cursor_reads,
                state.pointer_recipient_queries,
                state.hit_scopes.len()
            ),
            queries_before_lock,
            "the locked call queried or placed its recipient again after the takeover wait"
        );
    }
    assert!(rig.posted.lock().unwrap().is_empty(), "the scroll posted");
    assert_eq!(
        carrier.questions()[0]["params"]["target"]["kind"],
        "machine",
        "the question answered was the takeover grant's"
    );
}

/// A lock state that cannot be read does not stop the call, but the reply
/// says so, because a blind read looks exactly like an empty application.
/// A state read as unlocked carries no such disclosure.
#[tokio::test]
async fn an_unreadable_lock_state_proceeds_and_is_disclosed() {
    let carrier = ScriptedCarrier::answering(&["allow_30m"; 4]);
    for (state, disclosed) in [(None, true), (Some(false), false)] {
        let rig = rig(state);
        let read = serve(
            &rig,
            "computer.read_state",
            &json!({"target": TARGET_BUNDLE_ID}),
            relayed(&carrier),
        )
        .await;
        assert_eq!(read["outcome"], "completed", "{read}");
        let typed = serve(
            &rig,
            "computer.type",
            &json!({"target": TARGET_BUNDLE_ID, "text": "hi"}),
            relayed(&carrier),
        )
        .await;
        assert_eq!(typed["outcome"], "delivery_unconfirmed", "{typed}");
        assert_eq!(*rig.posted.lock().unwrap(), ["per_pid"]);

        for reply in [&read, &typed] {
            if disclosed {
                assert_eq!(reply["screen_lock_state"], "unknown", "{reply}");
            } else {
                assert!(reply.get("screen_lock_state").is_none(), "{reply}");
            }
        }
    }
}

/// Serve one call while the screen starts unlocked, and check that every
/// effect it began has an end with the call's outcome.
async fn serve_recorded(rig: &Rig, name: &str, arguments: &Value) -> Value {
    let before = activity_for(rig, name).len();
    let carrier = ScriptedCarrier::answering(&["computer_30m"]);
    let reply = serve(rig, name, arguments, relayed(&carrier)).await;
    let activity = activity_for(rig, name);
    let rows = &activity[before..];
    assert!(!rows.is_empty(), "{name} wrote no activity");
    for begin in rows.iter().filter(|row| row["do"] == "begin") {
        let ends: Vec<_> = rows
            .iter()
            .filter(|row| row["do"] == "end" && row["id"] == begin["id"])
            .collect();
        assert_eq!(ends.len(), 1, "{name}: unmatched effect: {rows:?}");
        assert_eq!(ends[0]["how"], reply["outcome"], "{name}: {rows:?}");
    }
    reply
}

fn activity_for(rig: &Rig, capability: &str) -> Vec<Value> {
    let rows = super::support::computer::activity_rows(&rig.activity);
    rows.iter()
        .filter(|line| {
            line["what"] == capability
                || line["do"] == "end"
                    && rows.iter().any(|begin| {
                        begin["do"] == "begin"
                            && begin["what"] == capability
                            && begin["id"] == line["id"]
                    })
        })
        .cloned()
        .collect()
}

/// Read the desk's window into the session and return its text field's id.
fn seen_field(rig: &Rig) -> String {
    let raw = rig
        .desk
        .read_app_state(&grant(), ReadBounds::default())
        .expect("the desk reads");
    rig.management
        .apps
        .app_state_sessions()
        .observe(&identity().conversation_key, &grant(), &raw)
        .roots[0]
        .children[0]
        .element_id
        .clone()
        .expect("the text field is numbered")
}

/// Let the desk's text field be pressed and written.
fn offer_press(desk: &Desk) {
    let mut state = desk.state();
    let field = state.elements.get_mut(&2).expect("the text field");
    field.facts.actions.push("AXPress".into());
    field.facts.value_settable = true;
}

/// The screen locks between two posts of a typed text, a shortcut and a
/// scroll. The rest is never posted, a held key is released, and the reply
/// says that some input may have arrived rather than that nothing happened.
#[tokio::test]
async fn a_lock_between_posts_stops_the_sequence_and_says_input_was_sent() {
    for (name, arguments, lock_after, releases) in [
        (
            "computer.type",
            json!({"target": TARGET_BUNDLE_ID, "text": "abcdef"}),
            4,
            0,
        ),
        (
            "computer.keys",
            json!({"target": TARGET_BUNDLE_ID, "keys": ["control", "j"]}),
            1,
            1,
        ),
        (
            "computer.takeover_scroll",
            json!({"target": TARGET_BUNDLE_ID, "axis": "vertical", "amount_lines": 3}),
            2,
            0,
        ),
    ] {
        let rig = rig(Some(false));
        prepare_scroll_recipient(&rig.desk);
        support::computer::grant_app(&rig.management).await;
        rig.sequence.lock().unwrap().lock_after_posts = Some(lock_after);

        let reply = serve_recorded(&rig, name, &arguments).await;

        assert_screen_locked(name, &reply);
        let activity = activity_for(&rig, name);
        assert_eq!(activity.len(), 2, "{activity:?}");
        assert_eq!(activity[0]["do"], "begin", "{activity:?}");
        assert_eq!(activity[1]["do"], "end", "{activity:?}");
        assert_eq!(activity[0]["id"], activity[1]["id"]);
        assert_eq!(activity[1]["how"], "screen_locked", "{activity:?}");
        {
            let sequence = rig.sequence.lock().unwrap();
            assert_eq!(sequence.posts, lock_after, "{name} posted after the lock");
            assert_eq!(sequence.releases, releases, "{name}");
        }
        assert_eq!(reply["posts_returned"], lock_after, "{name}: {reply}");
        assert_ne!(reply["effect_status"], "not_dispatched", "{name}: {reply}");
        let remedy = reply["remedy"].as_str().unwrap();
        assert!(
            remedy.contains("may already have reached"),
            "{name}: {reply}"
        );
        assert!(!remedy.contains("nothing was done"), "{name}: {reply}");
        assert_eq!(
            remedy.contains("was released"),
            releases > 0,
            "{name}: {reply}"
        );
    }
}

/// The screen locks after the call was admitted and before its first input,
/// while the module is checking where input would go. The reply says nothing was sent.
#[tokio::test]
async fn a_lock_before_the_first_input_sends_nothing_and_says_so() {
    for name in [
        "computer.type",
        "computer.press_element",
        "computer.write_text",
    ] {
        let rig = rig(Some(false));
        support::computer::grant_app(&rig.management).await;
        offer_press(&rig.desk);
        let field = seen_field(&rig);
        // The one reading that admits the call is still unlocked.
        rig.lock.lock_after(1);
        let arguments = match name {
            "computer.type" => json!({"target": TARGET_BUNDLE_ID, "text": "hi"}),
            "computer.press_element" => json!({"element_id": field}),
            _ => json!({"element_id": field, "text": "hi", "write_mode": "replace_value"}),
        };

        let reply = serve_recorded(&rig, name, &arguments).await;

        assert_screen_locked(name, &reply);
        let activity = activity_for(&rig, name);
        assert_eq!(activity.len(), 1, "{activity:?}");
        assert_eq!(activity[0]["do"], "note", "{activity:?}");
        assert_eq!(activity[0]["how"], "screen_locked", "{activity:?}");
        assert!(
            reply["remedy"]
                .as_str()
                .unwrap()
                .contains("nothing was done"),
            "{name}: {reply}"
        );
        assert_eq!(rig.sequence.lock().unwrap().posts, 0, "{name} posted");
        let desk = rig.desk.state();
        assert!(desk.presses.is_empty(), "{name} pressed");
        assert!(desk.writes.is_empty(), "{name} wrote");
    }
}

/// The screen locks right after a press or a key press landed. The action
/// itself stands, but the interface the lock hides is not reported as its
/// effect, and does not become what later replies are compared with.
#[tokio::test]
async fn a_hidden_interface_is_not_reported_as_an_actions_effect() {
    for name in ["computer.press_element", "computer.keys"] {
        let rig = rig(Some(false));
        support::computer::grant_app(&rig.management).await;
        let field = seen_field(&rig);
        let hide = {
            let (lock, desk) = (rig.lock.clone(), rig.desk.clone());
            move || {
                lock.set(Some(true));
                desk.state().roots.clear();
            }
        };
        let arguments = if name == "computer.keys" {
            // The first read of the application after the posts.
            rig.desk.state().on_app_read = Some(support::computer::DeskHook(Arc::new(hide)));
            json!({"target": TARGET_BUNDLE_ID, "keys": ["j"]})
        } else {
            offer_press(&rig.desk);
            rig.desk.state().on_press = Some(support::computer::DeskHook(Arc::new(hide)));
            json!({"element_id": field})
        };

        let reply = serve_recorded(&rig, name, &arguments).await;

        let expected = if name == "computer.keys" {
            "delivery_unconfirmed"
        } else {
            "completed"
        };
        assert_eq!(reply["outcome"], expected, "{name}: {reply}");
        let text = reply["state_text"].as_str().unwrap();
        assert!(text.contains("The screen locked while"), "{name}: {reply}");
        assert!(!text.contains("Removed element"), "{name}: {reply}");
        let kept = rig
            .management
            .apps
            .app_state_sessions()
            .latest(&identity().conversation_key, &grant())
            .expect("the read before the action is kept");
        assert_eq!(kept.roots.len(), 1, "{name}: the hidden tree was adopted");
    }
}

/// The screen locks while an application is read. Its interface then reads
/// as empty, which is refused by name rather than shown as an application
/// with no window, and is not kept as this conversation's last read.
#[tokio::test]
async fn a_state_read_taken_across_a_lock_is_thrown_away() {
    let rig = rig(Some(false));
    support::computer::grant_app(&rig.management).await;
    let (lock, desk) = (rig.lock.clone(), rig.desk.clone());
    rig.desk.state().on_app_read = Some(support::computer::DeskHook(Arc::new(move || {
        lock.set(Some(true));
        desk.state().roots.clear();
    })));

    let reply = serve_recorded(
        &rig,
        "computer.read_state",
        &json!({"target": TARGET_BUNDLE_ID}),
    )
    .await;

    assert_screen_locked("computer.read_state", &reply);
    assert!(reply.get("state_text").is_none(), "{reply}");
    assert!(rig
        .management
        .apps
        .app_state_sessions()
        .latest(&identity().conversation_key, &grant())
        .is_none());
}

/// A list of applications read across the lock is withheld.
#[tokio::test]
async fn a_list_of_applications_read_across_a_lock_is_withheld() {
    let rig = rig(Some(false));
    rig.desk.state().running = Some(Vec::new());
    rig.lock.lock_after(1);

    let reply = serve_recorded(&rig, "computer.list_apps", &json!({})).await;

    assert_screen_locked("computer.list_apps", &reply);
    assert!(reply.get("apps").is_none(), "{reply}");
    let activity = activity_for(&rig, "computer.list_apps");
    assert_eq!(activity.len(), 1, "{activity:?}");
    assert_eq!(activity[0]["do"], "note", "{activity:?}");
    assert_eq!(activity[0]["how"], "screen_locked", "{activity:?}");
}

/// A batch of presses stops at the step the lock came before, and its reply
/// keeps the step that was made.
#[tokio::test]
async fn a_batch_of_presses_stops_at_the_step_after_a_lock() {
    let rig = rig(Some(false));
    support::computer::grant_app(&rig.management).await;
    let field = seen_field(&rig);
    offer_press(&rig.desk);
    let lock = rig.lock.clone();
    rig.desk.state().on_press = Some(support::computer::DeskHook(Arc::new(move || {
        lock.set(Some(true));
    })));

    let reply = serve_recorded(
        &rig,
        "computer.press_element",
        &json!({"element_ids": [field, field]}),
    )
    .await;

    assert_screen_locked("computer.press_element", &reply);
    assert_eq!(rig.desk.state().presses, [2], "{reply}");
    assert_eq!(reply["steps"][0]["outcome"], "completed", "{reply}");
    assert_eq!(reply["stopped_at"], 2, "{reply}");
    let remedy = reply["remedy"].as_str().unwrap();
    assert!(remedy.contains("after 1 step was done"), "{reply}");
    assert!(!remedy.contains("nothing was done"), "{reply}");
}

/// A visible window whose visibility is read before the picture is taken and
/// again afterwards; the screen locks at one of the two readings.
struct LockingFreshness {
    lock: LockState,
    lock_at: usize,
    readings: AtomicUsize,
}

impl ImageFreshnessSource for LockingFreshness {
    fn inspect(&self, _: &ProcessGrant, _: Option<&str>) -> (bool, WindowVisibility) {
        if self.readings.fetch_add(1, Ordering::SeqCst) + 1 == self.lock_at {
            self.lock.set(Some(true));
        }
        (false, WindowVisibility::FullyVisible)
    }
}

/// The screen locks while a window's picture is taken. The text read before
/// it stands; the picture is withheld and the reply says why.
#[tokio::test]
async fn a_picture_taken_across_a_lock_is_withheld_and_the_text_stands() {
    for lock_at in [1, 2] {
        let mut rig = rig(Some(false));
        rig.plane = rig
            .plane
            .with_image_freshness_source(Arc::new(LockingFreshness {
                lock: rig.lock.clone(),
                lock_at,
                readings: AtomicUsize::new(0),
            }));
        support::computer::grant_app(&rig.management).await;
        let backend =
            super::computer_read_state::capturing(super::computer_read_state::jpeg(1250, 750, 64));

        let reply = serve_capturing(
            &rig,
            "computer.read_state",
            &json!({"target": TARGET_BUNDLE_ID, "include_image": true}),
            ConsentContext::without_carrier(caller()),
            backend,
        )
        .await;

        assert_eq!(reply["outcome"], "completed", "{reply}");
        assert!(reply.get("image").is_none(), "locked at {lock_at}: {reply}");
        assert!(reply["image_unavailable"]["reason"].is_string(), "{reply}");
        let text = reply["state_text"].as_str().unwrap();
        assert!(text.contains("Fixture"), "{reply}");
        assert!(text.contains("The screen locked while"), "{reply}");
    }
}
