//! The needs-front press: a press on an element that reads disabled while
//! its application is in the background.
//!
//! Some applications disable window buttons (Mail's Send among them) while
//! they are not frontmost. Such a press brings the application forward for
//! that press and then runs the call's one restore decision, in the fixed
//! order of [`run_fronting_press`]: the pre-read and the badge were already
//! done on the async side, then the fronting lock, the guards, the restore
//! obligation, the front, the enabled poll, the press, the settle and the
//! restore decision.
//!
//! A press that is one step of a batch takes the rest of the batch with it:
//! the application is brought forward once, the later steps are pressed while
//! it stays in front, each without waiting for its badge, and one restore
//! decision follows the last step's settle. A later step whose admission
//! would have to ask the person stops the run there instead of waiting with
//! the application in front.

use super::fronted_menu::{NextMenu, RunMenus};
use super::menu_settle::person_input_since;
use super::*;
use crate::computer_capability::fronting::{
    absorb_own_front, decide_with_restore_budget, held_input_confirmed, not_fronted_reply,
    stop_ends_call, target_unchanged_since_seen, FrontCall, Fronting, ObligationParts, PrepareStop,
    Purpose, FRONT_SEIZE_LATENCY_MS,
};
use crate::terminal_arbiter::{FrontingPurpose, RestoreCell, RestoreDecided};
use cerebellum_computer::dispatch::{
    not_fronted_reason, run_fronting_press, FrontingBracketHost, FrontingPressHost, FrontingStop,
    HeartbeatObservation, HeartbeatProbe, MenuOpening, PressPlan, PressPreRead, PressRunStop,
    RestoreClaim, RestoreStatus, SeizeWatcher, SettleEnd, SourcedInputEvent, UnitPosted,
};
use cerebellum_computer::platform::{FrontingSession, IdleReading, SequencePostFailure};
use cerebellum_core::config::AppUse;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

/// One press of a run: the element, by the id the conversation was shown
/// and its handle.
pub(super) struct PressStep {
    pub(super) element_id: String,
    pub(super) handle: ElementHandle,
}

/// What the later steps of a batch need, gathered on the async side, to be
/// pressed while their application is in front.
pub(super) struct LaterSteps {
    steps: Vec<PressStep>,
    /// One badge identity per later step. Captured here because the
    /// task-locals naming the acting agent do not follow work onto the
    /// blocking thread that presses.
    badges: Vec<Option<super::super::cursor::Identity>>,
    /// Schedules each later step's badge as the call's first press did: in
    /// background mode inside the preview, which the badge stays in while
    /// the application is in front for the batch.
    scheduler: super::super::preview_call::Badges,
    /// The runtime the badges' own work is spawned on.
    runtime: tokio::runtime::Handle,
    /// Whether the batch application's grant is held now, so a step can be
    /// admitted without asking the person anything.
    admitted: Box<dyn Fn() -> bool + Send>,
}

/// Gather what pressing `steps` while the application is in front needs.
pub(super) fn later_steps(
    scheduler: &super::super::preview_call::Badges,
    management: &ManagementPlane,
    executable: &super::super::ExecutableReader,
    consent: &ConsentContext,
    grant: &ProcessGrant,
    agent_project_id: &str,
    steps: Vec<PressStep>,
) -> LaterSteps {
    let grants = management.computer_grants().clone();
    let caller = consent.caller.clone();
    // A development build its driver may use needs no grant to be held, the
    // same as when the batch's first step was admitted.
    let development_build = super::super::operator_apps::admits_development_build(
        management, &caller, executable, grant,
    );
    let need = management.app_need(
        &grant.bundle_identity,
        grant,
        management.application_name(grant),
    );
    LaterSteps {
        badges: steps
            .iter()
            .map(|_| {
                Some(super::super::cursor::Identity::current(
                    agent_project_id.to_owned(),
                ))
            })
            .collect(),
        steps,
        scheduler: scheduler.clone(),
        runtime: tokio::runtime::Handle::current(),
        admitted: Box::new(move || development_build || grants.holds(&caller, &need)),
    }
}

/// How a fronted run ended, for the reply that ends the action: whether the
/// front outlasted its bound, what fronting reports, and the fields a failed
/// restore puts on the reply.
pub(super) struct FrontedEnding {
    fronting: Fronting,
    bound_exceeded: bool,
    restore_failed: Option<serde_json::Map<String, Value>>,
}

impl FrontedEnding {
    pub(super) fn restore_failed(&self) -> bool {
        self.restore_failed.is_some()
    }

