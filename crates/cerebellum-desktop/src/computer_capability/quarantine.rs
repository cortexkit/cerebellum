//! Capacity, stuck-worker quarantine and per-call work context for the
//! computer plane.
//!
//! Three things keep one hung application from stalling the plane:
//!
//! - **Permits.** Blocking platform work runs on a bounded pool. A call takes
//!   one work permit and one release permit, atomically, when it acquires its
//!   execution lane; a target-resolution query takes one work permit of its
//!   own. With no permit free the call is refused before anything is
//!   dispatched, so a run of stuck threads cannot grow without bound.
//! - **Execution quarantine.** While a call's blocking worker outlives the
//!   call's terminal decision, its application is marked busy for every
//!   conversation, by pid and by bundle identity. New calls on it are refused
//!   at once rather than queued behind a worker that may never return.
//! - **The call's work context.** Each blocking worker is handed the call's
//!   dispatch gate, work deadline and quarantine lease as values captured on
//!   the async side; a worker never looks up task-local state itself.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cerebellum_computer::app_state::person::{OwnInputLedger, Posting};
use cerebellum_computer::dispatch::{may_act, MayAct, MutationGate};
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_core::dispatch_witness::DispatchWitness;
use serde_json::{json, Value};

use super::call::DesktopCall;
use super::screen_lock::ScreenWatch;
use crate::computer_capability::restore::{capture_watch_generation, WatchGeneration};
use cerebellum_core::blocking_permits::CallPermits;
use cerebellum_core::call::TerminalCause;
use cerebellum_permissions::cancel_handle::CancelHandle;

#[cfg(any(test, desktop_fixtures))]
pub(crate) mod fixtures;

/// The call's terminal decision as a dispatch gate for blocking workers.
/// A call served outside a route (a direct test of the plane) has no terminal
/// decision, and its gate never closes.
pub struct ArbiterGate(pub Option<Arc<dyn DesktopCall>>);

impl MutationGate for ArbiterGate {
    fn begin_mutation(&self) -> bool {
        self.0
            .as_ref()
            .is_none_or(|terminal| terminal.begin_mutation().is_ok())
    }

    fn stopped(&self) -> bool {
        self.0.as_ref().is_some_and(|terminal| terminal.stopped())
    }
}

struct Entry {
    id: u64,
    pid: Option<u32>,
    bundle_identity: Option<String>,
    action: &'static str,
    terminal: Option<Arc<dyn DesktopCall>>,
}

impl Entry {
    /// A worker counts as stuck once its call has been answered while it is
    /// still running: the call's gate is stopped and the entry is still here.
    fn stuck(&self) -> bool {
        self.terminal
            .as_ref()
            .is_some_and(|terminal| terminal.stopped())
    }

    fn matches(&self, pid: Option<u32>, bundle_identity: Option<&str>) -> bool {
        (pid.is_some() && self.pid == pid)
            || bundle_identity.is_some_and(|wanted| {
                self.bundle_identity
                    .as_deref()
                    .is_some_and(|held| held.eq_ignore_ascii_case(wanted))
            })
    }
}

/// The plane-wide register of live call workers, separate from the
/// per-conversation lanes so a stuck worker is visible to every conversation.
#[derive(Default)]
pub struct ExecutionQuarantine {
    entries: Mutex<Vec<Entry>>,
    next: AtomicU64,
}

impl ExecutionQuarantine {
    /// Register a call's worker on its application. The returned lease
    /// removes the entry when the last holder drops it, which is when the
    /// worker really ends.
    pub(crate) fn enter(
        self: &Arc<Self>,
        bundle_identity: Option<String>,
        action: &'static str,
        terminal: Option<Arc<dyn DesktopCall>>,
    ) -> Arc<WorkerLease> {
        let watch_cutoff = capture_watch_generation();
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        self.entries.lock().unwrap().push(Entry {
            id,
            pid: None,
            bundle_identity,
            action,
            terminal,
        });
        Arc::new(WorkerLease {
            registry: Arc::clone(self),
            id,
            watch_cutoff,
        })
    }

