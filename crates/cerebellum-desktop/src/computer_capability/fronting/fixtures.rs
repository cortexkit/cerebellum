use super::*;

pub fn scripted_background_obligation(
    terminal: Arc<dyn DesktopCall>,
    lock: Option<FrontingLockGuard>,
    target_name: String,
    purpose: FrontingPurpose,
    restore_fallback: bool,
) -> ObligationParts {
    ObligationParts {
        terminal,
        lock,
        target_name,
        mode: FrontingMode::Background,
        purpose,
        restore_fallback,
        front_effects: None,
    }
}

pub fn scripted_front_call<'a>(
    grant: &'a ProcessGrant,
    consent: &'a cerebellum_permissions::computer_grants::ConsentContext,
    cancel: &'a cerebellum_permissions::cancel_handle::CancelHandle,
    app_services: &'a crate::computer_capability::apps::Apps,
    conversation_key: &'a str,
    input_follows: bool,
) -> FrontCall<'a> {
    FrontCall {
        grant,
        consent,
        cancel,
        app_services,
        conversation_key,
        input_follows,
    }
}

pub enum ObservedFront {
    ReportedRestore(RestoreStatus),
    DecidedRestore(RestoreStatus),
    PersonAtDecision,
    Finished(Option<DeferredRestore>, bool),
    Refused(FrontingStop),
}

pub fn pretend_front_observation(end: &HookedEnd, observation: ObservedFront) -> HookedEnd {
    let mut changed = HookedEnd {
        measured: None,
        report: end.report.clone(),
        cell: end.cell.clone(),
        refusal: end.refusal,
        decided: end.decided,
        finished: end.finished,
    };
    match observation {
        ObservedFront::ReportedRestore(status) => changed.report.as_mut().unwrap().restore = status,
        ObservedFront::DecidedRestore(status) => changed.decided.as_mut().unwrap().restore = status,
        ObservedFront::PersonAtDecision => {
            changed
                .decided
                .as_mut()
                .unwrap()
                .person_input_during_fronting = true
        }
        ObservedFront::Finished(deferred, person) => changed.finished = Some((deferred, person)),
        ObservedFront::Refused(stop) => changed.refusal = Some(stop),
    }
    changed
}

pub fn decided_fronting(end: &HookedEnd) -> Option<RestoreDecided> {
    end.decided
}

pub fn was_front_refused(end: &HookedEnd) -> Option<FrontingStop> {
    end.refusal
}

pub fn recorded_restore(end: &HookedEnd) -> Option<&Arc<RestoreCell>> {
    end.cell.as_ref()
}

#[cfg(not(windows))]
pub fn recheck_front_focus(
    hooks: &CellHooks,
    source: Arc<dyn cerebellum_computer::app_state::source::AppStateSource>,
    grant: ProcessGrant,
) {
    hooks.check_focus_in_front(source, grant);
}

pub fn fronting_report(end: &HookedEnd) -> Option<&cerebellum_computer::dispatch::BracketReport> {
    end.report.as_ref()
}

pub fn bracket_finished(end: &HookedEnd) -> Option<(Option<DeferredRestore>, bool)> {
    end.finished
}

pub fn fronted_window(front: &OneWayFront) -> bool {
    front.fronted
}

pub fn prepare_refusal(stopped: &PrepareStop) -> FrontingStop {
    stopped.stop
}

pub fn refusal_reason(fronting: &Fronting) -> Option<NotFrontedReason> {
    fronting.not_fronted_reason
}

pub fn register_scripted_obligation(
    parts: &mut ObligationParts,
    previous: u32,
    target: u32,
    host: Box<dyn FrontingRestoreHost>,
    gate: Option<Arc<cerebellum_computer::dispatch::CutoffGate>>,
) -> Option<(Arc<RestoreCell>, bool)> {
    parts.register(previous, target, host, gate)
}

