//! A scripted platform for held-key and temporary-front wire fixtures. It has
//! no native fallback, so an unexpected operation cannot reach the desktop.

use crate::test_support::HANG_GUARD;
use cerebellum_computer::platform::*;
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct Sequence {
    pub posted: tokio::sync::Notify,
    pub events: Mutex<Vec<(usize, bool)>>,
}

/// What the script asks of a driver that brings its window to the front. The
/// module's tests supply one, and `PlatformDriver` itself can't be boxed.
pub trait FrontedScript: Send {
    fn hooks(&mut self, hooks: Box<dyn FrontedDispatchHooks>) -> bool;
    fn text_guard(&mut self, guard: Box<dyn TypedTextGuard>) -> bool;
    fn front(
        &mut self,
        leave: cerebellum_computer::dispatch::MayAct,
        request: FrontedDispatchRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<cerebellum_computer::dispatch::BracketReport, DriverError>;
    fn per_pid(
        &mut self,
        leave: cerebellum_computer::dispatch::MayAct,
        request: SyntheticDispatchRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<DispatchResult, DriverError>;
    fn effect(
        &mut self,
        request: EffectObservationRequest,
    ) -> Result<EffectObservationResult, DriverError>;
}

impl<D: PlatformDriver + Send> FrontedScript for D {
    fn hooks(&mut self, hooks: Box<dyn FrontedDispatchHooks>) -> bool {
        self.accept_fronted_dispatch_hooks(hooks)
    }
    fn text_guard(&mut self, guard: Box<dyn TypedTextGuard>) -> bool {
        self.accept_typed_text_guard(guard)
    }
    fn front(
        &mut self,
        leave: cerebellum_computer::dispatch::MayAct,
        request: FrontedDispatchRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<cerebellum_computer::dispatch::BracketReport, DriverError> {
        self.dispatch_fronted(leave, request, cancelled)
    }
    fn per_pid(
        &mut self,
        leave: cerebellum_computer::dispatch::MayAct,
        request: SyntheticDispatchRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<DispatchResult, DriverError> {
        self.dispatch_per_pid(leave, request, cancelled)
    }
    fn effect(
        &mut self,
        request: EffectObservationRequest,
    ) -> Result<EffectObservationResult, DriverError> {
        self.observe_effect(request)
    }
}

pub struct Driver {
    sequence: Arc<Sequence>,
    fronted: Option<Box<dyn FrontedScript>>,
}

impl Driver {
    pub fn scripted(sequence: Arc<Sequence>) -> Self {
        Self {
            sequence,
            fronted: None,
        }
    }

    pub fn fronted(driver: Box<dyn FrontedScript>) -> Self {
        Self {
            sequence: Arc::default(),
            fronted: Some(driver),
        }
    }
}

macro_rules! reject {
    ($name:ident ($($arg:ident: $ty:ty),* $(,)?) -> $result:ty) => {
        fn $name(&mut self, $($arg: $ty),*) -> $result {
            $(let _ = $arg;)*
            panic!("unexpected operation in scripted driver: {}", stringify!($name));
        }
    };
}

impl PlatformDriver for Driver {
    fn accept_fronted_dispatch_hooks(&mut self, hooks: Box<dyn FrontedDispatchHooks>) -> bool {
        self.fronted
            .as_mut()
            .is_some_and(|driver| driver.hooks(hooks))
    }

    fn accept_typed_text_guard(&mut self, guard: Box<dyn TypedTextGuard>) -> bool {
        self.fronted
            .as_mut()
            .is_some_and(|driver| driver.text_guard(guard))
    }

    fn dispatch_fronted(
        &mut self,
        leave: cerebellum_computer::dispatch::MayAct,
        request: FrontedDispatchRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<cerebellum_computer::dispatch::BracketReport, DriverError> {
        self.fronted
            .as_mut()
            .expect("a fronted wire fixture")
            .front(leave, request, cancelled)
    }
    fn capability_declarations(
        &self,
        _: &CapabilityAdvertisementContext,
    ) -> Vec<CapabilityDeclaration> {
        Vec::new()
    }
    reject!(
        read_accessibility_tree(
            request: AccessibilityTreeRequest,
        ) -> Result<AccessibilityTreeResult, DriverError>
    );
    reject!(
        resolve_element(
            request: ElementResolutionRequest,
        ) -> Result<ElementResolutionResult, DriverError>
    );
    reject!(
        dispatch_semantic(
            leave: cerebellum_computer::dispatch::MayAct,
            request: SemanticDispatchRequest,
        ) -> Result<DispatchResult, DriverError>
    );
    fn dispatch_per_pid(
        &mut self,
        leave: cerebellum_computer::dispatch::MayAct,
        request: SyntheticDispatchRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<DispatchResult, DriverError> {
        if let Some(driver) = &mut self.fronted {
            return driver.per_pid(leave, request, cancelled);
        }
        let sequence = &self.sequence;
        use process_event::{post_guarded_event_sequence, SyntheticStep, SyntheticStepRole};
        let roles = match &request.action {
            SyntheticAction::KeyCombination { .. } => vec![
                SyntheticStepRole::Press,
                SyntheticStepRole::Press,
                SyntheticStepRole::Release,
                SyntheticStepRole::Release,
                SyntheticStepRole::SelfContained,
            ],
            typed @ SyntheticAction::TypeText { .. } => typed.step_roles(),
            other => panic!("unexpected action in scripted driver: {other:?}"),
        };
        let steps = roles
            .into_iter()
            .enumerate()
            .map(|(event, role)| SyntheticStep { event, role })
            .collect();
        let failure = post_guarded_event_sequence(steps, cancelled, |index, event, recovery| {
            if let Some(event) = event {
                sequence.events.lock().unwrap().push((event, recovery));
            }
            // Pause after two posts: two keys held, or one character typed. Cancellation must still
            // run the paired recovery releases, but never the remaining step.
            if index == 2 && event.is_none() && !recovery {
                sequence.posted.notify_one();
                let end = std::time::Instant::now() + HANG_GUARD;
                while !cancelled() && std::time::Instant::now() < end {
                    std::thread::yield_now();
                }
            }
            Ok::<_, ProcessEventRefusal>(2)
        })
        .expect_err("Cancel must interrupt the sequence");
        Err(DriverError::SyntheticDispatchFailed(SequencePostFailure {
            posts_returned: failure.posts_returned,
            refusal: failure.refusal.unwrap_or(ProcessEventRefusal::Cancelled),
            held_state: failure.held_state,
        }))
    }
    reject!(
        dispatch_global(
            leave: cerebellum_computer::dispatch::MayAct,
            request: GlobalDispatchRequest,
            cancelled: &dyn Fn() -> bool,
        ) -> Result<DispatchResult, DriverError>
    );
    reject!(
        release_held(target: &ProcessGrant, action: &SyntheticAction) -> Result<u64, DriverError>
    );
    fn query_focus(&mut self, _: FocusQueryRequest) -> Result<FocusQueryResult, DriverError> {
        Ok(FocusQueryResult {
            matches_target: true,
        })
    }
    fn fronting_snapshot(&mut self, _: &ProcessGrant) -> Result<FrontingSnapshot, DriverError> {
        Err(DriverError::Unsupported(
            "script captures no fronting state",
        ))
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
        _: InputObservationRequest,
    ) -> Result<InputObservationResult, DriverError> {
        Ok(InputObservationResult {
            human_or_ambiguous_input: false,
            detection_latency_ms: 1,
        })
    }
    fn observe_effect(
        &mut self,
        request: EffectObservationRequest,
    ) -> Result<EffectObservationResult, DriverError> {
        self.fronted
            .as_mut()
            .expect("a fronted wire fixture")
            .effect(request)
    }
    fn verify_attendance(
        &mut self,
        _: AttendancePreconditionRequest,
    ) -> Result<AttendancePreconditionResult, DriverError> {
        Ok(AttendancePreconditionResult {
            valid: true,
            lease_generation: Some("fixture-lease".into()),
            age_ms: Some(1),
        })
    }
    fn session_locked(&self) -> Option<bool> {
        Some(false)
    }
}