    pub(super) fn apply(&self, reply: &mut Value) {
        // A press that took effect is returned even when the front outlasted
        // its bound, saying so, rather than refused.
        if self.bound_exceeded && reply["outcome"] == "completed" {
            reply["fronting_bound_exceeded"] = json!(true);
        }
        if let (Some(fields), Some(object)) = (&self.restore_failed, reply.as_object_mut()) {
            for (name, value) in fields {
                object.insert(name.clone(), value.clone());
            }
        }
        self.fronting.apply(reply);
    }
}

/// What [`ComputerPlane::press_fronted`] presses, and for whom.
pub(super) struct FrontedPress<'a> {
    pub(super) identity: JournalIdentity,
    pub(super) management: &'a ManagementPlane,
    pub(super) consent: &'a ConsentContext,
    pub(super) cancel: &'a CancelHandle,
    pub(super) sessions: Arc<AppStateSessions>,
    pub(super) capability: ComputerCapability,
    pub(super) grant: ProcessGrant,
    pub(super) element_id: String,
    pub(super) handle: ElementHandle,
    pub(super) imaged_window: Option<ImagedWindow>,
    /// What the hit test of a point press read, carried to the press's row.
    pub(super) reads: Option<&'static str>,
    pub(super) gate: Arc<BadgeGate>,
    pub(super) work: super::super::quarantine::CallWork,
    pub(super) settle: Duration,
    pub(super) view: super::super::StateView,
    /// The batch's later steps, pressed in this run once the application is
    /// in front; `None` for a press alone.
    pub(super) later: Option<LaterSteps>,
}

/// The platform and the call, as the press run sees them from its blocking
/// thread. Step 0 is the press that needed the front; any later steps are a
/// batch's.
struct FrontedPressHost<'a, R, T, S>
where
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
{
    session: Box<dyn FrontingSession>,
    source: &'a dyn AppStateSource,
    sessions: &'a AppStateSessions,
    conversation_key: &'a str,
    grant: &'a ProcessGrant,
    steps: &'a [PressStep],
    imaged_window: Option<ImagedWindow>,
    /// One journal per step, each finished only after the restore decision
    /// so its row records how the front ended.
    journals: Vec<ElementJournal<'a, R, T, S>>,
    /// Starts one more journal, for a press that opens a menu.
    new_journal: &'a dyn Fn() -> ElementJournal<'a, R, T, S>,
    /// The journals of the presses that opened a menu, finished with the
    /// steps' own.
    menu_journals: Vec<ElementJournal<'a, R, T, S>>,
    menus: RunMenus,
    held: &'a super::super::held_input::HeldInput,
    cancel: &'a CancelHandle,
    gate: &'a BadgeGate,
    work: &'a super::super::quarantine::CallWork,
    expand_menus: bool,
    later: Option<LaterSteps>,
    parts: Option<ObligationParts>,
    cell: Option<Arc<RestoreCell>>,
    decided: Option<RestoreDecided>,
    change: Option<PersonChange>,
    /// Guard (1) stopped the front because the conversation never read the
    /// application. The run itself only knows the guard did not pass, and
    /// reports `PersonCheckUnreadable`; this says which stop it was.
    never_read: bool,
    press_replies: Vec<Option<Value>>,
    observed: Vec<Option<SettledView>>,
    /// A settle ended on the person's input, so the conversation's last-seen
    /// marks must stay from before it.
    person_input_in_settle: bool,
    /// The person used the keyboard or the mouse while the application was in
    /// front, in a settle or after it. What they did there is neither the
    /// press's effect nor something the conversation was shown.
    person_input_in_front: bool,
}

