//! Serving the takeover actions over the wire: moving, dragging and scrolling
//! with the real pointer.
//!
//! Every test drives `ComputerPlane::serve` in withholding mode, so a reply
//! its row does not declare fails the test, and asserts on what the platform
//! driver was asked to post rather than on the outcome alone.
//!
//! The driver here runs the observed-mode gates the macOS driver runs, through
//! the same shared helpers: the idle gate before anything is posted, the seize
//! watcher and the frontmost check before every post, and the paired release
//! of a held button when a sequence stops. Only the event posting itself is
//! recorded instead of sent to the window server.

use super::support;
use crate::support::HANG_GUARD;

use std::cell::Cell;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use cerebellum::computer_capability::apps::TargetResolver;
use cerebellum::computer_capability::{
    servable, ComputerPlane, ResultSchemaEnforcement, ServeContext,
};
use cerebellum::computer_grants::{AppCode, ConsentContext, GrantNeed};
use cerebellum::management::ManagementPlane;
use cerebellum_computer::app_state::image::ImageMapping;
use cerebellum_computer::app_state::menu::MenuShortcut;
use cerebellum_computer::app_state::session::RegisteredImage;
use cerebellum_computer::app_state::source::{ElementFacts, RawElement};
use cerebellum_computer::capture::InMemoryCaptureBackend;
use cerebellum_computer::dispatch::{
    begin_observed_sequence, dispatch_observed_post_in_order, HeartbeatMarker,
    HeartbeatObservation, HeartbeatProbe, ObservedSequenceHooks, SeizeWatcher, SourcedInputEvent,
    UserIdleEstimator, HARDWARE_INPUT_SOURCE_PID,
};
use cerebellum_computer::platform::process_event::{post_guarded_event_sequence, SyntheticStep};
use cerebellum_computer::platform::{
    AccessibilityTreeRequest, AccessibilityTreeResult, AttendancePreconditionRequest,
    AttendancePreconditionResult, CapabilityAdvertisementContext, CapabilityDeclaration,
    DispatchResult, DriverError, EffectObservationRequest, EffectObservationResult, EffectStatus,
    ElementResolutionRequest, ElementResolutionResult, FocusQueryRequest, FocusQueryResult,
    FrontingSnapshot, GlobalDispatchRequest, GlobalScrollGuard, IdleReading,
    InputObservationRequest, InputObservationResult, InputObserverLiveness, PlatformDriver,
    ProcessEventRefusal, ProcessGrant, SemanticDispatchRequest, SequencePostFailure,
    SyntheticAction, SyntheticDispatchRequest, SyntheticPoint, SyntheticScrollAxis,
    TargetResolution,
};
use cerebellum_core::clock::{FakeClock, MonotonicClock};
use serde_json::{json, Value};
use support::computer::{
    facts, grant, grant_app, identity, no_relay, relayed, Desk, DeskElement, InjectedCode,
    ScriptedCarrier, GRANTEE, TARGET_BUNDLE_ID,
};

/// A second application, with no grant unless a test gives it one.
const OTHER_BUNDLE_ID: &str = "com.example.Other";
const OTHER_PID: u32 = 5151;
const OPERATOR_PID: u32 = 6161;
const OPERATOR_BUNDLE_ID: &str = "com.apple.ScreenContinuity";
/// The pid the fake desk attributes the module's own posts to.
const OUR_PID: i64 = 7;

fn other() -> ProcessGrant {
    ProcessGrant {
        pid: OTHER_PID,
        bundle_identity: OTHER_BUNDLE_ID.to_string(),
        process_generation_evidence: "1700000000000001".to_string(),
    }
}

fn operator() -> ProcessGrant {
    ProcessGrant {
        pid: OPERATOR_PID,
        bundle_identity: OPERATOR_BUNDLE_ID.into(),
        process_generation_evidence: "1700000000000002".into(),
    }
}

/// Running apps resolvable by name and pid: two ordinary apps and iPhone
/// Mirroring, which agents are forbidden to control.
#[derive(Default)]
struct TwoApplications {
    restarted: std::sync::atomic::AtomicBool,
}

impl TwoApplications {
    fn primary(&self) -> ProcessGrant {
        let mut process = grant();
        if self.restarted.load(std::sync::atomic::Ordering::Relaxed) {
            process.process_generation_evidence = "1700000000000003".into();
        }
        process
    }
}

impl TargetResolver for TwoApplications {
    fn resolve(&self, bundle_identity: &str) -> TargetResolution {
        match bundle_identity {
            TARGET_BUNDLE_ID => TargetResolution::Resolved(self.primary()),
            OTHER_BUNDLE_ID => TargetResolution::Resolved(other()),
            OPERATOR_BUNDLE_ID => TargetResolution::Resolved(operator()),
            _ => TargetResolution::NotRunning,
        }
    }

    fn process_for_pid(&self, pid: u32) -> Option<ProcessGrant> {
        [self.primary(), other(), operator()]
            .into_iter()
            .find(|process| process.pid == pid)
    }

    fn display_name(&self, grant: &ProcessGrant) -> Option<String> {
        (grant.bundle_identity == OPERATOR_BUNDLE_ID).then(|| "iPhone Mirroring".into())
    }

    fn app_code(&self, _grant: &ProcessGrant) -> Arc<dyn AppCode> {
        Arc::new(InjectedCode::default())
    }
}

/// What the fake pointer was asked to do, and how it is scripted to behave.
#[derive(Default)]
struct Pointer {
    dispatched: Vec<SyntheticDispatchRequest>,
    /// Each event posted, by its index in the action's sequence, and whether
    /// it was a release posted to recover a held button.
    posts: Vec<(usize, bool)>,
    idle_ms: u64,
    /// Hardware input arrives just before the post with this index.
    seize_before_post: Option<usize>,
    /// Signalled after the first post; the sequence then waits for the
    /// caller's cancel before going on.
    pause_after_first_post: Option<Arc<tokio::sync::Notify>>,
    /// The heartbeat that proves the input watch live is never seen.
    heartbeat_missed: bool,
    /// The platform refuses the dispatch outright with this error.
    fail_with: Option<DriverError>,
    before_post: Option<support::computer::DeskHook>,
    reject_scroll_guard: bool,
}

struct PointerDriver {
    pointer: Arc<Mutex<Pointer>>,
    desk: Desk,
    scroll_guard: Option<GlobalScrollGuard>,
}

fn stopped(watcher: &SeizeWatcher) -> DriverError {
    match watcher.abort_decision() {
        Some(abort) => DriverError::ObservedDispatchAborted(abort),
        None => DriverError::Unsupported("refused without a recorded abort"),
    }
}