pub trait FrontingLockFixture {
    fn isolated() -> Self;
    fn domain(&self) -> usize;
    fn held(&self) -> bool;
    fn wait_until_contended(&self) -> impl Future<Output = ()>;
    fn try_take(&self) -> Option<tokio::sync::OwnedMutexGuard<()>>;
}

use std::future::Future;

impl FrontingLockFixture for FrontingLock {
    fn isolated() -> Self {
        Self::isolated()
    }
    fn domain(&self) -> usize {
        self.domain()
    }
    fn held(&self) -> bool {
        self.held()
    }
    fn wait_until_contended(&self) -> impl Future<Output = ()> {
        self.wait_until_contended()
    }
    fn try_take(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        self.try_take()
    }
}

pub trait FrontingHooksFixture {
    fn allow_second_front(&self, second: SecondFront);
    fn cell(&self) -> Option<Arc<RestoreCell>>;
    fn cutoff(&self) -> Option<Arc<cerebellum_computer::dispatch::CutoffGate>>;
    fn cutoff_fired(&self) -> bool;
    fn end(&self) -> HookedEnd;
    fn focus_refusal(&self) -> Option<super::super::keystrokes::FocusRefusal>;
    fn peek(&self) -> HookedEnd;
    fn picture_may_acquire(&self) -> bool;
    fn picture_wait_until(&self) -> Option<Instant>;
}

impl FrontingHooksFixture for CellHooks {
    fn allow_second_front(&self, second: SecondFront) {
        self.allow_second_front(second);
    }
    fn cell(&self) -> Option<Arc<RestoreCell>> {
        self.cell()
    }
    fn cutoff(&self) -> Option<Arc<cerebellum_computer::dispatch::CutoffGate>> {
        self.cutoff()
    }
    fn cutoff_fired(&self) -> bool {
        self.cutoff_fired()
    }
    fn end(&self) -> HookedEnd {
        self.end()
    }
    fn focus_refusal(&self) -> Option<super::super::keystrokes::FocusRefusal> {
        self.focus_refusal()
    }
    fn peek(&self) -> HookedEnd {
        self.peek()
    }
    fn picture_may_acquire(&self) -> bool {
        self.picture_may_acquire()
    }
    fn picture_wait_until(&self) -> Option<Instant> {
        self.picture_wait_until()
    }
}

pub trait SecondFrontFixture {
    fn retaking(
        lock: FrontingLock,
        held: Arc<super::super::held_input::HeldInput>,
        approved: impl FnMut() -> bool + Send + 'static,
    ) -> Self;
    fn unless_focus_is_secure(
        self,
        source: Arc<dyn cerebellum_computer::app_state::source::AppStateSource>,
        grant: ProcessGrant,
        work: super::super::quarantine::CallWork,
    ) -> Self;
}

impl SecondFrontFixture for SecondFront {
    fn retaking(
        lock: FrontingLock,
        held: Arc<super::super::held_input::HeldInput>,
        approved: impl FnMut() -> bool + Send + 'static,
    ) -> Self {
        Self::retaking(lock, held, approved)
    }
    fn unless_focus_is_secure(
        self,
        source: Arc<dyn cerebellum_computer::app_state::source::AppStateSource>,
        grant: ProcessGrant,
        work: super::super::quarantine::CallWork,
    ) -> Self {
        self.unless_focus_is_secure(source, grant, work)
    }
}

pub trait FrontingReplyFixture {
    fn apply(self, reply: &mut Value);
    fn untouched(mode: AppUse) -> Self;
    fn stopped(mode: AppUse, purpose: Purpose, stop: FrontingStop) -> Self;
    fn to_value(self) -> Value;
}

impl FrontingReplyFixture for Fronting {
    fn apply(self, reply: &mut Value) {
        self.apply(reply);
    }
    fn untouched(mode: AppUse) -> Self {
        Self::untouched(mode)
    }
    fn stopped(mode: AppUse, purpose: Purpose, stop: FrontingStop) -> Self {
        Self::stopped(mode, purpose, stop)
    }
    fn to_value(self) -> Value {
        self.to_value()
    }
}