    /// The stuck action holding this application, if any. A call never
    /// matches its own entry.
    pub(crate) fn busy(
        &self,
        own: Option<&WorkerLease>,
        pid: Option<u32>,
        bundle_identity: Option<&str>,
    ) -> Option<&'static str> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .filter(|entry| own.is_none_or(|own| own.id != entry.id))
            .find(|entry| entry.stuck() && entry.matches(pid, bundle_identity))
            .map(|entry| entry.action)
    }

    #[cfg(any(test, desktop_fixtures))]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.lock().unwrap().is_empty()
    }
}

/// One call worker's entry in the [`ExecutionQuarantine`].
pub struct WorkerLease {
    registry: Arc<ExecutionQuarantine>,
    id: u64,
    watch_cutoff: WatchGeneration,
}

impl WorkerLease {
    #[cfg(any(test, desktop_fixtures))]
    pub(crate) fn bind(&self, grant: &ProcessGrant) {
        self.bind_until(
            grant,
            Instant::now() + Duration::from_secs(30),
            &CancelHandle::pending(),
        );
    }

    /// Record the process the call acts on, now that it is known, so a call
    /// naming the application only by pid matches too.
    fn bind_until(&self, grant: &ProcessGrant, deadline: Instant, cancel: &CancelHandle) -> bool {
        let terminal = {
            let mut entries = self.registry.entries.lock().unwrap();
            let Some(entry) = entries.iter_mut().find(|entry| entry.id == self.id) else {
                return false;
            };
            entry.pid = Some(grant.pid);
            entry.bundle_identity = Some(grant.bundle_identity.clone());
            entry.terminal.clone()
        };
        // The cleanup wait owns no quarantine lock: another application must
        // still be able to enter, leave, or check this registry immediately.
        terminal.is_none_or(|terminal| {
            crate::computer_capability::restore::stop_late_fronting_target(
                terminal.fronting_domain(),
                grant.pid,
                Some(&grant.bundle_identity),
                self.watch_cutoff,
                deadline,
                || terminal.stopped() || cancel.is_cancelled(),
            )
        })
    }
}

impl Drop for WorkerLease {
    fn drop(&mut self) {
        self.registry
            .entries
            .lock()
            .unwrap()
            .retain(|entry| entry.id != self.id);
    }
}

/// The refusal for a call on an application a stuck worker still holds.
pub fn target_busy_reply(stuck_action: &str, step: &str) -> Value {
    json!({
        "outcome": "target_busy",
        "detail": {"dispatched": false, "step": step, "call": stuck_action},
        "remedy": format!(
            "an earlier {stuck_action} on this application has not returned; nothing was done. \
             Retry later or check the app"
        ),
    })
}

/// The refusal for a call that found no blocking-worker capacity free.
pub fn capacity_exhausted_reply(step: &str, call: &str) -> Value {
    json!({
        "outcome": "blocking_capacity_exhausted",
        "detail": {"dispatched": false, "step": step, "call": call},
        "remedy": "Too many earlier calls are still running, so this one wasn't started. Wait a few seconds, then call again.",
    })
}

/// The reply a worker returns when its call was stopped before the action
/// could start. The call's terminal decision has already been sent, so this
/// reply tells direct callers of the plane that no action was dispatched.
pub fn stopped_before_dispatch_reply() -> Value {
    json!({
        "outcome": "action_deadline_exceeded",
        "detail": {"dispatched": false, "step": "dispatch"},
    })
}