impl<R, T, S> FrontingBracketHost for FrontedPressHost<'_, R, T, S>
where
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
{
    type Tap = ();

    fn now_ms(&mut self) -> u64 {
        self.session.as_mut().now_ms()
    }
    fn pause_ms(&mut self, milliseconds: u64) {
        self.session.as_mut().pause_ms(milliseconds);
    }
    fn frontmost_pid(&mut self) -> Option<u32> {
        self.session.as_mut().frontmost_pid()
    }
    fn request_front(&mut self, pid: u32) -> bool {
        self.session.as_mut().request_front(pid)
    }
    fn our_pid(&self) -> i64 {
        self.session.as_ref().our_pid()
    }
    fn create_tap(&mut self) -> Option<()> {
        self.session.as_mut().open_observer().then_some(())
    }
    fn read_idle(&mut self) -> IdleReading {
        self.session.as_mut().read_idle()
    }
    fn drain(&mut self, _tap: &()) -> Vec<SourcedInputEvent> {
        self.session.as_mut().drain()
    }
    fn post_heartbeat(&mut self) -> HeartbeatProbe {
        self.session.as_mut().post_heartbeat()
    }
    fn observe_heartbeat(
        &mut self,
        _tap: &(),
        probe: HeartbeatProbe,
        watcher: &mut SeizeWatcher,
    ) -> HeartbeatObservation {
        self.session.as_mut().observe_heartbeat(probe, watcher)
    }
    fn post_unit(&mut self, _index: usize) -> Result<UnitPosted, SequencePostFailure> {
        // A press posts no input; the run never asks for a unit.
        Ok(UnitPosted::default())
    }
    fn hardware_input_snapshot(
        &mut self,
    ) -> Option<cerebellum_computer::dispatch::HardwareInputSnapshot> {
        self.session.as_mut().hardware_input_snapshot()
    }
    fn marker_tail_evidence(
        &mut self,
        _tap: &(),
    ) -> Option<cerebellum_computer::dispatch::MarkerTailEvidence> {
        self.session.as_mut().marker_tail_evidence()
    }
}

