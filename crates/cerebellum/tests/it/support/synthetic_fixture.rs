use super::support;

use std::sync::{Arc, Mutex};

use cerebellum::computer_capability::{servable, ComputerPlane, ServeContext};
use cerebellum::management::ManagementPlane;
use cerebellum_computer::capture::InMemoryCaptureBackend;
use cerebellum_computer::dispatch::{FrontingBracketHost, HardwareInputSnapshot};
use cerebellum_computer::platform::{
    AccessibilityTreeRequest, AccessibilityTreeResult, AttendancePreconditionRequest,
    AttendancePreconditionResult, CapabilityAdvertisementContext, CapabilityDeclaration,
    DispatchResult, DriverError, EffectObservationRequest, EffectObservationResult, EffectStatus,
    ElementResolutionRequest, ElementResolutionResult, FocusQueryRequest, FocusQueryResult,
    FrontingSnapshot, InputObservationRequest, InputObservationResult, InputObserverLiveness,
    PlatformDriver, ProcessGrant, SemanticDispatchRequest, SequencePostFailure, SyntheticAction,
    SyntheticDispatchRequest, SyntheticKey,
};
use cerebellum_computer::platform::{FrontedDispatchHooks, FrontingRestoreHost, RestoreHostSource};
use cerebellum_core::clock::FakeClock;
use serde_json::{json, Value};
use support::computer::{focused_text_desk, identity, no_relay, Desk, GRANTEE, TARGET_BUNDLE_ID};

/// One synthetic dispatch the platform driver was asked to perform.
#[derive(Debug, Clone, PartialEq)]
enum DispatchedCall {
    PerPid(SyntheticDispatchRequest),
    Global(SyntheticDispatchRequest),
    Fronted(SyntheticDispatchRequest),
}

/// What every driver instance built for one test shares: the calls made, and
/// the answers to give. A test flips the answers between serves to exercise
/// failure paths through the same plane.
#[derive(Debug)]
struct Shared {
    input_desk: Option<Desk>,
    input_value_override: Option<String>,
    calls: Vec<DispatchedCall>,
    /// When each per-process post reached the driver, on tokio's clock.
    posted_at: Vec<tokio::time::Instant>,
    typing_intervals: Vec<std::time::Duration>,
    interrupt_after_two: Option<Arc<tokio::sync::Notify>>,
    per_pid: Result<DispatchResult, DriverError>,
    global: Result<DispatchResult, DriverError>,
    fronted: FrontedScript,
    image_frontmost: Arc<std::sync::atomic::AtomicU32>,
    image_front_requests: Vec<u32>,
    menu_open: bool,
}

impl Shared {
    fn handle() -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            input_desk: None,
            input_value_override: None,
            calls: Vec::new(),
            posted_at: Vec::new(),
            typing_intervals: Vec::new(),
            interrupt_after_two: None,
            per_pid: Ok(DispatchResult {
                accepted_by_platform: true,
                effect_status: EffectStatus::EffectIndeterminate,
                unreadable_subtrees: 0,
                delivery_posts_returned: 1,
                delivery_generation_verifications: 2,
            }),
            global: Ok(DispatchResult {
                accepted_by_platform: true,
                effect_status: EffectStatus::EffectIndeterminate,
                unreadable_subtrees: 0,
                delivery_posts_returned: 0,
                delivery_generation_verifications: 0,
            }),
            fronted: FrontedScript::default(),
            image_frontmost: Arc::new(std::sync::atomic::AtomicU32::new(OTHER_APPLICATION_PID)),
            image_front_requests: Vec::new(),
            menu_open: false,
        }))
    }
}

/// A platform driver that records the synthetic dispatches it is asked for
/// and answers every observation the dispatch seam makes.
struct SyntheticDriver(Arc<Mutex<Shared>>, Option<Box<dyn FrontedDispatchHooks>>);