/// What one call's blocking workers are handed, captured on the async side.
#[derive(Clone)]
pub struct CallWork {
    pub(crate) terminal: Option<Arc<dyn DesktopCall>>,
    cancel: CancelHandle,
    gate: Arc<dyn MutationGate>,
    process_check: Option<Arc<super::ability_reach::ProcessCheck>>,
    /// The screen lock as this call's gates and reads see it.
    screen: ScreenWatch,
    #[cfg(target_os = "macos")]
    background_arm:
        Arc<std::sync::OnceLock<Option<Arc<super::restore::late_fronting::background::Armed>>>>,
    started: Instant,
    envelope_deadline: Option<Instant>,
    budget: Duration,
    parked: Arc<Mutex<Duration>>,
    lease: Option<Arc<WorkerLease>>,
    permits: Option<Arc<CallPermits>>,
    disclosures: Arc<Mutex<Vec<String>>>,
    activity: Option<Arc<super::activity::Activity>>,
    #[cfg(notes_reviewed)]
    _notes_turn: Option<Arc<tokio::sync::MutexGuard<'static, ()>>>,
}

tokio::task_local! {
    static CALL_WORK: CallWork;
}

impl CallWork {
    pub(crate) fn new(
        terminal: Option<Arc<dyn DesktopCall>>,
        budget: Duration,
        lease: Option<Arc<WorkerLease>>,
        permits: Option<Arc<CallPermits>>,
    ) -> Self {
        Self {
            gate: Arc::new(ArbiterGate(terminal.clone())),
            process_check: None,
            screen: ScreenWatch::default(),
            #[cfg(target_os = "macos")]
            background_arm: Arc::default(),
            terminal,
            cancel: CancelHandle::pending(),
            started: Instant::now(),
            envelope_deadline: cerebellum_core::call_context::CALL_DEADLINE
                .try_with(|end| end.into_std())
                .ok(),
            budget,
            parked: Arc::new(Mutex::new(Duration::ZERO)),
            lease,
            permits,
            disclosures: Arc::default(),
            activity: None,
            #[cfg(notes_reviewed)]
            _notes_turn: None,
        }
    }

    #[cfg(notes_reviewed)]
    pub(super) fn with_notes_turn(
        mut self,
        turn: Option<tokio::sync::MutexGuard<'static, ()>>,
    ) -> Self {
        // A worker can outlive the call's reply. Keep the turn until it returns.
        self._notes_turn = turn.map(Arc::new);
        self
    }

    /// The work context of a call served outside the plane's `serve`, such
    /// as a direct test of one handler: an open gate and no quarantine.
    fn unmanaged() -> Self {
        Self::new(
            None,
            Duration::from_millis(cerebellum_core::budgets::UNMANAGED_ACTION_WORK_MS),
            None,
            None,
        )
    }

    /// Run `future` with this as its call's work context.
    pub(crate) async fn scope<T>(self, future: impl std::future::Future<Output = T>) -> T {
        cerebellum_core::runtime::clock::scope_park_clock(
            Arc::clone(&self.parked),
            CALL_WORK.scope(self, future),
        )
        .await
    }

    /// The current call's work context. Read on the async side only; the
    /// value is then moved into the blocking job.
    pub(crate) fn current() -> Self {
        CALL_WORK
            .try_with(Clone::clone)
            .unwrap_or_else(|_| Self::unmanaged())
    }

    pub(super) fn with_cancel(mut self, cancel: CancelHandle) -> Self {
        self.cancel = cancel;
        self
    }

    pub(super) fn with_activity(
        mut self,
        activity: Option<Arc<super::activity::Activity>>,
    ) -> Self {
        self.activity = activity;
        self
    }

    pub(super) fn note_app(&self, identity: &str) {
        if let Some(activity) = &self.activity {
            activity.at_app(identity);
        }
    }

    pub(super) fn note_items_read(&self, count: usize) {
        if let Some(activity) = &self.activity {
            activity.items_read(count);
        }
    }

    pub(super) fn begin_effect(&self) -> Option<cerebellum_core::activity::Begun> {
        self.activity.as_ref().and_then(|activity| activity.begin())
    }