impl PlatformDriver for PointerDriver {
    fn accept_global_scroll_guard(&mut self, guard: GlobalScrollGuard) -> bool {
        if self.pointer.lock().unwrap().reject_scroll_guard {
            return false;
        }
        self.scroll_guard = Some(guard);
        true
    }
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
        Err(DriverError::Unsupported(
            "a takeover action is never semantic",
        ))
    }

    fn dispatch_per_pid(
        &mut self,
        _leave: cerebellum_computer::dispatch::MayAct,
        _request: SyntheticDispatchRequest,
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<DispatchResult, DriverError> {
        Err(DriverError::Unsupported(
            "a takeover action is never per process",
        ))
    }

    /// The observed global sequence, in the macOS driver's order: the idle
    /// gate and heartbeat before anything, then for every post the seize
    /// watcher and the frontmost check, with a held button released when the
    /// sequence stops.
    fn dispatch_global(
        &mut self,
        _leave: cerebellum_computer::dispatch::MayAct,
        request: GlobalDispatchRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<DispatchResult, DriverError> {
        assert!(request.action_is_admitted());
        let (idle_ms, seize_before_post, pause, heartbeat_missed) = {
            let mut pointer = self.pointer.lock().unwrap();
            pointer.dispatched.push(request.synthetic.clone());
            if let Some(error) = pointer.fail_with.clone() {
                return Err(error);
            }
            (
                pointer.idle_ms,
                pointer.seize_before_post,
                pointer.pause_after_first_post.clone(),
                pointer.heartbeat_missed,
            )
        };
        let target_pid = request.synthetic.target.pid;
        let estimator = UserIdleEstimator::new();
        let mut watcher = SeizeWatcher::new(request.maximum_seize_detection_latency_ms);
        let roles = request.synthetic.action.step_roles();
        for _ in &roles {
            watcher.queue_post();
        }
        let probe = HeartbeatProbe {
            marker: HeartbeatMarker::new(1),
            posted_at_ms: 0,
            our_pid: OUR_PID,
        };
        if begin_observed_sequence(
            &estimator,
            &mut watcher,
            OUR_PID,
            Instant::now(),
            ObservedSequenceHooks {
                create_tap: || (),
                read_idle: || IdleReading::Milliseconds(idle_ms),
                drain: |_: &()| Vec::new(),
                post_heartbeat: || probe,
            },
        )
        .is_err()
        {
            return Err(stopped(&watcher));
        }

        let steps = roles
            .into_iter()
            .enumerate()
            .map(|(index, role)| SyntheticStep { event: index, role })
            .collect();
        let posted = Cell::new(0_usize);
        let pointer = Arc::clone(&self.pointer);
        let desk = self.desk.clone();
        let sequence = post_guarded_event_sequence(steps, cancelled, |index, event, recovery| {
            let Some(event) = event else {
                return Ok(0);
            };
            if recovery {
                pointer.lock().unwrap().posts.push((event, true));
                return Ok(1);
            }
            if seize_before_post == Some(index) {
                watcher.observe_sourced_input(
                    SourcedInputEvent {
                        source_unix_process_id: HARDWARE_INPUT_SOURCE_PID,
                        detection_latency_ms: 1,
                        platform_delivery_latency_ms: Some(0),
                    },
                    OUR_PID,
                    index,
                );
            }
            let hook = pointer.lock().unwrap().before_post.take();
            if let Some(hook) = hook {
                (hook.0)();
            }
            dispatch_observed_post_in_order(
                &mut watcher,
                index,
                probe,
                |posted: &HeartbeatProbe| {
                    if heartbeat_missed {
                        return HeartbeatObservation::Missed;
                    }
                    HeartbeatObservation::Seen {
                        marker: posted.marker,
                        source_unix_process_id: posted.our_pid,
                        observed_at_ms: posted.posted_at_ms,
                    }
                },
                || {
                    let contained =
                        !matches!(request.synthetic.action, SyntheticAction::Scroll { .. })
                            || self
                                .scroll_guard
                                .as_ref()
                                .is_some_and(|guard| (guard.0)().is_ok());
                    contained && desk.state().frontmost == Some(target_pid)
                },
                || pointer.lock().unwrap().posts.push((event, false)),
            )
            .map_err(|_| stopped(&watcher))?;
            watcher.take_post_slot();
            posted.set(posted.get() + 1);
            if posted.get() == 1 {
                if let Some(pause) = &pause {
                    pause.notify_one();
                    let deadline = Instant::now() + std::time::Duration::from_secs(2);
                    while !cancelled() && Instant::now() < deadline {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
            }
            Ok(1)
        });
        match sequence {
            Ok(report) => Ok(DispatchResult {
                accepted_by_platform: report.posts_returned > 0,
                effect_status: EffectStatus::EffectIndeterminate,
                unreadable_subtrees: 0,
                delivery_posts_returned: report.posts_returned,
                delivery_generation_verifications: 0,
            }),
            Err(failure) => Err(failure
                .refusal
                .unwrap_or(DriverError::SyntheticDispatchFailed(SequencePostFailure {
                    posts_returned: failure.posts_returned,
                    refusal: ProcessEventRefusal::Cancelled,
                    held_state: failure.held_state,
                }))),
        }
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

    /// A machine whose screen was read and found unlocked, so the whole
    /// replies asserted here carry no unknown-lock disclosure.
    fn session_locked(&self) -> Option<bool> {
        Some(false)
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
}

type Plane = ComputerPlane<InMemoryCaptureBackend, PointerDriver>;

struct Rig {
    desk: Desk,
    pointer: Arc<Mutex<Pointer>>,
    plane: Plane,
    management: Arc<ManagementPlane>,
    image_id: String,
    #[cfg(takeover_timed_approval_reviewed)]
    targets: Arc<TwoApplications>,
}

impl Rig {
    fn dispatched(&self) -> Vec<SyntheticDispatchRequest> {
        self.pointer.lock().unwrap().dispatched.clone()
    }

    fn posts(&self) -> Vec<(usize, bool)> {
        self.pointer.lock().unwrap().posts.clone()
    }
}

/// The window-server number of the fixture window the rig's image shows.
const IMAGED_WINDOW: u32 = 77;

/// The fixture application frontmost, with an image of its window whose
/// pixels map one to one onto the desktop at (100, 50); whatever is under a
/// point belongs to it, and the imaged window is on top there, unless a test
/// says otherwise. No grant is held.
fn rig() -> Rig {
    rig_with(|management| management)
}

fn rig_with(prepare: impl FnOnce(ManagementPlane) -> ManagementPlane) -> Rig {
    let desk = Desk::new(vec![RawElement::fixture(1, "AXWindow").titled("Fixture")]);
    {
        let mut state = desk.state();
        state.application_hit = Some((60, Some(grant().pid)));
        state.system_wide_hit = Some((60, Some(grant().pid)));
        state.topmost_window = Some(IMAGED_WINDOW);
        state.real_cursor = Some((150.0, 100.0));
        state.element_windows.insert(60, IMAGED_WINDOW);
    }
    let pointer = Arc::new(Mutex::new(Pointer {
        idle_ms: 60_000,
        ..Pointer::default()
    }));
    let plane = ComputerPlane::with_synthetic_driver_and_result_schema_enforcement(
        ResultSchemaEnforcement::Withhold,
        {
            let pointer = Arc::clone(&pointer);
            let desk = desk.clone();
            move || PointerDriver {
                pointer: Arc::clone(&pointer),
                desk: desk.clone(),
                scroll_guard: None,
            }
        },
    )
    .with_permission_liveness(super::support::computer::live_permissions())
    .with_app_state_source(desk.source());
    let targets = Arc::new(TwoApplications::default());
    let management = Arc::new(prepare(ManagementPlane::new(targets.clone())));
    let image_id = management.apps.app_state_sessions().register_window_image(
        &identity().conversation_key,
        RegisteredImage {
            bundle_identity: TARGET_BUNDLE_ID.to_string(),
            pid: grant().pid,
            process_generation: grant().process_generation_evidence,
            width_px: 1000,
            height_px: 600,
            mapping: ImageMapping::for_window(
                (100.0, 50.0),
                (1000.0, 600.0),
                (1000, 600),
                (1000, 600),
            )
            .expect("a whole-window mapping"),
        },
        IMAGED_WINDOW,
    );
    Rig {
        desk,
        pointer,
        plane,
        management,
        image_id,
        #[cfg(takeover_timed_approval_reviewed)]
        targets,
    }
}

async fn hold_takeover(management: &ManagementPlane) {
    let carrier = ScriptedCarrier::answering(&["computer_30m"]);
    management
        .apps
        .computer_grants()
        .require(
            &GrantNeed::Takeover,
            &relayed(&carrier),
            &cerebellum::CancelHandle::pending(),
        )
        .await
        .expect("the whole-computer permission is granted for thirty minutes");
}

async fn hold_other_app(management: &ManagementPlane) {
    let carrier = ScriptedCarrier::answering(&["allow_30m"]);
    management
        .apps
        .admit_app(
            OTHER_BUNDLE_ID,
            &relayed(&carrier),
            &cerebellum::CancelHandle::pending(),
        )
        .await
        .expect("the application's permission is granted for thirty minutes");
}

/// Both grants a move or drag in the fixture application needs.
async fn granted_rig() -> Rig {
    let rig = rig();
    grant_app(&rig.management).await;
    hold_takeover(&rig.management).await;
    rig
}

async fn serve_with(
    rig: &Rig,
    name: &str,
    arguments: Value,
    consent: ConsentContext,
    cancel: cerebellum::CancelHandle,
) -> Value {
    serve_with_clock(rig, name, arguments, consent, cancel, &FakeClock::new()).await
}

async fn serve_with_clock(
    rig: &Rig,
    name: &str,
    arguments: Value,
    consent: ConsentContext,
    cancel: cerebellum::CancelHandle,
    clock: &(impl MonotonicClock + Clone + Send + 'static),
) -> Value {
    let reply = rig
        .plane
        .serve(
            servable(name).expect("the takeover rows are served"),
            &arguments,
            ServeContext {
                cancel,
                grantee: GRANTEE,
                identity: identity(),
                management: &rig.management,
                consent,
                clock,
                now_ms: 10,
            },
            |_| InMemoryCaptureBackend::default(),
        )
        .await
        .unwrap_or_else(|error| panic!("{name} replied outside its row: {error:?}"));
    assert!(rig.plane.result_schema_findings().is_empty());
    reply
}

async fn serve(rig: &Rig, name: &str, arguments: Value) -> Value {
    serve_with(
        rig,
        name,
        arguments,
        no_relay(),
        cerebellum::CancelHandle::pending(),
    )
    .await
}

fn at(x: f64, y: f64) -> SyntheticPoint {
    SyntheticPoint { x, y }
}

// ---------------------------------------------------------------------------
// Containment targets
// ---------------------------------------------------------------------------

/// A move to a point in a granted application posts one pointer move at the
/// desktop point the image pixel shows, contained to that application.
#[tokio::test]
async fn a_move_into_a_granted_application_posts_one_move_at_the_mapped_point() {
    let rig = granted_rig().await;
    let reply = serve(
        &rig,
        "computer.takeover_move",
        json!({"image_id": rig.image_id, "to": {"x": 10, "y": 20}}),
    )
    .await;
    assert_eq!(reply, json!({"outcome": "completed"}));
    let dispatched = rig.dispatched();
    assert_eq!(dispatched.len(), 1);
    assert_eq!(dispatched[0].target, grant());
    assert_eq!(
        dispatched[0].action,
        SyntheticAction::move_pointer(at(110.0, 70.0))
    );
    assert_eq!(rig.posts(), vec![(0, false)]);
}

/// A move whose point lands in an application this conversation holds no
/// app grant for is refused naming that application. Nobody is asked, not
/// even for the takeover, and nothing is posted.
#[tokio::test]
async fn a_move_into_an_application_without_a_grant_asks_nobody_and_posts_nothing() {
    let rig = rig();
    grant_app(&rig.management).await;
    {
        let mut state = rig.desk.state();
        state.application_hit = None;
        state.system_wide_hit = Some((99, Some(OTHER_PID)));
    }
    let carrier = ScriptedCarrier::default();
    let reply = serve_with(
        &rig,
        "computer.takeover_move",
        json!({"image_id": rig.image_id, "to": {"x": 10, "y": 20}}),
        relayed(&carrier),
        cerebellum::CancelHandle::pending(),
    )
    .await;
    assert_eq!(reply["outcome"], "app_grant_required", "{reply}");
    assert_eq!(reply["bundle_identity"], OTHER_BUNDLE_ID);
    assert!(
        reply["remedy"]
            .as_str()
            .is_some_and(|remedy| remedy.contains("read_state")),
        "{reply}"
    );
    assert!(carrier.questions().is_empty(), "{:?}", carrier.questions());
    assert!(rig.dispatched().is_empty());
    assert!(rig.posts().is_empty());
}

/// A point another application's window covers is not a point of the image:
/// the image shows a window that is not there. Even with every grant held
/// for that application, the move is refused and nothing is posted.
#[tokio::test]
async fn a_move_onto_another_application_s_window_is_refused_even_with_its_grant() {
    let rig = granted_rig().await;
    hold_other_app(&rig.management).await;
    {
        let mut state = rig.desk.state();
        state.application_hit = None;
        state.system_wide_hit = Some((99, Some(OTHER_PID)));
        state.frontmost = Some(OTHER_PID);
        state.topmost_window = Some(500);
    }
    let reply = serve(
        &rig,
        "computer.takeover_move",
        json!({"image_id": rig.image_id, "to": {"x": 10, "y": 20}}),
    )
    .await;
    assert_eq!(reply["outcome"], "point_in_another_window", "{reply}");
    assert!(rig.dispatched().is_empty());
    assert!(rig.posts().is_empty());
}

/// A drag whose end lands on another window of the image's own application,
/// in front of the imaged one, is refused before anything is posted: the
/// application-scoped hit test would call that point the same application,
/// but the real pointer would release over a window the image does not show.
#[tokio::test]
async fn a_drag_onto_another_window_of_the_same_application_posts_nothing() {
    let rig = granted_rig().await;
    rig.desk.state().topmost_windows_at = vec![((400.0, 450.0), IMAGED_WINDOW + 1)];
    let reply = serve(
        &rig,
        "computer.takeover_drag",
        json!({"image_id": rig.image_id, "from": {"x": 10, "y": 20}, "to": {"x": 300, "y": 400}}),
    )
    .await;
    assert_eq!(reply["outcome"], "point_in_another_window", "{reply}");
    assert!(rig.dispatched().is_empty());
    assert!(rig.posts().is_empty());
}

/// When the window list cannot say which window is on top at the point, the
/// move is refused and nothing is posted.
#[tokio::test]
async fn a_move_whose_window_cannot_be_established_posts_nothing() {
    let rig = granted_rig().await;
    rig.desk.state().topmost_window = None;
    let reply = serve(
        &rig,
        "computer.takeover_move",
        json!({"image_id": rig.image_id, "to": {"x": 10, "y": 20}}),
    )
    .await;
    assert_eq!(reply["outcome"], "point_in_another_window", "{reply}");
    assert!(rig.dispatched().is_empty());
    assert!(rig.posts().is_empty());
}

/// An image registered without the window it shows names no window to
/// compare with. Where the window list cannot say what is on top either, the
/// two unknowns are not a match: the move is refused and nothing is posted.
#[tokio::test]
async fn a_move_on_an_image_registered_without_its_window_posts_nothing() {
    let rig = granted_rig().await;
    rig.desk.state().topmost_window = None;
    let image_id = rig.management.apps.app_state_sessions().register_image(
        &identity().conversation_key,
        RegisteredImage {
            bundle_identity: TARGET_BUNDLE_ID.to_string(),
            pid: grant().pid,
            process_generation: grant().process_generation_evidence,
            width_px: 1000,
            height_px: 600,
            mapping: ImageMapping::for_window(
                (100.0, 50.0),
                (1000.0, 600.0),
                (1000, 600),
                (1000, 600),
            )
            .expect("a whole-window mapping"),
        },
    );
    let reply = serve(
        &rig,
        "computer.takeover_move",
        json!({"image_id": image_id, "to": {"x": 10, "y": 20}}),
    )
    .await;
    assert_eq!(reply["outcome"], "point_in_another_window", "{reply}");
    assert!(rig.dispatched().is_empty());
    assert!(rig.posts().is_empty());
}

/// The fixture window with a menu in it, and a menu bar with an Apple menu.
/// Every title is translated. The point (400, 450) hits `hit`.
fn put_menus_on(desk: &Desk, hit: u64) {
    let item = |token| RawElement::fixture(token, "AXMenuItem");
    let menu = |token, items| RawElement::fixture(token, "AXMenu").with_children(items);
    let mut state = desk.state();
    state.menus.present = true;
    state.roots = vec![
        RawElement::fixture(1, "AXWindow").with_children(vec![
            RawElement::fixture(60, "AXGroup"),
            menu(61, vec![item(EMPTY_TRASH), item(NEW_FOLDER)]),
        ]),
        RawElement::fixture(50, "AXMenuBar").with_children(vec![RawElement::fixture(
            51,
            "AXMenuBarItem",
        )
        .with_children(vec![menu(52, vec![item(LOCK)])])]),
    ];
    for (token, title) in MENU_TITLES {
        state.elements.insert(
            token,
            DeskElement {
                facts: ElementFacts {
                    title: Some(title.into()),
                    ..facts("AXMenuItem", &["AXPress"])
                },
                ..DeskElement::default()
            },
        );
    }
    // Shift-Command-Delete, as macOS reports it for a key with no printable
    // character.
    state.menus.shortcuts.insert(
        EMPTY_TRASH,
        MenuShortcut {
            virtual_key: Some(51),
            glyph: Some(0x17),
            modifiers: Some(1),
            ..MenuShortcut::default()
        },
    );
    state.application_hits_at = vec![((400.0, 450.0), (hit, Some(grant().pid)))];
}

const LOCK: u64 = 53;
const EMPTY_TRASH: u64 = 62;
const NEW_FOLDER: u64 = 63;
const MENU_TITLES: [(u64, &str); 3] = [
    (LOCK, "Bildschirm sperren"),
    (EMPTY_TRASH, "Papierkorb entleeren …"),
    (NEW_FOLDER, "Neuer Ordner"),
];

/// Without a temporary front, a move or a drag that would end on a menu command
/// that is never pressed posts nothing. An Apple menu item is known by its place
/// and an Empty Trash item by its shortcut, so their translated titles don't
/// matter. An ordinary item is moved and dragged onto.
#[tokio::test]
async fn a_move_or_drag_onto_a_translated_forbidden_menu_command_posts_nothing() {
    for (hit, title) in MENU_TITLES {
        for action in ["computer.takeover_move", "computer.takeover_drag"] {
            let rig = granted_rig().await;
            put_menus_on(&rig.desk, hit);
            let to = json!({"x": 300, "y": 400});
            let arguments = if action == "computer.takeover_move" {
                json!({"image_id": rig.image_id, "to": to})
            } else {
                json!({"image_id": rig.image_id, "from": {"x": 10, "y": 20}, "to": to})
            };
            let reply = serve(&rig, action, arguments).await;
            if hit == NEW_FOLDER {
                assert_eq!(reply, json!({"outcome": "completed"}), "{action}");
                continue;
            }
            assert!(rig.dispatched().is_empty(), "{action} onto {title}");
            assert!(rig.posts().is_empty(), "{action} onto {title}");
            assert_eq!(reply["outcome"], "target_not_frontmost", "{reply}");
            assert_eq!(reply["reason"], "blocked_menu_item", "{reply}");
            assert!(reply["remedy"].as_str().unwrap().contains(title), "{reply}");
        }
    }
}

/// A drag that starts and ends in one application presses, moves and
/// releases there.
#[tokio::test]
async fn a_drag_within_one_application_presses_moves_and_releases() {
    let rig = granted_rig().await;
    let reply = serve(
        &rig,
        "computer.takeover_drag",
        json!({"image_id": rig.image_id, "from": {"x": 10, "y": 20}, "to": {"x": 300, "y": 400}}),
    )
    .await;
    assert_eq!(reply, json!({"outcome": "completed"}));
    let dispatched = rig.dispatched();
    assert_eq!(dispatched[0].target, grant());
    assert_eq!(
        dispatched[0].action,
        SyntheticAction::drag_pointer(at(110.0, 70.0), at(400.0, 450.0))
    );
    assert_eq!(rig.posts(), vec![(0, false), (1, false), (2, false)]);
}

/// A drag whose end lies in a different application is refused before
/// anything is posted, even with every grant held for both.
#[tokio::test]
async fn a_drag_across_two_applications_is_refused_before_anything_is_posted() {
    let rig = granted_rig().await;
    hold_other_app(&rig.management).await;
    {
        let mut state = rig.desk.state();
        state.application_hit = None;
        state.system_wide_hits_at = vec![((400.0, 450.0), (99, Some(OTHER_PID)))];
    }
    let reply = serve(
        &rig,
        "computer.takeover_drag",
        json!({"image_id": rig.image_id, "from": {"x": 10, "y": 20}, "to": {"x": 300, "y": 400}}),
    )
    .await;
    assert_eq!(reply["outcome"], "target_not_frontmost", "{reply}");
    assert_eq!(reply["reason"], "drag_crosses_applications");
    assert!(rig.dispatched().is_empty());
    assert!(rig.posts().is_empty());
}

#[tokio::test]
async fn a_scroll_uses_appkit_recipient_through_a_full_screen_click_through_overlay() {
    let rig = rig();
    hold_takeover(&rig.management).await;
    {
        let mut state = rig.desk.state();
        // The rectangle list covers every point with an overlay, but AppKit
        // passes the wheel through to the target window underneath it.
        state.topmost_window = Some(999);
        state.pointer_window_override = Some(Some(IMAGED_WINDOW));
    }
    let carrier = ScriptedCarrier::default();
    let reply = serve_with(
        &rig,
        "computer.takeover_scroll",
        json!({"target": TARGET_BUNDLE_ID, "axis": "vertical", "amount_lines": -3}),
        relayed(&carrier),
        cerebellum::CancelHandle::pending(),
    )
    .await;
    assert_eq!(reply["outcome"], "completed", "{reply}");
    assert_eq!(rig.posts(), vec![(0, false)]);
    assert!(carrier.questions().is_empty());
}

#[tokio::test]
async fn a_scroll_refuses_an_unconfirmed_appkit_recipient() {
    for failed in [false, true] {
        let rig = rig();
        hold_takeover(&rig.management).await;
        {
            let mut state = rig.desk.state();
            if failed {
                state.pointer_query_error = Some("recipient query failed");
            } else {
                state.pointer_window_override = Some(None);
            }
        }
        let reply = serve_with(
            &rig,
            "computer.takeover_scroll",
            json!({"target": TARGET_BUNDLE_ID, "axis": "vertical", "amount_lines": -3}),
            no_relay(),
            cerebellum::CancelHandle::pending(),
        )
        .await;
        assert!(rig.posts().is_empty(), "failed={failed}: {reply}");
        assert_eq!(reply["reason"], "point_in_another_window", "{reply}");
    }
}

#[tokio::test]
async fn a_scroll_refuses_another_app_under_the_real_pointer_even_when_target_is_frontmost() {
    for owner in [OTHER_PID, OPERATOR_PID] {
        let rig = rig();
        hold_takeover(&rig.management).await;
        {
            let mut state = rig.desk.state();
            state.system_wide_hit = Some((61, Some(owner)));
            state.element_windows.insert(61, 88);
            state.topmost_window = Some(88);
        }
        let carrier = ScriptedCarrier::default();
        let reply = serve_with(
            &rig,
            "computer.takeover_scroll",
            json!({"target": TARGET_BUNDLE_ID, "axis": "vertical", "amount_lines": -3}),
            relayed(&carrier),
            cerebellum::CancelHandle::pending(),
        )
        .await;
        assert!(rig.posts().is_empty(), "owner {owner}: {reply}");
        if owner == OPERATOR_PID {
            assert_eq!(reply["outcome"], "authorization_denied", "{reply}");
            assert_eq!(reply["reason"], "operator_app_blocked", "{reply}");
            assert!(
                reply["remedy"]
                    .as_str()
                    .unwrap()
                    .starts_with("The pointer is over iPhone Mirroring, which agents may not use"),
                "{reply}"
            );
        } else {
            assert_eq!(reply["reason"], "point_in_another_window", "{reply}");
        }
        assert!(carrier.questions().is_empty());
    }
}

#[tokio::test]
async fn a_scroll_refuses_an_unverifiable_real_pointer_recipient() {
    for missing in ["cursor", "hit", "window", "topmost"] {
        let rig = rig();
        hold_takeover(&rig.management).await;
        {
            let mut state = rig.desk.state();
            match missing {
                "cursor" => state.real_cursor = None,
                "hit" => state.system_wide_hit = None,
                "window" => state.element_windows.clear(),
                _ => state.topmost_window = None,
            }
        }
        let reply = serve_with(
            &rig,
            "computer.takeover_scroll",
            json!({"target": TARGET_BUNDLE_ID, "axis": "vertical", "amount_lines": -3}),
            no_relay(),
            cerebellum::CancelHandle::pending(),
        )
        .await;
        assert!(rig.posts().is_empty(), "{missing}: {reply}");
        assert_eq!(reply["reason"], "point_in_another_window", "{reply}");
    }
}

#[tokio::test]
async fn a_scroll_rechecks_the_real_pointer_recipient_at_the_post() {
    for owner in [OTHER_PID, OPERATOR_PID] {
        let rig = rig();
        hold_takeover(&rig.management).await;
        let desk = rig.desk.clone();
        rig.pointer.lock().unwrap().before_post =
            Some(support::computer::DeskHook(Arc::new(move || {
                let mut state = desk.state();
                state.real_cursor = Some((800.0, 400.0));
                state.system_wide_hit = Some((61, Some(owner)));
                state.element_windows.insert(61, 88);
                state.topmost_window = Some(88);
            })));
        let reply = serve_with(
            &rig,
            "computer.takeover_scroll",
            json!({"target": TARGET_BUNDLE_ID, "axis": "vertical", "amount_lines": -3}),
            no_relay(),
            cerebellum::CancelHandle::pending(),
        )
        .await;
        assert!(rig.posts().is_empty(), "owner {owner}: {reply}");
        assert_eq!(reply["reason"], "target_focus_mismatch", "{reply}");
    }
}

#[tokio::test]
async fn a_scroll_driver_that_cannot_guard_the_recipient_posts_nothing() {
    let rig = rig();
    hold_takeover(&rig.management).await;
    rig.pointer.lock().unwrap().reject_scroll_guard = true;
    let reply = serve_with(
        &rig,
        "computer.takeover_scroll",
        json!({"target": TARGET_BUNDLE_ID, "axis": "vertical", "amount_lines": -3}),
        no_relay(),
        cerebellum::CancelHandle::pending(),
    )
    .await;
    assert!(rig.posts().is_empty(), "{reply}");
    assert!(rig.dispatched().is_empty(), "{reply}");
    assert_ne!(reply["outcome"], "completed", "{reply}");
}

/// A scroll names its application and carries no point, so the takeover
/// grant alone admits it: no app grant is held here, and none is asked for.
#[tokio::test]
async fn a_scroll_needs_only_the_takeover_grant() {
    let rig = rig();
    hold_takeover(&rig.management).await;
    let carrier = ScriptedCarrier::default();
    let reply = serve_with(
        &rig,
        "computer.takeover_scroll",
        json!({"target": TARGET_BUNDLE_ID, "axis": "horizontal", "amount_lines": -3}),
        relayed(&carrier),
        cerebellum::CancelHandle::pending(),
    )
    .await;
    assert_eq!(reply, json!({"outcome": "completed"}));
    assert!(carrier.questions().is_empty());
    let dispatched = rig.dispatched();
    assert_eq!(dispatched[0].target, grant());
    assert_eq!(
        dispatched[0].action,
        SyntheticAction::scroll_along(
            SyntheticScrollAxis::Horizontal,
            cerebellum_computer::platform::SyntheticScrollUnit::Line,
            -3
        )
    );
    assert_eq!(rig.posts(), vec![(0, false)]);
}

/// Without the takeover grant a scroll raises the takeover question, and an
/// app grant for the same application does not stand in for it: the question
/// is still asked, and a refusal posts nothing.
#[tokio::test]
async fn a_scroll_without_the_takeover_grant_asks_for_it_even_under_an_app_grant() {
    let rig = rig();
    grant_app(&rig.management).await;
    let carrier = ScriptedCarrier::answering(&["deny"]);
    let reply = serve_with(
        &rig,
        "computer.takeover_scroll",
        json!({"target": TARGET_BUNDLE_ID, "axis": "vertical", "amount_lines": 2}),
        relayed(&carrier),
        cerebellum::CancelHandle::pending(),
    )
    .await;
    assert_eq!(reply["outcome"], "consent_denied", "{reply}");
    let questions = carrier.questions();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0]["params"]["target"]["kind"], "machine");
    assert!(rig.dispatched().is_empty());
    assert!(rig.posts().is_empty());
}

// ---------------------------------------------------------------------------
// Refusals on the way to the pointer
// ---------------------------------------------------------------------------

/// A target that is not frontmost is refused by the check made before every
/// post, and nothing is posted when the pointer-fronting review is unbound.
#[tokio::test]
async fn a_target_that_is_not_frontmost_is_refused_at_the_post() {
    let rig = granted_rig().await;
    rig.desk.state().frontmost = Some(OTHER_PID);
    let reply = serve(
        &rig,
        "computer.takeover_move",
        json!({"image_id": rig.image_id, "to": {"x": 10, "y": 20}}),
    )
    .await;
    assert_eq!(reply["outcome"], "target_not_frontmost", "{reply}");
    assert_eq!(reply["reason"], "target_focus_mismatch");
    assert_eq!(rig.dispatched().len(), 1, "the check is the dispatch's own");
    assert!(rig.posts().is_empty());
}

/// Invalid image references and points are refused before placement. The
/// current pointer's app can still be identified to check whether agents are
/// forbidden to use it.
#[tokio::test]
async fn a_stale_image_and_a_point_outside_it_are_refused_by_name() {
    let rig = granted_rig().await;
    let reply = serve(
        &rig,
        "computer.takeover_move",
        json!({"image_id": "image-that-was-never-returned", "to": {"x": 10, "y": 20}}),
    )
    .await;
    assert_eq!(reply["outcome"], "image_reference_unknown", "{reply}");

    let reply = serve(
        &rig,
        "computer.takeover_drag",
        json!({"image_id": rig.image_id, "from": {"x": 10, "y": 20}, "to": {"x": 1000, "y": 20}}),
    )
    .await;
    assert_eq!(reply["outcome"], "point_out_of_bounds", "{reply}");
    assert_eq!(
        rig.desk.state().hit_scopes,
        vec![
            cerebellum_computer::app_state::source::HitScope::SystemWide,
            cerebellum_computer::app_state::source::HitScope::SystemWide,
        ]
    );
    assert!(rig.dispatched().is_empty());
}

/// A dispatch the module could not carry out answers `dispatch_failed` with
/// the dispatch error's code, never `invalid_request`: the request was
/// correct, and a caller told otherwise would change it. Both replies pass
/// the rows' result schemas in withholding mode.
#[tokio::test]
async fn a_failed_dispatch_is_the_module_s_failure_not_the_request_s() {
    let rig = granted_rig().await;
    rig.pointer.lock().unwrap().fail_with =
        Some(DriverError::Unsupported("global target generation changed"));
    let reply = serve(
        &rig,
        "computer.takeover_move",
        json!({"image_id": rig.image_id, "to": {"x": 10, "y": 20}}),
    )
    .await;
    assert_eq!(reply["outcome"], "dispatch_failed", "{reply}");
    assert_eq!(reply["reason"], "synthetic_unavailable");
    assert!(reply["remedy"].is_string());
    assert!(rig.posts().is_empty());

    // An input watch whose heartbeat is never seen is a module failure too,
    // not an unreadable idle time.
    let rig = granted_rig().await;
    rig.pointer.lock().unwrap().heartbeat_missed = true;
    let reply = serve(
        &rig,
        "computer.takeover_scroll",
        json!({"target": TARGET_BUNDLE_ID, "axis": "vertical", "amount_lines": 1}),
    )
    .await;
    assert_eq!(reply["outcome"], "dispatch_failed", "{reply}");
    assert_eq!(reply["reason"], "observer_unavailable");
    assert!(rig.posts().is_empty());
}

/// A person who used the machine a moment ago keeps the pointer: the idle
/// gate refuses before anything is posted.
#[tokio::test]
async fn recent_input_refuses_the_move_before_anything_is_posted() {
    let rig = granted_rig().await;
    rig.pointer.lock().unwrap().idle_ms = 10;
    let reply = serve(
        &rig,
        "computer.takeover_move",
        json!({"image_id": rig.image_id, "to": {"x": 10, "y": 20}}),
    )
    .await;
    assert_eq!(reply["outcome"], "not_idle", "{reply}");
    assert!(rig.posts().is_empty());
}

/// Input from the person in the middle of a drag stops it at once, and the
/// button it pressed is released rather than left held.
#[tokio::test]
async fn a_seize_mid_drag_stops_it_and_releases_the_button() {
    let rig = granted_rig().await;
    rig.pointer.lock().unwrap().seize_before_post = Some(1);
    let reply = serve(
        &rig,
        "computer.takeover_drag",
        json!({"image_id": rig.image_id, "from": {"x": 10, "y": 20}, "to": {"x": 300, "y": 400}}),
    )
    .await;
    assert_eq!(reply["outcome"], "user_seized_control", "{reply}");
    assert_eq!(rig.posts(), vec![(0, false), (2, true)]);
}

#[cfg(takeover_timed_approval_reviewed)]
mod timed {
    use super::*;
    use cerebellum_core::clock::{MonoInstant, SystemClock};
    use subc_protocol::scope::{ScopeKind, ScopeStamp};
    use subc_protocol::{Flags, Frame, FrameType, Priority};

    fn consent(carrier: &ScriptedCarrier, scope_epoch: u64) -> ConsentContext {
        let mut consent = relayed(&carrier.clone().with_scope_epoch(scope_epoch));
        consent.caller.scope = Some(cerebellum::scope_watch::ScopeKey::from_stamp(
            &ScopeStamp::new(
                subc_protocol::Principal::Reserved {
                    module_id: "prefrontal".into(),
                },
                "computer-test",
                scope_epoch,
                ScopeKind::Head,
            ),
        ));
        consent
    }

    /// The 30 minutes run from the answer, whose time the fixture reads from the
    /// computer's clock, so these calls run on that clock, too.
    async fn serve_with(
        rig: &Rig,
        capability: &str,
        arguments: Value,
        consent: ConsentContext,
        cancel: cerebellum::CancelHandle,
    ) -> Value {
        serve_with_clock(
            rig,
            capability,
            arguments,
            consent,
            cancel,
            &SystemClock::new(),
        )
        .await
    }

    /// The approvals count with the computer's clock, as in the real module. The
    /// list of permissions reads it, too.
    fn rig_on_the_computers_clock() -> Rig {
        rig_with(|management| {
            let grants = cerebellum::agent_grants::AgentGrants::in_memory(Some("isolated".into()));
            management.with_agent_grants(Arc::new(
                grants.with_lease_clock(Arc::new(SystemClock::new())),
            ))
        })
    }

    async fn fixture() -> (Rig, ScriptedCarrier) {
        let rig = rig_on_the_computers_clock();
        grant_app(&rig.management).await;
        rig.management
            .apps
            .computer_grants()
            .set_takeover_timed(true);
        let management = Arc::clone(&rig.management);
        (
            rig,
            ScriptedCarrier::answering(&["allow_once", "allow_once", "allow_once"])
                .on_clock_of(&management),
        )
    }

    async fn move_pointer(rig: &Rig, consent: ConsentContext) -> Value {
        serve_with(
            rig,
            "computer.takeover_move",
            json!({"image_id": rig.image_id, "to": {"x": 10, "y": 20}}),
            consent,
            cerebellum::CancelHandle::pending(),
        )
        .await
    }

    async fn permissions_call(planes: &cerebellum::Planes, channel: u16, body: Value) -> Value {
        let frame = Frame::build_with_version(
            subc_protocol::PROTOCOL_VERSION,
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            channel,
            u32::from(channel != 0),
            1,
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        cerebellum::handle_frame_for_test(frame, &tx, planes)
            .await
            .unwrap();
        let reply = tokio::time::timeout(HANG_GUARD, rx.recv())
            .await
            .unwrap()
            .unwrap();
        let body = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(reply.header.ty, FrameType::Response, "{body}");
        body
    }

    #[derive(Clone)]
    struct DispatchClock {
        clock: Arc<SystemClock>,
        dispatch_setup: Arc<tokio::sync::Notify>,
    }

    impl MonotonicClock for DispatchClock {
        fn now(&self) -> MonoInstant {
            self.dispatch_setup.notify_one();
            self.clock.now()
        }

        fn suspend_inclusive_now(&self) -> MonoInstant {
            self.clock.suspend_inclusive_now()
        }
    }

    #[tokio::test]
    async fn withdrawn_timed_takeover_waiting_on_the_input_lock_posts_nothing() {
        let (rig, carrier) = fixture().await;
        let mut planes = cerebellum::Planes::with_browser_config_journaling(
            Arc::new(cerebellum_core::health::HealthState::default()),
            None,
            cerebellum::JournalPersistence::Isolated,
        );
        planes.management = Arc::clone(&rig.management);
        let clock = DispatchClock {
            clock: planes.lease_clock().clone(),
            dispatch_setup: Arc::new(tokio::sync::Notify::new()),
        };
        let first = serve_with_clock(
            &rig,
            "computer.takeover_move",
            json!({"image_id": rig.image_id, "to": {"x": 10, "y": 20}}),
            consent(&carrier, 1),
            cerebellum::CancelHandle::pending(),
            &clock,
        )
        .await;
        assert_eq!(first["outcome"], "completed", "{first}");
        clock.dispatch_setup.notified().await;
        rig.pointer.lock().unwrap().posts.clear();

        use subc_protocol::session::ModuleControlRequest;
        let binding = ModuleControlRequest::RouteBind {
            route_channel: 7,
            epoch: 1,
            identity: subc_protocol::BindIdentity::new("test", "permissions"),
            target: subc_protocol::RouteTarget::ManagementSurface {
                module_id: "cerebellum".into(),
            },
            principal: Some(subc_protocol::Principal::Reserved {
                module_id: "cingulate".into(),
            }),
            role_versions: None,
            call_mode: None,
            consumer_capabilities: None,
            admission_facts: None,
            scope: None,
        };
        permissions_call(&planes, 0, json!(binding)).await;
        let listed = permissions_call(&planes, 7, json!({"method":"permissions.list"})).await;
        let approval = listed["grants"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|row| row["id"].as_str().filter(|id| id.starts_with("takeover_")))
            .expect("the timed approval is withdrawable");

        let holder = granted_rig().await;
        let posted = Arc::new(tokio::sync::Notify::new());
        holder.pointer.lock().unwrap().pause_after_first_post = Some(Arc::clone(&posted));
        let release = cerebellum::CancelHandle::pending();
        let taking_turn = serve_with(
            &holder,
            "computer.takeover_drag",
            json!({"image_id": holder.image_id, "from": {"x": 10, "y": 20}, "to": {"x": 300, "y": 400}}),
            no_relay(),
            release.clone(),
        );
        let queued_turn = async {
            posted.notified().await;
            let serving = serve_with_clock(
                &rig,
                "computer.takeover_drag",
                json!({"image_id": rig.image_id, "from": {"x": 10, "y": 20}, "to": {"x": 300, "y": 400}}),
                consent(&carrier, 1),
                cerebellum::CancelHandle::pending(),
                &clock,
            );
            let withdraw = async {
                // Dispatch samples this clock after consent, before it waits
                // for the input lock held by the other rig's drag.
                clock.dispatch_setup.notified().await;
                assert!(rig.posts().is_empty());
                let reply = permissions_call(
                    &planes,
                    7,
                    json!({"method":"permissions.revoke",
                    "params":{"id":approval}}),
                )
                .await;
                assert_eq!(reply, json!({"outcome":"revoked"}));
                release.cancel();
            };
            let (reply, ()) = tokio::join!(biased; serving, withdraw);
            reply
        };
        let (holder_reply, reply) =
            tokio::time::timeout(HANG_GUARD, async { tokio::join!(taking_turn, queued_turn) })
                .await
                .unwrap();
        assert_eq!(holder_reply["outcome"], "cancelled", "{holder_reply}");
        assert_eq!(reply["outcome"], "dispatch_failed", "{reply}");
        assert_eq!(reply["reason"], "attendance_unavailable", "{reply}");
        assert!(rig.posts().is_empty());
        assert_eq!(carrier.questions().len(), 1);
    }

    #[tokio::test]
    async fn reuse_raises_no_second_card_and_dispatches_with_a_fresh_action_token() {
        let (rig, carrier) = fixture().await;
        let first = move_pointer(&rig, consent(&carrier, 1)).await;
        assert_eq!(first["outcome"], "completed", "{first}");
        let second = serve_with(
            &rig,
            "computer.takeover_drag",
            json!({"image_id": rig.image_id, "from": {"x": 10, "y": 20}, "to": {"x": 300, "y": 400}}),
            consent(&carrier, 1),
            cerebellum::CancelHandle::pending(),
        ).await;
        assert_eq!(second["outcome"], "completed", "{second}");
        assert_eq!(carrier.questions().len(), 1);
        assert_eq!(rig.dispatched().len(), 2);
    }

    #[tokio::test]
    async fn a_target_restarted_while_waiting_does_not_get_the_timed_action() {
        let rig = rig_on_the_computers_clock();
        rig.management
            .apps
            .computer_grants()
            .set_takeover_timed(true);
        let carrier = ScriptedCarrier::default().on_clock_of(&rig.management);
        let serving = serve_with(
            &rig,
            "computer.takeover_scroll",
            json!({"target": TARGET_BUNDLE_ID, "axis": "vertical", "amount_lines": -3}),
            consent(&carrier, 1),
            cerebellum::CancelHandle::pending(),
        );
        let approve_restarted = async {
            let card = carrier.card(1, 1).await;
            let card: Value = serde_json::from_slice(&card.body).unwrap();
            rig.targets
                .restarted
                .store(true, std::sync::atomic::Ordering::Relaxed);
            assert!(carrier.answer_id(
                card["id"].as_str().unwrap(),
                cerebellum::cingulate_client::ScriptedAnswer::Answered(
                    json!({"decision":"allow_once"})
                ),
            ));
        };
        let (reply, ()) = tokio::time::timeout(HANG_GUARD, async {
            tokio::join!(serving, approve_restarted)
        })
        .await
        .expect("takeover did not settle after the card was answered");
        assert_eq!(reply["outcome"], "dispatch_failed", "{reply}");
        assert_eq!(reply["reason"], "target_no_longer_current", "{reply}");
        assert!(rig.dispatched().is_empty());
        assert!(rig.posts().is_empty());
    }

    #[tokio::test]
    async fn a_new_scope_can_reuse_a_timed_approval_for_the_same_agent_and_process() {
        let (rig, carrier) = fixture().await;
        let grants = rig.management.apps.computer_grants();
        for epoch in 1..=2 {
            let reply = move_pointer(&rig, consent(&carrier, epoch)).await;
            assert_eq!(reply["outcome"], "completed", "{reply}");
            grants.end_conversation(&identity().conversation_key);
            assert_eq!(carrier.questions().len(), 1);
        }
    }

    #[tokio::test]
    async fn tightening_asks_on_the_next_action_and_does_not_restore_old_approval() {
        let (rig, carrier) = fixture().await;
        let grants = rig.management.apps.computer_grants();
        for (index, enabled) in [true, false, true].into_iter().enumerate() {
            grants.set_takeover_timed(enabled);
            let reply = move_pointer(&rig, consent(&carrier, 1)).await;
            assert_eq!(reply["outcome"], "completed", "{reply}");
            assert_eq!(carrier.questions().len(), index + 1);
        }
    }

    #[tokio::test]
    async fn unattended_flow_cannot_use_an_existing_timed_approval() {
        let (rig, carrier) = fixture().await;
        let first = move_pointer(&rig, consent(&carrier, 1)).await;
        assert_eq!(first["outcome"], "completed", "{first}");
        let mut flow = consent(&carrier, 1);
        flow.unattended = true;
        let refused = move_pointer(&rig, flow).await;
        assert_eq!(refused["reason"], "takeover_not_for_flows", "{refused}");
        assert_eq!(carrier.questions().len(), 1);
        assert_eq!(rig.dispatched().len(), 1);
    }

    #[tokio::test]
    async fn input_still_seizes_a_drag_using_timed_approval() {
        let (rig, carrier) = fixture().await;
        let first = move_pointer(&rig, consent(&carrier, 1)).await;
        assert_eq!(first["outcome"], "completed", "{first}");
        {
            let mut pointer = rig.pointer.lock().unwrap();
            pointer.posts.clear();
            pointer.seize_before_post = Some(1);
        }
        let reply = serve_with(
            &rig,
            "computer.takeover_drag",
            json!({"image_id": rig.image_id, "from": {"x": 10, "y": 20}, "to": {"x": 300, "y": 400}}),
            consent(&carrier, 1),
            cerebellum::CancelHandle::pending(),
        ).await;
        assert_eq!(reply["outcome"], "user_seized_control", "{reply}");
        assert_eq!(rig.posts(), vec![(0, false), (2, true)]);
        assert_eq!(carrier.questions().len(), 1);
    }
}

/// A caller's cancel in the middle of a drag stops it at the next post and
/// releases the button the drag pressed, and the reply says so.
#[tokio::test]
async fn a_cancel_mid_drag_releases_the_button() {
    let rig = granted_rig().await;
    let posted = Arc::new(tokio::sync::Notify::new());
    rig.pointer.lock().unwrap().pause_after_first_post = Some(Arc::clone(&posted));
    let cancel = cerebellum::CancelHandle::pending();
    let serving = serve_with(
        &rig,
        "computer.takeover_drag",
        json!({"image_id": rig.image_id, "from": {"x": 10, "y": 20}, "to": {"x": 300, "y": 400}}),
        no_relay(),
        cancel.clone(),
    );
    let interrupt = async {
        tokio::time::timeout(HANG_GUARD, posted.notified())
            .await
            .expect("the drag never reached its first post");
        cancel.cancel();
    };
    let (reply, ()) = tokio::join!(serving, interrupt);
    assert_eq!(reply["outcome"], "cancelled", "{reply}");
    assert_eq!(reply["posts_returned"], 1);
    assert_eq!(reply["reason"], "caller_interrupted_held_input_released");
    assert_eq!(rig.posts(), vec![(0, false), (2, true)]);
}

/// An unbound build retains the old pointer surface even when takeover is held.
#[tokio::test]
async fn a_click_without_the_pointer_fronting_review_posts_nothing() {
    let rig = granted_rig().await;
    let reply = serve(
        &rig,
        "computer.takeover_click",
        json!({"image_id":rig.image_id,"x":10,"y":20}),
    )
    .await;
    assert_eq!(reply["outcome"], "invalid_request", "{reply}");
    assert_eq!(reply["reason"], "unknown_value", "{reply}");
    assert!(rig.dispatched().is_empty());
    assert!(rig.posts().is_empty());
}