impl<R, T, S> FrontingPressHost for FrontedPressHost<'_, R, T, S>
where
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
{
    fn pre_read(&mut self, _step: usize) -> PressPreRead {
        // The async side already read the first step disabled with the
        // application in the background, which is why this run exists; the
        // run fronts at that step, so no later step is pre-read.
        PressPreRead {
            enabled: Some(false),
            frontmost: None,
        }
    }
    fn hold_for_badge(&mut self, step: usize, _wait_for_arrival: bool) -> bool {
        if step == 0 {
            // Held on the async side, with its own person check, before the
            // lock.
            return true;
        }
        // A later step's badge glides while the step goes ahead; nothing
        // waits for it with the application in front.
        let handle = &self.steps[step].handle;
        let can_preview = self.source.element_facts(handle).is_ok_and(|facts| {
            facts.pid.is_none_or(|pid| pid == self.grant.pid)
                && super::press_available(
                    self.source,
                    &facts,
                    handle,
                    self.journals[step].capability,
                )
                .is_ok()
        });
        if let Some(later) = self.later.as_mut().filter(|_| can_preview) {
            if let Some(badge) = later.badges.get_mut(step - 1).and_then(Option::take) {
                let _runtime = later.runtime.enter();
                let _ = later.scheduler.schedule(
                    badge,
                    cerebellum_computer::cursor::CursorKind::Press,
                    self.grant.clone(),
                    super::super::cursor::ReadAim {
                        preferred: Some(self.steps[step].handle.clone()),
                        focused: None,
                    },
                    None,
                    super::super::cursor::WindowChoice::Element,
                );
            }
        }
        // The person check every press makes before it is sent. The marks
        // it compares against were taken when the previous step settled.
        match person_change_since_seen(
            self.source,
            self.sessions,
            self.conversation_key,
            self.grant,
            ActsOn::NamedElement,
        ) {
            Ok(None) => true,
            Ok(Some(change)) => {
                self.change = Some(change);
                false
            }
            Err(()) => false,
        }
    }
    fn take_fronting_lock(&mut self, _wait_ms: u64) -> bool {
        // Taken on the async side, after the call's app lane.
        self.parts.is_some()
    }
    fn held_input_confirmed(&mut self) -> bool {
        held_input_confirmed(self.held)
    }
    fn person_changed_target(&mut self) -> Option<bool> {
        // The press is input to the application once it is in front, so the
        // front needs what the conversation was shown of it to check the
        // person against.
        match target_unchanged_since_seen(
            self.source,
            self.sessions,
            self.conversation_key,
            self.grant,
            ActsOn::NamedElement,
            true,
        ) {
            Ok(()) => Some(false),
            Err(PrepareStop {
                change: Some(change),
                ..
            }) => {
                self.change = Some(change);
                Some(true)
            }
            Err(stopped) => {
                self.never_read = stopped.stop == FrontingStop::TargetNotRead;
                None
            }
        }
    }
    fn cancelled(&mut self) -> bool {
        self.cancel.is_cancelled()
    }
    fn dispatch_gate_open(&mut self) -> bool {
        self.gate.begin_mutation()
    }
    fn register_restore_obligation(
        &mut self,
        previous: u32,
        target: u32,
    ) -> Result<(), FrontingStop> {
        let host = self.session.as_ref().restore_host();
        let Some(parts) = self.parts.as_mut() else {
            return Err(FrontingStop::TerminalAlreadyChosen);
        };
        match parts.register(previous, target, host, None) {
            Some((cell, true)) => {
                self.cell = Some(cell);
                Ok(())
            }
            Some((cell, false)) => {
                cell.decide();
                Err(FrontingStop::PreviousUnknown)
            }
            None => Err(FrontingStop::TerminalAlreadyChosen),
        }
    }
    fn begin_front_attempt(&mut self, front_instant_ms: u64) -> bool {
        self.cell
            .as_ref()
            .is_some_and(|cell| cell.begin_front_attempt(front_instant_ms))
    }
    fn front_attempt_returned(&mut self) {
        if let Some(cell) = &self.cell {
            cell.front_attempt_returned();
        }
        if self.session.as_mut().frontmost_pid() == Some(self.grant.pid) {
            absorb_own_front(
                self.source,
                self.sessions,
                self.conversation_key,
                self.grant,
            );
        }
    }

    fn front_confirmed(&mut self) {
        if let Some(cell) = &self.cell {
            cell.front_confirmed();
        }
    }
    fn admit_fronted_step(&mut self, _step: usize) -> bool {
        // Every step of a batch is in the application whose lane the call
        // holds, so only the grant could make a step wait: admitted when it
        // is held now, and otherwise the run stops rather than ask the
        // person with the application in front.
        self.later.as_ref().is_some_and(|later| (later.admitted)())
    }
    fn element_enabled(&mut self, step: usize) -> Option<bool> {
        self.source.element_enabled(&self.steps[step].handle)
    }
    fn open_menu(&mut self, step: usize, level: usize, bound_ms: u64) -> MenuOpening {
        #[cfg(target_os = "macos")]
        let _ax = cerebellum_macos::ax_budget::bound_messages_until(
            Instant::now() + Duration::from_millis(bound_ms),
        );
        #[cfg(not(target_os = "macos"))]
        let _ = bound_ms;
        let element = &self.steps[step];
        let (opener, role) = match self.menus.next(step, level, &element.handle) {
            NextMenu::Press(opener, role) => (opener, role),
            NextMenu::Stop(opening) => return opening,
            NextMenu::Stale => {
                self.press_replies[step] = Some(stale_element_reply());
                return MenuOpening::Refused;
            }
            NextMenu::Blocked(facts) => {
                let refused =
                    self.journals[step].refused(journal_role(Some(&facts)), "blocked_menu_item");
                self.press_replies[step] = Some(match refused {
                    Ok(()) => blocked_menu_item_reply(facts.title.as_deref()),
                    Err(()) => audit_unavailable_reply(false),
                });
                return MenuOpening::Refused;
            }
        };
        // Opening a menu acts on the application, so like the press it is
        // journaled before it is sent.
        let mut journal = (self.new_journal)();
        let token = match journal.intent(self.grant, &element.element_id, "open_menu", role) {
            Ok(token) => token,
            Err(refused) => {
                self.press_replies[step] = Some(if self.gate.refused_for_end() {
                    cancelled_before_dispatch_reply()
                } else {
                    refused.reply()
                });
                self.menu_journals.push(journal);
                return MenuOpening::Refused;
            }
        };
        let (opening, outcome) = match self.menus.open(&opener) {
            Ok(()) => (MenuOpening::Asked, "completed"),
            // An application that is busy showing the menu may answer late.
            Err(ElementActionError::Indeterminate) => {
                (MenuOpening::Asked, "dispatch_outcome_unknown")
            }
            Err(_) => (MenuOpening::NothingToOpen, "no_press_action"),
        };
        let recorded = journal.outcome(token, outcome);
        self.menu_journals.push(journal);
        if recorded.is_err() {
            self.press_replies[step] = Some(audit_unavailable_reply(false));
            return MenuOpening::Refused;
        }
        opening
    }
    fn close_menus(&mut self) {
        self.menus.close(self.person_input_in_settle);
    }
    fn press(&mut self, step: usize) -> bool {
        let pressed = &self.steps[step];
        if !self.menus.still_names(step, &pressed.handle) {
            self.press_replies[step] = Some(stale_element_reply());
            return false;
        }
        let baseline = || {
            self.sessions
                .latest(self.conversation_key, self.grant)
                .and_then(|read| settled_toggle_value(&read, &pressed.element_id))
        };
        let mut reply = press_blocking(
            self.source,
            &mut self.journals[step],
            self.grant,
            &pressed.element_id,
            &pressed.handle,
            self.imaged_window.take(),
            Some(&baseline),
        );
        if self.gate.refused_for_end() {
            reply = cancelled_before_dispatch_reply();
        }
        let done = reply["outcome"] == "completed";
        if done {
            self.menus.command_ran();
        }
        self.press_replies[step] = Some(reply);
        done
    }
    fn settle(
        &mut self,
        step: usize,
        bound_ms: u64,
        person_acted: &mut dyn FnMut(&mut Self) -> bool,
    ) -> SettleEnd {
        let (source, sessions, conversation_key, grant) = (
            self.source,
            self.sessions,
            self.conversation_key,
            self.grant,
        );
        let expand_menus = self.expand_menus;
        // Copied out of the host so the person check below can borrow the
        // host mutably while the pressed step is held.
        let steps = self.steps;
        let pressed = &steps[step];
        // A lock ends the settle too: what the hidden interface shows is not
        // the press's effect. It is not the person's input, though, so only
        // `acted` says how the settle ended.
        let work = self.work;
        let mut acted = false;
        let mut effects = std::mem::take(&mut self.journals[step].effects);
        let bound = Duration::from_millis(bound_ms);
        let start = std::time::Instant::now();
        if let Some(mut toggle) = self.journals[step].toggle.take() {
            toggle.confirm(source, grant, &pressed.handle, bound, || {
                acted = acted || person_acted(self);
                acted || work.screen_locked()
            });
            self.journals[step].toggle = Some(toggle);
        }
        let observed = settle_and_observe_view(
            source,
            sessions,
            conversation_key,
            grant,
            bound.saturating_sub(start.elapsed()),
            expand_menus,
            PersonWatch::Watched(&mut || {
                acted = acted || person_acted(self);
                acted || work.screen_locked()
            }),
            Some(PressedElement {
                element_id: &pressed.element_id,
                handle: &pressed.handle,
            }),
            Some(&mut effects),
        );
        self.journals[step].effects = effects;
        self.observed[step] = observed;
        if acted {
            self.person_input_in_settle = true;
            SettleEnd::PersonInput
        } else {
            SettleEnd::Quiet
        }
    }
    fn claim_restore(&mut self) -> RestoreClaim {
        let Some(cell) = self.cell.clone() else {
            return RestoreClaim::TakenByCleanup(RestoreStatus::NotNeeded);
        };
        // The call's one decision, which terminal cleanup may already have
        // made; either way this run reports it.
        let asked = Instant::now();
        let decided = decide_with_restore_budget(&cell);
        self.decided = Some(decided);
        // Closing a menu can move the application's focus, which must be over
        // before the marks below are taken.
        self.menus.finish_closing();
        // The decision looks for input before it asks for the previous
        // application, and the target stays in front until that arrives.
        self.person_input_in_front = self.person_input_in_settle
            || decided.person_input_during_fronting
            || person_input_since(self.source, self.grant, asked);
        // After the person's input in front, the marks read now would include
        // what they did in the application, so they are not taken as what the
        // conversation was shown.
        if decided.restore == RestoreStatus::Restored && !self.person_input_in_front {
            absorb_own_front(
                self.source,
                self.sessions,
                self.conversation_key,
                self.grant,
            );
        }
        RestoreClaim::TakenByCleanup(decided.restore)
    }
    fn finish_fronting(&mut self, _restore: RestoreStatus) {
        // Releases a lock that never reached a registered obligation.
        self.parts.take();
    }
}