    pub(super) fn effect_returned(&self, begun: Option<cerebellum_core::activity::Begun>) {
        if let (Some(activity), Some(begun)) = (&self.activity, begun) {
            activity.returned(begun);
        }
    }

    pub(super) fn may_act(
        &self,
        target: Option<&ProcessGrant>,
        witness: &DispatchWitness,
        check_permission: impl FnOnce() -> bool,
    ) -> Option<MayAct> {
        if self.cancel.is_cancelled() || Instant::now() >= self.dispatch_deadline() {
            return None;
        }
        let the_gate_asks = self.terminal.is_some();
        let gate = self.ability_gate(target);
        may_act(&*gate, || the_gate_asks || check_permission(), witness).ok()
    }

    /// The call's budget and cancellation also apply when there is no route arbiter.
    pub(super) fn dispatch_expired(&self) -> bool {
        self.cancel.is_cancelled() || Instant::now() >= self.dispatch_deadline()
    }

    /// Close this call's gates once `screen` finds the screen locked.
    pub(super) fn with_screen(mut self, screen: ScreenWatch) -> Self {
        self.screen = screen;
        self
    }

    /// Whether the screen is locked, or was at an earlier check of this call.
    /// What was read across a lock is not used: a locked session can hide
    /// every application's interface, so it reads as though nothing is there.
    pub(super) fn screen_locked(&self) -> bool {
        self.screen.locked()
    }

    #[cfg(target_os = "macos")]
    pub(super) fn screen_watch(&self) -> ScreenWatch {
        self.screen.clone()
    }

    #[cfg(target_os = "macos")]
    pub(super) fn background_arm(
        &self,
        init: impl FnOnce() -> Option<super::restore::late_fronting::background::Armed>,
    ) -> Option<Arc<super::restore::late_fronting::background::Armed>> {
        self.background_arm
            .get_or_init(|| init().map(Arc::new))
            .clone()
    }

    /// Say in `reply` that the screen locked during this call, if it did; see
    /// [`super::screen_lock::settle_reply`].
    pub(super) fn settle_for_lock(
        &self,
        capability: cerebellum_computer::capability::ComputerCapability,
        reply: &mut Value,
    ) {
        super::screen_lock::settle_reply(capability, &self.screen, reply);
    }

    /// Whether work between two steps must end: the call was answered, or the
    /// screen locked.
    pub(super) fn must_end(&self) -> bool {
        self.stopped() || self.screen_locked()
    }

    pub(crate) fn gate(&self) -> Arc<dyn MutationGate> {
        self.ability_gate(None)
    }

    pub(super) fn gate_for(&self, target: &ProcessGrant) -> Arc<dyn MutationGate> {
        self.ability_gate(Some(target))
    }

    fn ability_gate(&self, target: Option<&ProcessGrant>) -> Arc<dyn MutationGate> {
        let gate = self.screen.guard(Arc::clone(&self.gate));
        match &self.process_check {
            Some(check) => Arc::new(super::ability_reach::ProcessGate(
                gate,
                check.clone(),
                target.cloned(),
            )),
            None => gate,
        }
    }

    pub(super) fn for_expected_app(
        mut self,
        context: &super::ServeContext<'_, impl cerebellum_core::clock::MonotonicClock>,
    ) -> Self {
        self.process_check =
            super::ability_reach::ProcessCheck::new(&context.consent, context.apps);
        self
    }

    pub(super) fn process_live(&self, process: &ProcessGrant) -> bool {
        self.process_check
            .as_ref()
            .is_none_or(|check| check.check(Some(process)))
    }

    pub(crate) fn stopped(&self) -> bool {
        self.gate.stopped()
    }

    /// When the work budget ends: lane acquisition plus the budget, with the
    /// time parked on a person added back. macOS caps its accessibility
    /// messages by it, and an action waiting for its badge to arrive is not
    /// sent once it has passed.
    pub(crate) fn deadline(&self) -> Instant {
        self.started + self.budget + *self.parked.lock().unwrap()
    }