impl SyntheticDriver {
    fn factory(shared: Arc<Mutex<Shared>>) -> impl Fn() -> SyntheticDriver {
        move || SyntheticDriver(Arc::clone(&shared), None)
    }
}

impl PlatformDriver for SyntheticDriver {
    fn accept_fronted_dispatch_hooks(&mut self, hooks: Box<dyn FrontedDispatchHooks>) -> bool {
        self.1 = Some(hooks);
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
            "test dispatches nothing semantically",
        ))
    }

    fn dispatch_per_pid(
        &mut self,
        _leave: cerebellum_computer::dispatch::MayAct,
        request: SyntheticDispatchRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<DispatchResult, DriverError> {
        let mut shared = self.0.lock().unwrap();
        if let Some(desk) = &shared.input_desk {
            let mut state = desk.state();
            let element = state.elements.get_mut(&2).unwrap();
            // The fixture editor accepts input only when the entire known
            // UTF-16 value is selected; a bad range must not look successful.
            assert_eq!(element.selection, Some((0, 4)));
            element.value = shared.input_value_override.clone().or_else(|| {
                Some(match &request.action {
                    SyntheticAction::TypeText { text } => text.clone(),
                    SyntheticAction::KeyCombination {
                        key: SyntheticKey::Backspace,
                        ..
                    } => String::new(),
                    action => panic!("unexpected editor input: {action:?}"),
                })
            });
        }
        shared.calls.push(DispatchedCall::PerPid(request));
        shared.posted_at.push(tokio::time::Instant::now());
        if let Some(posted) = shared.interrupt_after_two.clone() {
            drop(shared);
            use cerebellum_computer::platform::process_event::*;
            let steps = (0..5)
                .map(|event| SyntheticStep {
                    event,
                    role: SyntheticStepRole::SelfContained,
                })
                .collect();
            let failure = post_guarded_event_sequence(steps, cancelled, |_, event, _| {
                if event == Some(1) {
                    posted.notify_one();
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                    while !cancelled() && std::time::Instant::now() < deadline {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
                Ok::<_, ProcessEventRefusal>(2)
            })
            .expect_err("caller cancellation reached the synchronous sequence");
            return Err(DriverError::SyntheticDispatchFailed(SequencePostFailure {
                posts_returned: failure.posts_returned,
                refusal: failure.refusal.unwrap_or(ProcessEventRefusal::Cancelled),
                held_state: failure.held_state,
            }));
        }
        shared.per_pid.clone()
    }

    fn dispatch_per_pid_paced(
        &mut self,
        leave: cerebellum_computer::dispatch::MayAct,
        request: SyntheticDispatchRequest,
        character_interval: std::time::Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<DispatchResult, DriverError> {
        self.0
            .lock()
            .unwrap()
            .typing_intervals
            .push(character_interval);
        self.dispatch_per_pid(leave, request, cancelled)
    }

    fn dispatch_global(
        &mut self,
        _leave: cerebellum_computer::dispatch::MayAct,
        request: cerebellum_computer::platform::GlobalDispatchRequest,
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<DispatchResult, DriverError> {
        let mut shared = self.0.lock().unwrap();
        shared.calls.push(DispatchedCall::Global(request.synthetic));
        shared.global.clone()
    }

    /// Runs the real fronting bracket over a fake desk, so the plane's
    /// handling of every way a bracket ends is exercised end to end.
    fn dispatch_fronted(
        &mut self,
        _leave: cerebellum_computer::dispatch::MayAct,
        request: cerebellum_computer::platform::FrontedDispatchRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<cerebellum_computer::dispatch::BracketReport, DriverError> {
        let script = {
            let mut shared = self.0.lock().unwrap();
            shared
                .calls
                .push(DispatchedCall::Fronted(request.synthetic.clone()));
            shared.fronted.clone()
        };
        let units = match &request.synthetic.action {
            SyntheticAction::TypeText { text } => text.chars().count(),
            _ => 1,
        };
        let mut desk = SharedFrontingDesk(Arc::new(Mutex::new(FrontingDesk {
            now: 0,
            frontmost: Some(OTHER_APPLICATION_PID),
            pending: None,
            refuse_front_of: script.refuse_restore.then_some(OTHER_APPLICATION_PID),
            front_latency_ms: script.front_latency_ms.unwrap_or(2),
            restore_latency_ms: script.restore_latency_ms,
            measured_restore_ms: script.measured_restore_ms,
            unit_failure: script.unit_failure.clone(),
            seize_after_first_unit: script.seize_after_first_unit,
            units_posted: 0,
            image_frontmost: None,
            front_requests: Vec::new(),
        })));
        let chunks_started = std::cell::Cell::new(0);
        let scripted_cancel = || {
            chunks_started.set(chunks_started.get() + 1);
            cancelled() || (script.cancel_after_first_chunk && chunks_started.get() > 1)
        };
        let plan = cerebellum_computer::dispatch::BracketPlan {
            target_pid: request.synthetic.target.pid,
            units,
            maximum_interval_ms: request.maximum_interval_ms,
            maximum_seize_detection_latency_ms: request.maximum_seize_detection_latency_ms,
        };
        let mut idle = cerebellum_computer::dispatch::UserIdleEstimator::new();
        Ok(match self.1.take() {
            Some(mut hooks) => {
                cerebellum_computer::platform::run_hooked_fronted(
                    &mut desk,
                    &mut idle,
                    plan,
                    &scripted_cancel,
                    hooks.as_mut(),
                    None,
                )
                .report
            }
            None => cerebellum_computer::dispatch::run_fronting_bracket(
                &mut desk,
                &mut idle,
                plan,
                &scripted_cancel,
            ),
        })
    }

    fn read_fronted(
        &mut self,
        target: &ProcessGrant,
        bound: u64,
        cancelled: &dyn Fn() -> bool,
        read: &mut dyn FnMut(),
    ) -> Result<cerebellum_computer::dispatch::BracketReport, DriverError> {
        let (script, frontmost) = {
            let shared = self.0.lock().unwrap();
            (shared.fronted.clone(), shared.image_frontmost.clone())
        };
        let mut desk = SharedFrontingDesk(Arc::new(Mutex::new(FrontingDesk {
            now: 0,
            frontmost: Some(OTHER_APPLICATION_PID),
            pending: None,
            refuse_front_of: script.refuse_restore.then_some(OTHER_APPLICATION_PID),
            front_latency_ms: script.front_latency_ms.unwrap_or(2),
            restore_latency_ms: script.restore_latency_ms,
            measured_restore_ms: script.measured_restore_ms,
            unit_failure: None,
            seize_after_first_unit: false,
            units_posted: 0,
            image_frontmost: Some(frontmost),
            front_requests: Vec::new(),
        })));
        let plan = cerebellum_computer::dispatch::BracketPlan {
            target_pid: target.pid,
            units: 1,
            maximum_interval_ms: bound,
            maximum_seize_detection_latency_ms: 50,
        };
        let mut idle = cerebellum_computer::dispatch::UserIdleEstimator::new();
        let report = match self.1.take() {
            Some(mut hooks) => {
                cerebellum_computer::platform::run_hooked_fronted(
                    &mut desk,
                    &mut idle,
                    plan,
                    cancelled,
                    hooks.as_mut(),
                    Some(read),
                )
                .report
            }
            None => cerebellum_computer::dispatch::run_fronting_read(
                &mut desk, &mut idle, plan, cancelled, read,
            ),
        };
        self.0
            .lock()
            .unwrap()
            .image_front_requests
            .extend(desk.0.lock().unwrap().front_requests.clone());
        Ok(report)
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

    fn menu_is_open(&self, _pid: u32) -> bool {
        self.0.lock().unwrap().menu_open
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
            // A post call returning is not an effect, and the five request
            // schemas declare no post-condition to check: indeterminate is
            // the only honest answer this driver can give.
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

/// How the fake desk behind a fronting bracket misbehaves.
#[derive(Debug, Clone, Default)]
struct FrontingScript {
    refuse_restore: bool,
    cancel_after_first_chunk: bool,
    /// The desk's prior restore timing, supplied so dispatch tests can check
    /// posting and restoring rather than admission without that evidence.
    measured_restore_ms: u64,
    /// How long a fronting request takes to take effect; 2 ms when unset.
    front_latency_ms: Option<u64>,
    /// A restore may be slower than both the front and its prior measurement.
    restore_latency_ms: Option<u64>,
    /// When set, every unit post fails this way instead of succeeding.
    unit_failure: Option<SequencePostFailure>,
    /// When set, input from another process shows up once a unit has been
    /// posted, so the bracket stops after posting.
    seize_after_first_unit: bool,
}

type FrontedScript = FrontingScript;

/// The application in front when a bracket starts.
const OTHER_APPLICATION_PID: u32 = 100;

/// A desk on a fake clock: a fronting request takes effect `front_latency_ms`
/// later, and each unit takes 3 ms to post.
struct FrontingDesk {
    now: u64,
    frontmost: Option<u32>,
    pending: Option<(u32, u64)>,
    refuse_front_of: Option<u32>,
    front_latency_ms: u64,
    restore_latency_ms: Option<u64>,
    measured_restore_ms: u64,
    unit_failure: Option<SequencePostFailure>,
    seize_after_first_unit: bool,
    units_posted: usize,
    image_frontmost: Option<Arc<std::sync::atomic::AtomicU32>>,
    front_requests: Vec<u32>,
}

impl FrontingDesk {
    fn advance(&mut self, milliseconds: u64) {
        self.now += milliseconds;
        if let Some((pid, at)) = self.pending {
            if self.now >= at {
                self.frontmost = Some(pid);
                if let Some(frontmost) = &self.image_frontmost {
                    frontmost.store(pid, std::sync::atomic::Ordering::SeqCst);
                }
                self.pending = None;
            }
        }
    }
}

impl cerebellum_computer::dispatch::FrontingBracketHost for FrontingDesk {
    type Tap = ();
    fn measured_restore_latency_ms(&mut self) -> Option<u64> {
        Some(self.measured_restore_ms)
    }
    fn record_restore_latency_ms(&mut self, milliseconds: u64) {
        self.measured_restore_ms = milliseconds;
    }
    fn now_ms(&mut self) -> u64 {
        self.now
    }
    fn pause_ms(&mut self, milliseconds: u64) {
        self.advance(milliseconds);
    }
    fn frontmost_pid(&mut self) -> Option<u32> {
        self.frontmost
    }
    fn front_target(&mut self, pid: u32, stopped: &dyn Fn() -> bool) -> bool {
        self.request_front_while(pid, &mut || {
            cerebellum_computer::dispatch::may_act(
                &cerebellum_computer::dispatch::OpenGate,
                || !stopped(),
                &cerebellum_core::dispatch_witness::DispatchWitness::outside_tool_calls(),
            )
            .ok()
        })
    }
    fn request_front(&mut self, pid: u32, _leave: cerebellum_computer::dispatch::MayAct) -> bool {
        self.return_to_previous(pid)
    }
    fn return_to_previous(&mut self, pid: u32) -> bool {
        self.front_requests.push(pid);
        if self.refuse_front_of != Some(pid) {
            let latency = if pid == OTHER_APPLICATION_PID {
                self.restore_latency_ms.unwrap_or(self.front_latency_ms)
            } else {
                self.front_latency_ms
            };
            self.pending = Some((pid, self.now + latency));
        }
        true
    }
    fn our_pid(&self) -> i64 {
        7
    }
    fn create_tap(&mut self) -> Option<()> {
        Some(())
    }
    fn read_idle(&mut self) -> cerebellum_computer::platform::IdleReading {
        cerebellum_computer::platform::IdleReading::Milliseconds(60_000)
    }
    fn drain(&mut self, _tap: &()) -> Vec<cerebellum_computer::dispatch::SourcedInputEvent> {
        if self.seize_after_first_unit && self.units_posted > 0 {
            return vec![cerebellum_computer::dispatch::SourcedInputEvent {
                source_unix_process_id: 999,
                detection_latency_ms: 1,
                platform_delivery_latency_ms: None,
            }];
        }
        Vec::new()
    }
    fn post_heartbeat(&mut self) -> cerebellum_computer::dispatch::HeartbeatProbe {
        cerebellum_computer::dispatch::HeartbeatProbe {
            marker: cerebellum_computer::dispatch::HeartbeatMarker::new(1),
            posted_at_ms: self.now,
            our_pid: 7,
        }
    }
    fn observe_heartbeat(
        &mut self,
        _tap: &(),
        probe: cerebellum_computer::dispatch::HeartbeatProbe,
        _watcher: &mut cerebellum_computer::dispatch::SeizeWatcher,
    ) -> cerebellum_computer::dispatch::HeartbeatObservation {
        cerebellum_computer::dispatch::HeartbeatObservation::Seen {
            marker: probe.marker,
            source_unix_process_id: 7,
            observed_at_ms: probe.posted_at_ms,
        }
    }
    fn post_unit(
        &mut self,
        _index: usize,
    ) -> Result<cerebellum_computer::dispatch::UnitPosted, SequencePostFailure> {
        self.advance(3);
        if let Some(failure) = self.unit_failure.clone() {
            return Err(failure);
        }
        self.units_posted += 1;
        Ok(cerebellum_computer::dispatch::UnitPosted {
            posts_returned: 2,
            generation_verifications: 4,
        })
    }
}

/// The bracket and its owned cleanup host share the original fake OS clock.
/// Neither a read callback nor an observer tap is retained by cleanup.
#[derive(Clone)]
struct SharedFrontingDesk(Arc<Mutex<FrontingDesk>>);

impl SharedFrontingDesk {
    fn snapshot(&self) -> Option<HardwareInputSnapshot> {
        let desk = self.0.lock().unwrap();
        Some(HardwareInputSnapshot {
            coverage_start_ms: 0,
            last_input_ms: (desk.seize_after_first_unit && desk.units_posted > 0)
                .then_some(desk.now),
        })
    }
}

impl RestoreHostSource for SharedFrontingDesk {
    fn restore_host(&self) -> Box<dyn FrontingRestoreHost> {
        Box::new(self.clone())
    }
}

impl FrontingRestoreHost for SharedFrontingDesk {
    fn now_ms(&mut self) -> u64 {
        self.0.lock().unwrap().now
    }
    fn pause_ms(&mut self, milliseconds: u64) {
        self.0.lock().unwrap().advance(milliseconds);
    }
    fn frontmost_pid(&mut self) -> Option<u32> {
        self.0.lock().unwrap().frontmost
    }
    fn request_front(&mut self, pid: u32) -> bool {
        self.0.lock().unwrap().return_to_previous(pid)
    }
    fn hardware_input_snapshot(&mut self) -> Option<HardwareInputSnapshot> {
        self.snapshot()
    }
}

impl FrontingBracketHost for SharedFrontingDesk {
    type Tap = ();
    fn measured_restore_latency_ms(&mut self) -> Option<u64> {
        self.0.lock().unwrap().measured_restore_latency_ms()
    }
    fn record_restore_latency_ms(&mut self, milliseconds: u64) {
        self.0
            .lock()
            .unwrap()
            .record_restore_latency_ms(milliseconds);
    }
    fn now_ms(&mut self) -> u64 {
        self.0.lock().unwrap().now
    }
    fn pause_ms(&mut self, milliseconds: u64) {
        self.0.lock().unwrap().advance(milliseconds);
    }
    fn frontmost_pid(&mut self) -> Option<u32> {
        self.0.lock().unwrap().frontmost
    }
    fn front_target(&mut self, pid: u32, stopped: &dyn Fn() -> bool) -> bool {
        self.0.lock().unwrap().front_target(pid, stopped)
    }
    fn request_front(&mut self, pid: u32, _leave: cerebellum_computer::dispatch::MayAct) -> bool {
        self.return_to_previous(pid)
    }
    fn return_to_previous(&mut self, pid: u32) -> bool {
        self.0.lock().unwrap().return_to_previous(pid)
    }
    fn our_pid(&self) -> i64 {
        7
    }
    fn create_tap(&mut self) -> Option<()> {
        Some(())
    }
    fn read_idle(&mut self) -> cerebellum_computer::platform::IdleReading {
        self.0.lock().unwrap().read_idle()
    }
    fn drain(&mut self, tap: &()) -> Vec<cerebellum_computer::dispatch::SourcedInputEvent> {
        self.0.lock().unwrap().drain(tap)
    }
    fn post_heartbeat(&mut self) -> cerebellum_computer::dispatch::HeartbeatProbe {
        self.0.lock().unwrap().post_heartbeat()
    }
    fn observe_heartbeat(
        &mut self,
        tap: &(),
        probe: cerebellum_computer::dispatch::HeartbeatProbe,
        watcher: &mut cerebellum_computer::dispatch::SeizeWatcher,
    ) -> cerebellum_computer::dispatch::HeartbeatObservation {
        self.0
            .lock()
            .unwrap()
            .observe_heartbeat(tap, probe, watcher)
    }
    fn post_unit(
        &mut self,
        index: usize,
    ) -> Result<cerebellum_computer::dispatch::UnitPosted, SequencePostFailure> {
        self.0.lock().unwrap().post_unit(index)
    }
    fn hardware_input_snapshot(&mut self) -> Option<HardwareInputSnapshot> {
        self.snapshot()
    }
}

type TestPlane = ComputerPlane<InMemoryCaptureBackend, SyntheticDriver>;

/// A plane whose target application is frontmost with a plain text field
/// focused, so the keystroke rows' secure-field check and frontmost check
/// both pass and a dispatch reaches the driver.
fn plane_with(shared: &Arc<Mutex<Shared>>) -> TestPlane {
    ComputerPlane::with_synthetic_driver(SyntheticDriver::factory(Arc::clone(shared)))
        .with_permission_liveness(super::support::computer::live_permissions())
        .with_app_state_source(focused_text_desk().source())
}

/// Snapshot the dispatch calls made so far, without holding the lock into an
/// await point.
fn dispatched_calls(shared: &Arc<Mutex<Shared>>) -> Vec<DispatchedCall> {
    shared.lock().unwrap().calls.clone()
}

async fn serve(
    plane: &TestPlane,
    name: &str,
    arguments: Value,
    management: &Arc<ManagementPlane>,
    clock: &FakeClock,
) -> Value {
    plane
        .serve(
            servable(name).expect("the capability is servable"),
            &arguments,
            ServeContext {
                cancel: cerebellum::CancelHandle::for_uninterruptible_probe(),
                grantee: GRANTEE,
                identity: identity(),
                apps: &management.apps,
                consent: no_relay(),
                clock,
                now_ms: 10,
            },
            |_| InMemoryCaptureBackend::default(),
        )
        .await
        .expect("detect-only validation preserves the reply")
}

fn type_request() -> Value {
    json!({"target": TARGET_BUNDLE_ID, "text": "hi"})
}

fn keys_request(keys: &[&str]) -> Value {
    json!({"keys": keys, "target": TARGET_BUNDLE_ID})
}