/// Journal the press's one `element_disabled` refusal and answer it.
fn refuse_disabled<R, T, S>(
    source: &dyn AppStateSource,
    journal: &mut ElementJournal<'_, R, T, S>,
    element_id: &str,
    handle: &ElementHandle,
) -> Value
where
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
{
    let facts = source.element_facts(handle).ok();
    let role = journal_role(facts.as_ref());
    if journal.refused(role, "element_disabled").is_err() {
        return audit_unavailable_reply(false);
    }
    element_disabled_reply(
        facts.as_ref().and_then(|facts| facts.title.as_deref()),
        element_id,
        true,
    )
}

/// Whether a press that didn't complete may still have reached the
/// application, by its reply. Saying "not sent" of such a press makes an agent
/// repeat it, which can send an email twice.
fn press_may_have_landed(reply: &Value) -> bool {
    match reply["outcome"].as_str() {
        Some("dispatch_outcome_unknown") => true,
        Some("audit_unavailable") => reply["reason"] == "outcome_not_recorded",
        // The application was asked and answered with an error.
        Some("no_press_action") => reply["reason"] == "press_refused",
        _ => false,
    }
}

/// The refusal of a batch step that would have had to ask the person while
/// the application was in front.
fn step_needs_wait_reply() -> Value {
    json!({
        "outcome": "consent_unavailable",
        "remedy": "this step would have had to ask the person while the application was in \
                   front, so it was not pressed and the batch stopped here; the previous \
                   application was put back. Press the remaining elements in a new call",
    })
}