    /// Consent extends the work budget but not the deadline for the call as
    /// a whole. Save the latter on the serving task for blocking workers.
    pub(super) fn dispatch_deadline(&self) -> Instant {
        let work_end = self.deadline();
        self.envelope_deadline
            .map_or(work_end, |end| end.min(work_end))
    }

    /// Cap this thread's accessibility messages at the call's remaining work
    /// budget for as long as the guard lives. Taken inside each blocking job.
    #[cfg(target_os = "macos")]
    pub(crate) fn bound_ax(&self) -> cerebellum_macos::ax_budget::AxCallBudget {
        cerebellum_macos::ax_budget::bound_messages_until(self.deadline())
    }

    /// Other platforms set no accessibility messaging timeouts.
    #[cfg(not(target_os = "macos"))]
    pub(crate) fn bound_ax(&self) -> NoAxBudget {
        NoAxBudget
    }

    /// Record the process this call acts on, and refuse it when a stuck
    /// worker from another call holds that process.
    pub(crate) async fn bind(
        &self,
        quarantine: &ExecutionQuarantine,
        grant: &ProcessGrant,
    ) -> Option<Value> {
        self.note_app(&grant.bundle_identity);
        if let Some(lease) = &self.lease {
            let lease = Arc::clone(lease);
            let grant = grant.clone();
            let deadline = self.dispatch_deadline();
            let cancel = self.cancel.clone();
            // Every production caller is an async serving task. A condvar
            // wait belongs on the blocking pool, never a Tokio worker.
            if !tokio::task::spawn_blocking(move || lease.bind_until(&grant, deadline, &cancel))
                .await
                .unwrap_or(false)
            {
                if let Some(terminal) = &self.terminal {
                    terminal.stop(if self.cancel.is_cancelled() {
                        TerminalCause::Cancelled
                    } else {
                        TerminalCause::Deadline
                    });
                }
                return Some(stopped_before_dispatch_reply());
            }
        }
        if let Some(check) = self.process_check.clone() {
            let grant = grant.clone();
            if !tokio::task::spawn_blocking(move || check.check(Some(&grant)))
                .await
                .unwrap_or(false)
            {
                return Some(stopped_before_dispatch_reply());
            }
        }
        quarantine
            .busy(
                self.lease.as_deref(),
                Some(grant.pid),
                Some(&grant.bundle_identity),
            )
            .map(|stuck| target_busy_reply(stuck, "preflight"))
    }

    pub(crate) fn permits(&self) -> Option<&Arc<CallPermits>> {
        self.permits.as_ref()
    }

    /// Keep a line for the call's reply that says something the call
    /// noticed and acted on, such as the application moving its own focus.
    pub(crate) fn disclose(&self, line: String) {
        self.disclosures.lock().unwrap().push(line);
    }

    /// The lines kept by [`Self::disclose`], once.
    pub(crate) fn take_disclosures(&self) -> Vec<String> {
        std::mem::take(&mut *self.disclosures.lock().unwrap())
    }

    /// Publish an open posting interval to the call's terminal decision, so
    /// the interval is closed when the terminal is chosen even if this worker
    /// stays blocked in the post. When the terminal has already been chosen,
    /// the interval is closed here and now, before any further step.
    pub(crate) fn publish_posting(&self, ledger: &Arc<OwnInputLedger>, posting: &Posting) {
        let Some(terminal) = &self.terminal else {
            return;
        };
        let start = posting.start();
        let closing = Arc::clone(ledger);
        if !terminal.publish_or_close(Box::new(move || closing.end_posting_at(start))) {
            ledger.end_posting_at(start);
        }
    }
}

/// Stands in for the macOS accessibility budget guard where there is none.
#[cfg(not(target_os = "macos"))]
pub(crate) struct NoAxBudget;