/// The fields that replace a press reply's when the previous application
/// could not be put back. Only fields the press rows declare are written:
/// the outcome, a remedy naming what was left in front, and the bundle
/// identity when that is the target.
fn disclose_failed_press_restore(
    reply: &mut Value,
    restore: RestoreStatus,
    grant: &ProcessGrant,
    app_name: &str,
) {
    let RestoreStatus::Failed { left_in_front } = restore else {
        return;
    };
    let left = match left_in_front {
        Some(pid) if pid == grant.pid => {
            reply["bundle_identity"] = json!(grant.bundle_identity);
            app_name.to_owned()
        }
        Some(pid) => format!("the application with pid {pid}"),
        None => "an application that could not be identified".to_owned(),
    };
    reply["outcome"] = json!("restore_failed");
    reply["remedy"] = json!(format!(
        "{left} was left in front and the application that was in front before could not be \
         put back; tell the person before anything else"
    ));
}

impl<B, R, T, S, D> crate::computer_capability::ComputerPlane<B, R, T, S, D>
where
    B: cerebellum_computer::capture::CaptureBackend + Send + 'static,
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
    D: cerebellum_computer::platform::PlatformDriver + 'static,
{
    /// Press an element that reads disabled while its application is in
    /// the background, bringing the application forward for the press and,
    /// in a batch, for the batch's later steps.
    pub(super) async fn press_fronted(&self, press: FrontedPress<'_>) -> PressDone {
        let FrontedPress {
            identity,
            management,
            consent,
            cancel,
            sessions,
            capability,
            grant,
            element_id,
            handle,
            imaged_window,
            reads,
            gate,
            work,
            settle,
            view,
            later,
        } = press;
        let mode = super::super::app_use::call_mode().unwrap_or(AppUse::Background);
        let app_name = management.application_name(&grant);
        let source = self.app_state_source.clone();
        let parts = self
            .prepare_temporary_front(
                FrontCall {
                    grant: &grant,
                    consent,
                    cancel,
                    management,
                    conversation_key: &identity.conversation_key,
                    input_follows: true,
                },
                FrontingPurpose::NeedsFront,
                false,
            )
            .await;
        let audit = self.audit.clone();
        let parts = match parts {
            Ok(parts) => Some(parts),
            Err(prepared) => {
                if prepared.stop != FrontingStop::FrontingNotAdmitted {
                    let fronting = Fronting::stopped(mode, Purpose::NeedsFront, prepared.stop);
                    return PressDone::alone(if stop_ends_call(prepared.stop) {
                        let mut reply = cancelled_before_dispatch_reply();
                        fronting.apply(&mut reply);
                        reply
                    } else {
                        not_fronted_reply(fronting)
                    });
                }
                // Nothing can own the restore, so the press is refused as in
                // a build that cannot front.
                None
            }
        };
        let make_driver = self.make_synthetic_driver.clone();
        let held = self.held_input.clone();
        let cancel = cancel.clone();
        let conversation_key = identity.conversation_key.clone();
        tokio::task::spawn_blocking(move || {
            let _ax = work.bound_ax();
            let _scope = AccessibilityReadScope::new(grant.pid, reads);
            let mut later = later;
            let mut steps = vec![PressStep { element_id, handle }];
            if let Some(later) = later.as_mut() {
                steps.append(&mut later.steps);
            }
            // A command that is never pressed ends the run before it: the batch
            // refuses it at its own step, with the previous application back.
            if let Some(blocked) = steps.iter().skip(1).position(|step| {
                source
                    .element_facts(&step.handle)
                    .is_ok_and(|facts| is_blocked_menu_item(source.as_ref(), &facts, &step.handle))
            }) {
                steps.truncate(blocked + 1);
            }
            let new_journal = || {
                let mut journal = ElementJournal::new(
                    audit_thread::token(audit.clone(), gate.clone(), work.dispatch_deadline()),
                    identity.clone(),
                    capability,
                    &grant,
                );
                journal.hold_refusals();
                journal
            };
            let mut journals: Vec<_> = steps.iter().map(|_| new_journal()).collect();
            let session = parts
                .as_ref()
                .and_then(|_| make_driver().fronting_session().ok());
            let (Some(parts), Some(session)) = (parts, session) else {
                let journal = &mut journals[0];
                if let Some(record) = Fronting::untouched(mode).row_record() {
                    journal.set_fronting(record);
                }
                let reply = refuse_disabled(
                    source.as_ref(),
                    journal,
                    &steps[0].element_id,
                    &steps[0].handle,
                );
                let _ = journal.finish();
                return PressDone::alone(reply);
            };
            let estimator = session.user_idle();
            let mut estimator = estimator
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let expand_menus =
                sessions.zoom_expands_menus(&conversation_key, &grant, view.zoom.as_deref());
            let mut host = FrontedPressHost {
                session,
                source: source.as_ref(),
                sessions: &sessions,
                conversation_key: &conversation_key,
                grant: &grant,
                steps: &steps,
                imaged_window,
                journals,
                new_journal: &new_journal,
                menu_journals: Vec::new(),
                menus: RunMenus::new(source.clone()),
                held: &held,
                cancel: &cancel,
                gate: &gate,
                work: &work,
                expand_menus,
                later,
                parts: Some(parts),
                cell: None,
                decided: None,
                change: None,
                never_read: false,
                press_replies: steps.iter().map(|_| None).collect(),
                observed: steps.iter().map(|_| None).collect(),
                person_input_in_settle: false,
                person_input_in_front: false,
            };
            let run = catch_unwind(AssertUnwindSafe(|| {
                run_fronting_press(
                    &mut host,
                    &mut estimator,
                    PressPlan {
                        target_pid: grant.pid,
                        steps: steps.len(),
                        settle_bound_ms: u64::try_from(settle.as_millis()).unwrap_or(u64::MAX),
                        maximum_seize_detection_latency_ms: FRONT_SEIZE_LATENCY_MS,
                    },
                )
            }));
            drop(estimator);
            let mut report = match run {
                Ok(report) => report,
                Err(panic) => {
                    let _ = catch_unwind(AssertUnwindSafe(|| host.close_menus()));
                    // This accessibility action doesn't post a key or
                    // button down. The owner can still decide the restore.
                    if let Some(cell) = &host.cell {
                        if catch_unwind(AssertUnwindSafe(|| decide_with_restore_budget(cell)))
                            .is_err()
                        {
                            let _ = catch_unwind(AssertUnwindSafe(|| cell.forgo()));
                        }
                    }
                    resume_unwind(panic);
                }
            };
            let FrontedPressHost {
                session,
                mut journals,
                mut menu_journals,
                decided,
                cell,
                change,
                never_read,
                press_replies,
                mut observed,
                person_input_in_front,
                ..
            } = host;
            // It watches the person's input, which is theirs again.
            drop(session);
            let returned = decided.is_some_and(|decided| {
                decided.front_requested && decided.restore == RestoreStatus::Restored
            });
            if let Some(last) = report
                .steps_pressed
                .checked_sub(1)
                .filter(|_| returned && !person_input_in_front)
            {
                let open_wait = match &mut observed[last] {
                    Some(settled) => settled.open_wait.take(),
                    // An application that answers slowly, so that no whole
                    // read fitted into the time in front.
                    None => super::menu_settle::OpenWait::new(
                        &sessions,
                        &conversation_key,
                        &grant,
                        &steps[last].element_id,
                    ),
                };
                if let Some(open_wait) = open_wait {
                    // Leave time to write this call's journal rows afterwards.
                    let call_ends =
                        work.dispatch_deadline() - Duration::from_millis(crate::budgets::STORE_MS);
                    let settled = super::menu_settle::go_on_after_return(
                        source.as_ref(),
                        &sessions,
                        &conversation_key,
                        &grant,
                        call_ends,
                        expand_menus,
                        &|| cancel.is_cancelled() || work.must_end(),
                        PressedElement {
                            element_id: &steps[last].element_id,
                            handle: &steps[last].handle,
                        },
                        open_wait,
                        &mut journals[last].effects,
                    );
                    if settled.is_some() {
                        observed[last] = settled;
                    }
                }
            }
            if never_read
                && report.stop
                    == Some(PressRunStop::NotFronted(
                        FrontingStop::PersonCheckUnreadable,
                    ))
            {
                report.stop = Some(PressRunStop::NotFronted(FrontingStop::TargetNotRead));
            }
            let mut fronting = match decided {
                Some(decided) if decided.front_requested => Fronting {
                    fronted: cell.as_ref().is_some_and(|cell| cell.was_front_confirmed()),
                    ..Fronting::temporary(
                        mode,
                        Purpose::NeedsFront,
                        decided.restore,
                        decided.person_input_during_fronting,
                    )
                },
                Some(_) => Fronting::stopped(
                    mode,
                    Purpose::NeedsFront,
                    FrontingStop::CleanupTookObligation,
                ),
                None => Fronting {
                    purpose: Purpose::NeedsFront,
                    ..Fronting::untouched(mode)
                },
            };
            if let Some(PressRunStop::Interrupted(stop) | PressRunStop::NotFronted(stop)) =
                report.stop
            {
                if !fronting.fronted {
                    fronting = Fronting::stopped(mode, Purpose::NeedsFront, stop);
                } else {
                    fronting.not_fronted_reason = Some(not_fronted_reason(stop));
                }
            }
            // Every step up to the one the run stopped at was attempted; each
            // gets its own reply, the batch's steps in order.
            let attempted = report.stopped_at.map_or(steps.len(), |step| step + 1);
            let default_view = super::super::StateView::default();
            let mut replies = Vec::with_capacity(attempted);
            let mut line = None;
            for (step, pressed) in press_replies.into_iter().enumerate().take(attempted) {
                let step_view = if step == 0 { &view } else { &default_view };
                let stop = report.stop.filter(|_| report.stopped_at == Some(step));
                let reply = match stop {
                    None | Some(PressRunStop::PressFailed) => {
                        let mut reply = pressed.unwrap_or_else(|| audit_unavailable_reply(false));
                        if reply["outcome"] == "completed" {
                            let diff_line = add_diff_view(
                                &mut reply,
                                observed[step].take().as_ref(),
                                step_view,
                            );
                            if step == 0 {
                                line = Some(
                                    journals[step]
                                        .toggle
                                        .as_ref()
                                        .map_or(diff_line, |toggle| toggle.result),
                                );
                            }
                        }
                        reply
                    }
                    Some(PressRunStop::StepNeedsWait) => step_needs_wait_reply(),
                    Some(PressRunStop::ElementDisabled) => refuse_disabled(
                        source.as_ref(),
                        &mut journals[step],
                        &steps[step].element_id,
                        &steps[step].handle,
                    ),
                    Some(
                        PressRunStop::NotFronted(FrontingStop::PersonChangedTarget)
                        | PressRunStop::Interrupted(FrontingStop::PersonChangedTarget),
                    ) if change.is_some() => {
                        state_changed_by_person_reply(&app_name, change.expect("checked above"))
                    }
                    Some(PressRunStop::NotFronted(stop) | PressRunStop::Interrupted(stop))
                        if stop_ends_call(stop) =>
                    {
                        cancelled_before_dispatch_reply()
                    }
                    // In front or not, nothing was pressed at this step, and
                    // the reply says why the front was not used.
                    Some(PressRunStop::NotFronted(_) | PressRunStop::Interrupted(_)) => {
                        not_fronted_reply(fronting)
                    }
                };
                replies.push(reply);
            }
            // The rows are written now that the restore decision is made, so
            // each records how the front ended.
            let mut journaled = true;
            for journal in menu_journals.iter_mut().chain(&mut journals) {
                journal.set_fronting(fronting.record());
                journaled &= journal.finish().is_ok();
            }
            if !journaled {
                if let Some(last) = replies.last_mut() {
                    // The count holds only presses that completed, so it misses
                    // one that closed its own window before the application
                    // answered.
                    let sent = report.steps_pressed > 0 || press_may_have_landed(last);
                    *last = audit_unavailable_reply(sent);
                }
                if attempted == 1 {
                    line = None;
                }
            }
            let mut restore_failed = json!({});
            if let Some(decided) = decided {
                disclose_failed_press_restore(
                    &mut restore_failed,
                    decided.restore,
                    &grant,
                    &app_name,
                );
            }
            let mut replies = replies.into_iter();
            let effects = journals
                .into_iter()
                .flat_map(|journal| journal.effects.lines)
                .collect();
            PressDone {
                reply: replies
                    .next()
                    .unwrap_or_else(|| audit_unavailable_reply(false)),
                later: replies.collect(),
                effects,
                line,
                ending: Some(FrontedEnding {
                    fronting,
                    bound_exceeded: report.fronting_bound_exceeded,
                    restore_failed: restore_failed
                        .as_object()
                        .filter(|fields| !fields.is_empty())
                        .cloned(),
                }),
            }
        })
        .await
        .unwrap_or_else(|_| PressDone::alone(audit_unavailable_reply(true)))
    }
}
