//! Single terminal ownership and bounded cleanup for route requests.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use cerebellum_core::call::{Call, CURRENT_CALL};
pub use cerebellum_core::call::{CallStep, HeldState, MutationDenied, ReleaseJob, TerminalCause};
use cerebellum_core::dispatch_witness::DispatchWitness;
use serde_json::{json, Value};
use subc_protocol::{Frame, FrameType};
use tokio::sync::mpsc;

use crate::egress::{request_id, terminal_frame};
use crate::{
    budgets, call_context, control_flags, flat_tools, send, settle_call_record, wall_clock_ms,
    ModuleError, PendingSettlement, Planes, RequestCancellationGuard,
};

use crate::computer_capability::app_launch as windows_launch;
use crate::computer_capability::restore::{
    finish_restore, Delivery, LateWatchObserver, RestoreCell, OWNER_GONE_AFTER_MS,
};
use computer_stop::{computer_stop_capability, finish_computer_stop_reply};
use desktop_restore::TakenRestore;

mod computer_stop;
#[cfg(test)]
mod computer_stop_tests;
mod desktop_call;
pub(crate) mod desktop_launch;
mod desktop_restore;
#[cfg(test)]
mod permission_tests;
#[cfg(test)]
mod windows_launch_wire_tests;

/// Tracks whether ordinary external mutations may start. Once a terminal
/// decision stops dispatch, only held-input release may proceed.
#[derive(Default)]
pub struct DispatchGate(
    std::sync::atomic::AtomicU8,
    std::sync::Mutex<Option<Arc<crate::grant_enforcement::CallGrants>>>,
    std::sync::Mutex<consent_execution::Cards>,
);

const MUTATION_BEGUN: u8 = 1;
const DISPATCH_STOPPED: u8 = 2;
const BLOCK_MUTATION_BEGUN: u8 = 4;

/// A checked attempt belongs to one arbiter and may take the mark only once.
/// The caller can discard it if a blocking check outlasts its cleanup cutoff.
#[cfg(any(mail_command_worker, test, module_fixtures, organizer_changes_reviewed))]
struct CheckedMutation(Arc<TerminalArbiter>, Result<(), MutationDenied>);

#[cfg(any(mail_command_worker, test, module_fixtures, organizer_changes_reviewed))]
impl crate::ability::call::CheckedMutation for CheckedMutation {
    fn begin(self: Box<Self>, cutoff: tokio::time::Instant) -> Result<(), MutationDenied> {
        if tokio::time::Instant::now() >= cutoff {
            return Err(MutationDenied::Stopped);
        }
        self.0.gate.observe_mutation_checks(self.1)?;
        self.0
            .gate
            .mark_mutation(|| tokio::time::Instant::now() < cutoff)
    }
}

impl DispatchGate {
    pub(crate) fn bind_grants(&self, grants: Arc<crate::grant_enforcement::CallGrants>) {
        *self.1.lock().unwrap() = Some(grants);
    }

    pub fn begin_mutation(&self) -> bool {
        self.begin_mutation_checked().is_ok()
    }

    pub(crate) fn begin_mutation_checked(&self) -> Result<(), MutationDenied> {
        self.observe_mutation_checks(self.check_mutation(None))?;
        self.mark_mutation(|| true)
    }

    fn check_mutation(&self, cutoff: Option<tokio::time::Instant>) -> Result<(), MutationDenied> {
        let grants = self.1.lock().unwrap().clone();
        if let Some(grants) = grants {
            if !grants.ordinary_grants_live() {
                return Err(MutationDenied::OrdinaryGrant);
            }
            if !grants.invocation_live() {
                return Err(MutationDenied::Invocation);
            }
        }
        let check_cards = |cards: &consent_execution::Cards| {
            for (desk, id) in cards {
                if cutoff.is_some_and(|end| tokio::time::Instant::now() >= end) {
                    return Err(MutationDenied::Stopped);
                }
                if desk.begin_execution(id).is_err() {
                    return Err(MutationDenied::Desk);
                }
            }
            Ok(())
        };
        if cutoff.is_some() {
            // A timed attempt can abandon a stalled desk write. It must not
            // leave the terminal waiting for the timed attempt's card lock.
            let cards = self.2.lock().unwrap().clone();
            check_cards(&cards)
        } else {
            check_cards(&self.2.lock().unwrap())
        }
    }

    fn observe_mutation_checks(
        &self,
        result: Result<(), MutationDenied>,
    ) -> Result<(), MutationDenied> {
        if matches!(
            result,
            Err(MutationDenied::OrdinaryGrant | MutationDenied::Desk)
        ) {
            self.stop();
        }
        result
    }

    fn mark_mutation(&self, still_in_time: impl Fn() -> bool) -> Result<(), MutationDenied> {
        use std::sync::atomic::Ordering::SeqCst;
        let mut bits = self.0.load(SeqCst);
        loop {
            if bits & DISPATCH_STOPPED != 0 || !still_in_time() {
                return Err(MutationDenied::Stopped);
            }
            match self.0.compare_exchange(
                bits,
                bits | MUTATION_BEGUN | BLOCK_MUTATION_BEGUN,
                SeqCst,
                SeqCst,
            ) {
                Ok(_) => return Ok(()),
                Err(current) => bits = current,
            }
        }
    }

    #[cfg(any(
        mail_command_worker,
        all(any(test, module_fixtures), any_app_commands_reviewed)
    ))]
    pub(crate) fn ordinary_grants_live(&self) -> bool {
        let grants = self.1.lock().unwrap().clone();
        grants.is_none_or(|grants| grants.ordinary_grants_live())
    }

    pub fn stopped(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst) & DISPATCH_STOPPED != 0
    }

    fn stop(&self) -> bool {
        self.0
            .fetch_or(DISPATCH_STOPPED, std::sync::atomic::Ordering::SeqCst)
            & MUTATION_BEGUN
            != 0
    }
}

#[derive(Default)]
enum OwnBrowserStartup {
    #[default]
    NotStarted,
    Pending,
    Ready,
    Refused(Value),
}

impl OwnBrowserStartup {
    fn annotate_deadline(&self, body: &mut Value) {
        match self {
            Self::NotStarted => {}
            Self::Pending => {
                body["remedy"] = json!("The browser didn't finish starting before the time limit. It may still start. Navigation was not sent. Call status, then navigate again.");
            }
            Self::Ready => {
                body["remedy"] = json!("The browser started, but navigation was not sent before the time limit. Navigate again.");
            }
            Self::Refused(refusal) => *body = refusal.clone(),
        }
    }
}

pub(crate) struct TerminalState {
    pub(crate) chosen: Option<Frame>,
    stored: Option<stored::Relay>,
    silent: Option<SilentDecision>,
    agent_data_outcome: bool,
    pub(crate) cause: Option<TerminalCause>,
    pub(crate) possibly_dispatched: bool,
    own_browser_startup: OwnBrowserStartup,
    pub(crate) open_app_launch: Option<Arc<cerebellum_computer::app_state::LaunchLatch>>,
    browser_release: Option<Arc<crate::user_browser_bridge::DispatchFence>>,
    opened_tab: Option<Arc<crate::user_browser::opened_tab::OpenedTab>>,
    pub(crate) windows_launch: windows_launch::WindowsLaunch,
    pub(crate) creation_cleanup: windows_launch::CreationCleanup,
    pub(crate) daemon_creation: bool,
    pub(crate) launch_generation: u64,
    #[cfg(ability_package_host_reviewed)]
    ability_blocks: Option<ability_blocks::Blocks>,
    pub(crate) reply_finalized: bool,
    pub(crate) step: CallStep,
    pub(crate) release: Option<ReleaseJob>,
    /// Reported by this call's background typing or key worker; see
    /// [`TerminalArbiter::report_stopped_typing`].
    pub(crate) stopped_typing: Option<u64>,
    /// A temporary front's restore obligation. Kept apart from `release`, so
    /// a chord holding Command owes both; `held_state` is derived from
    /// `release` alone.
    pub(crate) restore: Option<Arc<RestoreCell>>,
    #[cfg(target_os = "macos")]
    pub(crate) background_front:
        Option<crate::computer_capability::call::BackgroundFrontDisclosure>,
    pub(crate) settlement: Option<PendingSettlement>,
    pub(crate) reply_projection_notes: Option<crate::tool_result::ProjectionNotes>,
    #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
    pub(crate) picture_text_receipt:
        Option<crate::computer_capability::picture_slot::PictureTextReceiptCell>,
    /// Run once, under this state's lock, at the moment the terminal is
    /// chosen, then dropped. They hold this lock while they run, so each must
    /// be constant-time and non-blocking: no I/O, no await, and no lock but
    /// the one small cell it closes (a posting interval in the own-input
    /// ledger).
    on_terminal: Vec<TerminalHook>,
    /// Told, when the terminal is chosen, whether a stop chose it.
    reply_watchers: Vec<tokio::sync::oneshot::Sender<bool>>,
    #[cfg(any(mail_command_worker, all(any(test, module_fixtures), mail_reviewed)))]
    mail_draft_possible: bool,
}

impl TerminalState {
    fn decided(&self) -> bool {
        self.chosen.is_some() || self.silent.is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SilentDecision {
    AgentDataOutcomeUnknown,
}

enum TerminalChoice {
    Reply(Frame),
    Stop(TerminalCause),
    Silent(SilentDecision),
}

use crate::agent_data::write_context::AgentDataWrite;

type TerminalHook = Box<dyn FnOnce() + Send>;
#[cfg(ability_package_host_reviewed)]
mod ability_blocks;
pub(crate) mod ability_call;
mod consent_execution;
mod stored;
#[cfg(all(test, ability_package_host_reviewed))]
pub(crate) use consent_execution_tests::approved_app_cards;
/// One decision shared by the route task and its workers. A worker retains this
/// handle when detached, but cannot change a terminal that has already won.
pub struct TerminalArbiter {
    pub gate: DispatchGate,
    pub(crate) witness: cerebellum_core::dispatch_witness::DispatchWitness,
    pub(crate) witness_committed: std::sync::atomic::AtomicBool,
    pub(crate) gate_dispatched: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) state: std::sync::Mutex<TerminalState>,
    pub(crate) request: Frame,
    delivery: Option<crate::egress::DeliveryId>,
    stored_proxy: std::sync::OnceLock<mpsc::WeakSender<Frame>>,
    changed: tokio::sync::Notify,
    #[cfg(ability_package_host_reviewed)]
    packaged_invocation: std::sync::atomic::AtomicBool,
    consent_desk: std::sync::Mutex<Option<Arc<crate::cingulate_client::desk::ConsentDesk>>>,
    /// The agent whose cursor badge this call drew, if it drew one. Only
    /// computer calls draw badges, so a cancel that finds one here cancelled a
    /// computer call and can hide that agent's badge.
    cursor_agent: std::sync::Mutex<Option<String>>,
    pub(crate) late_watch_observer: std::sync::Mutex<Option<LateWatchObserver>>,
    pub(crate) fronting_domain: std::sync::atomic::AtomicUsize,
    pub(crate) route_namespace: std::sync::atomic::AtomicUsize,
    #[cfg(target_os = "macos")]
    replied_to_caller: Arc<std::sync::atomic::AtomicBool>,
    host_command: std::sync::atomic::AtomicBool,
    admitted_mail_command: std::sync::Mutex<Option<stored::AdmittedCommand>>,
    /// Whether this call's Mail card saved a rule, which its reply must say.
    #[cfg(any(
        mail_command_worker,
        all(any(test, module_fixtures), any_app_commands_reviewed)
    ))]
    pub(crate) rule_save: crate::mail_rule_save::RuleSave,
    #[cfg(test)]
    pub(crate) picture_text_boundary_bytes_for_test: std::sync::OnceLock<usize>,
}

tokio::task_local! {
    pub static CALL_TERMINAL: Arc<TerminalArbiter>;
}

macro_rules! call_scope {
    ($method:ident, $terminal:ident, $work:expr) => {
        call_scope!(@nest $method, $terminal, $work;
            CALL_TERMINAL,
            CURRENT_CALL,
            crate::computer_capability::call::DESKTOP_CALL,
            crate::user_browser::call::CHROME_CALL,
            crate::ability::call::ABILITY_CALL,
            crate::grant_enforcement::PERMISSION_CALL)
    };
    (@nest $method:ident, $terminal:ident, $work:expr; $last:path) => {
        $last.$method($terminal, $work)
    };
    (@nest scope, $terminal:ident, $work:expr; $first:path, $($rest:path),+) => {
        $first.scope($terminal.clone(), call_scope!(@nest scope, $terminal, $work; $($rest),+))
    };
    (@nest sync_scope, $terminal:ident, $work:expr; $first:path, $($rest:path),+) => {
        $first.sync_scope($terminal.clone(), || call_scope!(@nest sync_scope, $terminal, $work; $($rest),+))
    };
}

pub(crate) fn scope_call<T>(
    terminal: Arc<TerminalArbiter>,
    future: impl std::future::Future<Output = T>,
) -> impl std::future::Future<Output = T> {
    Box::pin(call_scope!(scope, terminal, future))
}

pub(crate) fn scope_call_sync<T>(terminal: Arc<TerminalArbiter>, work: impl FnOnce() -> T) -> T {
    call_scope!(sync_scope, terminal, work)
}

impl Call for TerminalArbiter {
    fn begin_mutation(&self) -> Result<(), MutationDenied> {
        self.gate.begin_mutation_checked()
    }

    fn stopped(&self) -> bool {
        self.gate.stopped()
    }

    fn stop(&self, cause: TerminalCause) -> bool {
        TerminalArbiter::stop(self, cause)
    }

    fn set_step(&self, step: CallStep) {
        TerminalArbiter::set_step(self, step);
    }

    fn set_release(&self, release: ReleaseJob) {
        self.set_release_with(|| release);
    }

    fn publish_or_close(&self, close: Box<dyn FnOnce() + Send>) -> bool {
        TerminalArbiter::publish_or_close(self, close)
    }

    fn witness(&self) -> &DispatchWitness {
        &self.witness
    }
}

impl crate::grant_enforcement::PermissionCall for TerminalArbiter {
    fn bind_grants(&self, grants: Arc<crate::grant_enforcement::CallGrants>) {
        self.gate.bind_grants(grants);
    }

    fn track_grant_consent(&self, id: &str) {
        TerminalArbiter::track_grant_consent(self, id);
    }

    fn track_consent(&self, desk: Arc<crate::cingulate_client::desk::ConsentDesk>, id: &str) {
        TerminalArbiter::track_consent(self, desk, id);
    }

    fn consent_call_held(&self) -> bool {
        TerminalArbiter::consent_call_held(self)
    }
}

impl crate::user_browser::call::ChromeCall for TerminalArbiter {
    fn track_browser_release(&self, handoff: Arc<crate::user_browser_bridge::DispatchFence>) {
        let mut state = self.state.lock().unwrap();
        if state.decided() || self.gate.stopped() {
            handoff.abandon();
        }
        state.browser_release = Some(handoff);
    }

    fn track_opened_tab(&self, opened: Arc<crate::user_browser::opened_tab::OpenedTab>) {
        self.state.lock().unwrap().opened_tab = Some(opened);
    }

    fn track_consent(&self, desk: Arc<crate::cingulate_client::desk::ConsentDesk>, ask_id: &str) {
        TerminalArbiter::track_consent(self, desk, ask_id);
    }
}

impl TerminalArbiter {
    pub(crate) fn with_delivery(mut self, delivery: Option<crate::egress::DeliveryId>) -> Self {
        self.delivery = delivery;
        self
    }

    pub(crate) fn delivery(&self) -> Option<crate::egress::DeliveryId> {
        self.delivery
    }

    pub(crate) fn new(request: Frame) -> Self {
        Self {
            gate: DispatchGate::default(),
            witness: cerebellum_core::dispatch_witness::DispatchWitness::armed(),
            witness_committed: std::sync::atomic::AtomicBool::new(false),
            gate_dispatched: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            state: std::sync::Mutex::new(TerminalState {
                chosen: None,
                stored: None,
                silent: None,
                agent_data_outcome: false,
                cause: None,
                possibly_dispatched: false,
                own_browser_startup: OwnBrowserStartup::NotStarted,
                open_app_launch: None,
                browser_release: None,
                opened_tab: None,
                windows_launch: windows_launch::WindowsLaunch::OtherCall,
                creation_cleanup: windows_launch::CreationCleanup::NotStarted,
                daemon_creation: false,
                launch_generation: 0,
                #[cfg(ability_package_host_reviewed)]
                ability_blocks: None,
                reply_finalized: false,
                step: CallStep::Admission,
                release: None,
                stopped_typing: None,
                #[cfg(target_os = "macos")]
                background_front: None,
                reply_projection_notes: None,
                restore: None,
                settlement: None,
                #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
                picture_text_receipt: None,
                on_terminal: Vec::new(),
                reply_watchers: Vec::new(),
                #[cfg(any(mail_command_worker, all(any(test, module_fixtures), mail_reviewed)))]
                mail_draft_possible: false,
            }),
            request,
            delivery: None,
            stored_proxy: Default::default(),
            changed: tokio::sync::Notify::new(),
            #[cfg(ability_package_host_reviewed)]
            packaged_invocation: std::sync::atomic::AtomicBool::new(false),
            consent_desk: std::sync::Mutex::new(None),
            cursor_agent: std::sync::Mutex::new(None),
            late_watch_observer: std::sync::Mutex::new(None),
            fronting_domain: std::sync::atomic::AtomicUsize::new(0),
            route_namespace: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(target_os = "macos")]
            replied_to_caller: Arc::default(),
            host_command: std::sync::atomic::AtomicBool::new(false),
            admitted_mail_command: Default::default(),
            #[cfg(any(mail_command_worker, all(any(test, module_fixtures), mail_reviewed)))]
            rule_save: Default::default(),
            #[cfg(test)]
            picture_text_boundary_bytes_for_test: std::sync::OnceLock::new(),
        }
    }

    pub fn current() -> Option<Arc<Self>> {
        CALL_TERMINAL.try_with(Arc::clone).ok()
    }

    pub(crate) fn has_chosen(&self) -> bool {
        self.state.lock().unwrap().chosen.is_some()
    }

    pub(crate) fn note_host_command(&self) {
        self.host_command.store(true, Ordering::Release);
    }

    #[cfg(any(mail_command_worker, test, module_fixtures, organizer_changes_reviewed))]
    pub(crate) fn stop_cause(&self) -> Option<TerminalCause> {
        self.state.lock().unwrap().cause
    }

    #[cfg(any(
        mail_command_worker,
        all(any(test, module_fixtures), any_app_commands_reviewed)
    ))]
    pub(crate) fn request_identity(&self) -> (u16, u32, u64) {
        request_id(&self.request)
    }

    #[cfg(any(mail_command_worker, test, module_fixtures, organizer_changes_reviewed))]
    fn check_mutation(self: Arc<Self>, cutoff: tokio::time::Instant) -> CheckedMutation {
        let result = self.gate.check_mutation(Some(cutoff));
        CheckedMutation(self, result)
    }

    #[cfg(any(test, module_fixtures))]
    pub(crate) fn registered_restore_for_test(&self) -> Option<Arc<RestoreCell>> {
        self.state.lock().unwrap().restore.clone()
    }

    pub(crate) fn begin_own_browser_startup(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.chosen.is_some() {
            return false;
        }
        state.own_browser_startup = OwnBrowserStartup::Pending;
        true
    }

    pub(crate) fn finish_own_browser_startup(&self, reply: Option<&Value>) {
        let mut state = self.state.lock().unwrap();
        state.own_browser_startup = match reply {
            Some(reply) if reply["outcome"] == "launched" => OwnBrowserStartup::Ready,
            Some(reply) => OwnBrowserStartup::Refused(reply.clone()),
            None => OwnBrowserStartup::NotStarted,
        };
    }

    #[cfg(ability_package_host_reviewed)]
    pub(crate) fn register_packaged_invocation(&self) {
        self.packaged_invocation
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub(crate) fn packaged_invocation(&self) -> bool {
        #[cfg(ability_package_host_reviewed)]
        return self
            .packaged_invocation
            .load(std::sync::atomic::Ordering::Acquire);
        #[cfg(not(ability_package_host_reviewed))]
        false
    }

    /// Give a direct plane fixture the restore owner supplied by production
    /// route arbitration. Pending activation cleanup keeps that owner after
    /// the fixture's reply, just as it does after a route reply.
    #[doc(hidden)]
    #[cfg(any(test, module_fixtures))]
    pub async fn scope_for_test<T>(
        request: Frame,
        future: impl std::future::Future<Output = T>,
    ) -> T {
        let terminal = Arc::new(Self::new(request));
        let result = scope_call(Arc::clone(&terminal), future).await;
        terminal.start_late_fronting(None);
        result
    }

    /// The route this call arrived on, as `(channel, epoch)`.
    pub(crate) fn route(&self) -> (u16, u32) {
        (self.request.header.channel, self.request.header.epoch)
    }

    pub(crate) fn note_cursor_agent(&self, agent: &str) {
        *self
            .cursor_agent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(agent.to_owned());
    }

    pub(crate) fn cursor_agent(&self) -> Option<String> {
        self.cursor_agent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Accounting guards can outlive a reply during worker cleanup, but may
    /// no longer authorize a new consent route or card once it is finalized.
    pub(crate) fn consent_call_held(&self) -> bool {
        !self.state.lock().unwrap().reply_finalized
    }

    #[cfg(test)]
    pub(crate) fn finalize_reply_for_test(&self) {
        self.state.lock().unwrap().reply_finalized = true;
    }

    #[cfg(any(test, module_fixtures))]
    pub(crate) fn chosen_body_for_test(&self) -> Option<Value> {
        self.state
            .lock()
            .unwrap()
            .chosen
            .as_ref()
            .map(|frame| serde_json::from_slice(&frame.body).unwrap())
    }

    pub fn set_step(&self, step: CallStep) {
        let mut state = self.state.lock().unwrap();
        if state.chosen.is_none() {
            state.step = step;
        }
    }

    /// Register only when a key or mouse-button press may still be held. The
    /// caller must move the release capacity permit into this job so a timeout
    /// cannot return that capacity while backend release work is still running.
    pub fn set_release(
        &self,
        release: impl std::future::Future<Output = HeldState> + Send + 'static,
    ) {
        self.set_release_with(|| Box::pin(release));
    }

    fn set_release_with(&self, release: impl FnOnce() -> ReleaseJob) {
        let mut state = self.state.lock().unwrap();
        if state.chosen.is_none() {
            state.release = Some(release());
        }
    }

    /// Authorize one checkpoint write against the same decision that stops the route.
    /// The lock is released before returning; the caller performs I/O outside it.
    /// An intermediate write carries no reply and does not authorize the next write.
    /// An outcome-bearing write keeps stop protection through reply selection.
    #[must_use = "a denied authorization must not start a replacement"]
    pub(crate) fn authorize_agent_data_write(&self, kind: AgentDataWrite) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.decided() || state.agent_data_outcome {
            return false;
        }
        state.agent_data_outcome = matches!(kind, AgentDataWrite::OutcomeBearing);
        true
    }

    /// Release protection only when the replacement definitely did not happen,
    /// or recovery confirmed the prior image. This cannot reopen a terminal.
    pub(crate) fn release_agent_data_outcome(&self) {
        self.state.lock().unwrap().agent_data_outcome = false;
    }

    /// End an authorized outcome-bearing write without a frame if its result
    /// cannot safely be reported. An already selected terminal is unchanged.
    pub(crate) fn silence_agent_data_outcome(&self) -> bool {
        self.choose(TerminalChoice::Silent(
            SilentDecision::AgentDataOutcomeUnknown,
        ))
    }

    /// Publish an in-memory view only if terminal selection did not win.
    /// The callback must not perform I/O or call back into the arbiter.
    pub(crate) fn publish_agent_data_read(&self, publish: impl FnOnce()) -> bool {
        let state = self.state.lock().unwrap();
        if state.decided() {
            return false;
        }
        publish();
        true
    }

    fn choose(&self, choice: TerminalChoice) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.decided() {
            return false;
        }
        let choice = match choice {
            TerminalChoice::Stop(_) if state.agent_data_outcome => {
                TerminalChoice::Silent(SilentDecision::AgentDataOutcomeUnknown)
            }
            TerminalChoice::Silent(_) if !state.agent_data_outcome => return false,
            other => other,
        };
        if state.stored.as_ref().is_some_and(
            |relay| !matches!(&choice, TerminalChoice::Reply(frame) if relay.matches(frame)),
        ) {
            state.stored = None;
        }
        state.agent_data_outcome = false;
        let open_app_possible = state.stop_open_app_launch();
        let browser_release_possible = state
            .browser_release
            .as_ref()
            .map(|handoff| handoff.abandon());
        let dispatched = self.gate.stop();
        let committed = self.witness.committed();
        self.witness_committed
            .store(committed, std::sync::atomic::Ordering::SeqCst);
        self.gate_dispatched
            .store(dispatched, std::sync::atomic::Ordering::SeqCst);
        for hook in std::mem::take(&mut state.on_terminal) {
            hook();
        }
        let (result, cause) = match choice {
            TerminalChoice::Reply(reply) => (Some(reply), TerminalCause::Deadline),
            TerminalChoice::Stop(cause) => (None, cause),
            TerminalChoice::Silent(decision) => {
                state.silent = Some(decision);
                state.reply_watchers.clear();
                self.changed.notify_one();
                return true;
            }
        };
        state.cause = result.is_none().then_some(cause);
        for watcher in std::mem::take(&mut state.reply_watchers) {
            let _ = watcher.send(result.is_none());
        }
        let possible = dispatched || committed;
        // Keep the audit evidence above. A suspended Windows creation is an
        // audited act even though it has not yet run the application.
        #[cfg(any(windows, test))]
        let possible = state.windows_launch.may_have_resumed().unwrap_or(possible);
        // The journal commitment precedes native work. The latch distinguishes
        // it from an admitted launch request or one-way foreground write.
        let possible = open_app_possible.unwrap_or(possible);
        // A release audit commit precedes Attach; only the writer handoff can
        // make the tab return possible. Stopping also seals a pending handoff.
        let possible = browser_release_possible.unwrap_or(possible);
        #[cfg(ability_package_host_reviewed)]
        let possible = state
            .ability_blocks
            .as_ref()
            .map_or(possible, |blocks| blocks.may_have_acted(&state, &self.gate));
        let command = self.admitted_mail_command.lock().unwrap();
        if let Some(command) = command.as_ref() {
            command.freeze_reply_watch();
        }
        let possible = if command.is_some() {
            committed
        } else {
            possible
        };
        state.possibly_dispatched = possible;
        state.chosen = Some(result.unwrap_or_else(|| {
            #[cfg(any(windows, test))]
            let launch_refusal = (!possible
                && !self.packaged_invocation()
                && matches!(cause, TerminalCause::Cancelled))
            .then(|| state.windows_launch.refusal_reply())
            .flatten();
            #[cfg(not(any(windows, test)))]
            let launch_refusal: Option<Value> = None;
            #[cfg(ability_package_host_reviewed)]
            let mail_deadline = state
                .ability_blocks
                .as_ref()
                .filter(|_| matches!(cause, TerminalCause::Deadline))
                .and_then(|blocks| blocks.mail_deadline(possible));
            #[cfg(not(ability_package_host_reviewed))]
            let mail_deadline: Option<Value> = None;
            let mut body = if let Some(refusal) = mail_deadline.or(launch_refusal) {
                refusal
            } else if possible {
                // Consent can be the last checkpoint even after its approval
                // starts a mutation. The gate/witness is stronger evidence:
                // never describe a possibly dispatched action as still queued
                // or waiting for permission.
                let mut reply = state.unknown_stop_dispatch_reply(cause);
                if command.is_some() {
                    reply["result"] = json!({"status": "uncertain"});
                }
                if self.is_user_browser() {
                    reply["remedy"] = json!(crate::browser::shared_reply::UNKNOWN_DISPATCH_REMEDY);
                }
                if browser_release_possible == Some(true) {
                    reply["remedy"] = json!(crate::user_browser::RELEASE_TAB_STATUS_REMEDY);
                }
                reply
            } else if let Some(command) = command.as_ref() {
                let code = if matches!(cause, TerminalCause::Deadline) {
                    crate::ability_grants::GuardRefusal::Deadline.code()
                } else {
                    cause.name()
                };
                let mut reply = json!({"outcome":code});
                command.note_possible_draft(&state, &mut reply);
                reply
            } else if matches!(cause, TerminalCause::Deadline) {
                json!({"outcome":"action_deadline_exceeded",
                    "detail":{"dispatched":false,"step":state.step.name()}})
            } else if self.is_open_app() {
                json!({"outcome":cause.name(), "detail":{"dispatched":false}})
            } else {
                let request: Value =
                    serde_json::from_slice(&self.request.body).unwrap_or(Value::Null);
                if let Some(capability) =
                    matches!(cause, TerminalCause::Cancelled | TerminalCause::Draining)
                        .then(|| computer_stop_capability(&request))
                        .flatten()
                {
                    crate::computer_capability::stop_before_dispatch(capability, cause.name())
                } else if request["name"].as_str().is_some_and(|name| {
                    name == flat_tools::BROWSER_USE || name.starts_with("browser.")
                }) {
                    json!({"outcome":cause.name(), "context":null})
                } else if request["name"].as_str().is_some_and(|name| {
                    name == flat_tools::COMPUTER_USE || name.starts_with("computer.")
                }) {
                    json!({"outcome":cause.name(), "attempts":0})
                } else {
                    json!({"outcome":cause.name()})
                }
            };
            // A closed route has given its tabs back already.
            if let Some(opened) = state
                .opened_tab
                .as_ref()
                .filter(|_| matches!(cause, TerminalCause::Deadline | TerminalCause::Cancelled))
            {
                opened.name_in(&mut body);
            }
            Frame::build_with_version(
                self.request.header.ver,
                FrameType::Response,
                control_flags(),
                self.request.header.channel,
                self.request.header.epoch,
                self.request.header.corr,
                serde_json::to_vec(&body).expect("terminal body serializes"),
            )
            .expect("terminal frame fits")
        }));
        self.changed.notify_one();
        true
    }

    /// Register `close` to run under the terminal-state lock when the terminal
    /// is chosen. Returns true when registered. Returns false, running
    /// nothing, when the terminal was already chosen: the caller must then do
    /// the work of `close` itself. Either way it happens exactly once.
    ///
    /// A worker publishes a posting interval this way as soon as it opens one,
    /// so no interval stays open after its call's terminal, however long the
    /// worker itself stays blocked. `close` must be constant-time and
    /// non-blocking; see `TerminalState::on_terminal`.
    pub fn publish_or_close(&self, close: Box<dyn FnOnce() + Send>) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.decided() {
            return false;
        }
        state.on_terminal.push(close);
        true
    }

    pub fn stop(&self, cause: TerminalCause) -> bool {
        self.choose(TerminalChoice::Stop(cause))
    }

    pub(crate) fn arm_open_app(&self) -> Arc<cerebellum_computer::app_state::LaunchLatch> {
        let mut state = self.state.lock().unwrap();
        let latch = Arc::clone(state.open_app_launch.get_or_insert_with(Arc::default));
        if state.chosen.is_some() || self.gate.stopped() {
            latch.stop();
        }
        latch
    }

    fn complete(&self, frame: Frame) -> bool {
        self.choose(TerminalChoice::Reply(frame))
    }

    #[cfg(test)]
    pub(crate) fn complete_for_test(&self, frame: Frame) -> bool {
        self.complete(frame)
    }

    #[cfg(test)]
    pub(crate) fn preserve_stop_refusal_for_test(&self, reply: Frame) {
        self.preserve_stop_refusal(reply);
    }

    /// Whether a Cancel frame for this call has already chosen its reply.
    ///
    /// A Cancel picks the reply here, synchronously, before the call's own
    /// work can see that it was cancelled. For calls without daemon creation,
    /// a worker reply with the same stop outcome can replace that body (see
    /// `preserve_stop_refusal`). A call parked on a consent card that ends
    /// because of the Cancel checks this and sends no reply of its own, so
    /// the bytes on the wire cannot depend on whether its reply would have
    /// reached the route before cleanup ended.
    pub(crate) fn answered_by_cancel(&self) -> bool {
        matches!(
            self.state.lock().unwrap().cause,
            Some(TerminalCause::Cancelled)
        )
    }

    /// Resolves to whether a stop (Cancel, deadline, route close or drain)
    /// chose this call's reply, rather than a reply the call's own work sent;
    /// at once when the reply is already chosen. Errs when the call ends with
    /// no reply chosen at all.
    pub(crate) fn watch_reply(&self) -> tokio::sync::oneshot::Receiver<bool> {
        let (watcher, chosen) = tokio::sync::oneshot::channel();
        let mut state = self.state.lock().unwrap();
        if state.chosen.is_some() {
            let _ = watcher.send(state.cause.is_some());
        } else if state.silent.is_none() {
            state.reply_watchers.push(watcher);
        }
        chosen
    }

    fn preserve_stop_refusal(&self, reply: Frame) {
        // A Mail worker can report cleanup details only in its audit once an
        // outer stop wins. Its refusal must not replace the chosen wire body.
        if self.host_command.load(Ordering::Acquire) {
            return;
        }
        let mut state = self.state.lock().unwrap();
        if state.silent.is_some() || state.stop_refusal_fixed() {
            return;
        }
        let Some(cause) = state.cause else {
            return;
        };
        if matches!(cause, TerminalCause::Deadline) {
            return;
        }
        #[cfg(any(windows, test))]
        if !self.packaged_invocation()
            && matches!(cause, TerminalCause::Cancelled)
            && matches!(
                state.windows_launch,
                windows_launch::WindowsLaunch::ImageRefused
                    | windows_launch::WindowsLaunch::ResumeFailed
            )
        {
            return;
        }
        #[cfg(any(windows, test))]
        if state.creation_cleanup != windows_launch::CreationCleanup::NotStarted
            && reply.header.ty != FrameType::Response
        {
            // An in-flight creation can still require cleanup evidence in the
            // capability response, or be reported as indeterminate at egress.
            return;
        }
        if matches!(cause, TerminalCause::Cancelled)
            && reply.header.ty != FrameType::Response
            && self.is_open_app()
        {
            return;
        }
        // Keep the route error for a cancelled inventory call: the result
        // schema has no cancelled outcome for a cooperative worker to return.
        if matches!(cause, TerminalCause::Cancelled)
            && reply.header.ty == FrameType::Response
            && state
                .chosen
                .as_ref()
                .is_some_and(|frame| frame.header.ty == FrameType::Error)
            && serde_json::from_slice::<Value>(&self.request.body)
                .ok()
                .and_then(|request| computer_stop_capability(&request))
                .is_some_and(|row| {
                    row.capability() == crate::computer::capability::ComputerCapability::ListApps
                })
        {
            return;
        }
        let body: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
        let same_stop = match reply.header.ty {
            FrameType::Error => {
                body["code"] == cause.name()
                    || (matches!(cause, TerminalCause::RouteClosed) && body["code"] == "cancelled")
            }
            FrameType::Response => {
                body["outcome"] == cause.name()
                    || (body["outcome"] == "authorization_denied"
                        && (body["detail"]["decision"] == cause.name()
                            || (matches!(cause, TerminalCause::Draining)
                                && body["detail"]["decision"] == "draining")))
            }
            _ => false,
        };
        if same_stop {
            // The stop decision is final. During bounded cleanup, its existing
            // before-dispatch refusal may supply the legacy wire shape. Never
            // adopt success, or any result after dispatch may have begun.
            state.chosen = Some(reply);
        }
    }

    fn is_user_browser(&self) -> bool {
        serde_json::from_slice::<Value>(&self.request.body).is_ok_and(|request| {
            request["name"] == flat_tools::BROWSER_USE && request["arguments"]["browser"] == "user"
        })
    }

    fn is_open_app(&self) -> bool {
        serde_json::from_slice::<Value>(&self.request.body).is_ok_and(|request| {
            request["name"] == "computer.open_app"
                || (request["name"] == flat_tools::COMPUTER_USE
                    && request["arguments"]["action"] == "open_app")
        })
    }
}

impl TerminalState {
    fn launch_execution(&self) -> Option<crate::cingulate_client::wire::Execution> {
        #[cfg(any(windows, test))]
        {
            if self.windows_launch == windows_launch::WindowsLaunch::Preparing
                && self
                    .open_app_launch
                    .as_ref()
                    .is_some_and(|launch| launch.started())
            {
                return Some(crate::cingulate_client::wire::Execution::OutcomeUnknown);
            }
            self.windows_launch.execution()
        }
        #[cfg(not(any(windows, test)))]
        None
    }
}

pub(crate) fn unknown_dispatch_reply(
    cause: Option<TerminalCause>,
    step: CallStep,
    release: bool,
) -> Value {
    let step = match step {
        CallStep::Admission | CallStep::Queue | CallStep::Consent | CallStep::Preflight => {
            CallStep::Dispatch
        }
        step => step,
    };
    crate::computer_capability::stop_reply::unknown_dispatch_reply(
        cause.map(TerminalCause::name),
        step.name(),
        release,
    )
}

use cerebellum_core::thread_entry::discard_panic;

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_arbitrated_route(
    worker: impl std::future::Future<Output = Result<(), ModuleError>> + Send + 'static,
    mut outgoing: mpsc::Receiver<Frame>,
    writer: mpsc::Sender<Frame>,
    planes: Planes,
    cancellation: RequestCancellationGuard,
    guard: Arc<cerebellum_core::dispatch::InFlightGuard>,
    terminal: Arc<TerminalArbiter>,
    envelope_end: tokio::time::Instant,
    connection_end: tokio::time::Instant,
) {
    terminal.route_namespace.store(
        cancellation.registry.namespace(),
        std::sync::atomic::Ordering::Release,
    );
    *terminal.consent_desk.lock().unwrap() = Some(Arc::clone(&planes.consent));
    let execution = Arc::new(std::sync::Mutex::new(Some(Arc::clone(&guard))));
    let worker_execution = Arc::clone(&execution);
    // Supply in-flight accounting only while polling active route work. After
    // its terminal reply, the worker keeps its lane guards until it ends, but
    // the detached-worker counter replaces its in-flight request count.
    let mut worker = Some(Box::pin(worker));
    let guarded = std::future::poll_fn(move |cx| {
        let guard = worker_execution.lock().unwrap().clone();
        let polled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let worker = worker.as_mut().expect("route worker still active");
            match guard {
                Some(guard) => {
                    call_context::ROUTE_GUARD.sync_scope(guard, || worker.as_mut().poll(cx))
                }
                None => worker.as_mut().poll(cx),
            }
        }));
        match polled {
            Ok(result) => result,
            Err(payload) => {
                // Drop the worker's guards before terminal cleanup waits for
                // its restore. An unwind must not bypass that cleanup.
                if let Err(drop_panic) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(worker.take())))
                {
                    discard_panic(drop_panic);
                }
                discard_panic(payload);
                std::task::Poll::Ready(Err(ModuleError::Message("route worker unwound".into())))
            }
        }
    });
    let mut job = Box::pin(
        call_context::CALL_DEADLINE.scope(envelope_end, scope_call(Arc::clone(&terminal), guarded)),
    );
    let request = request_id(&terminal.request);
    let mut drain = planes.drain_signal.subscribe();
    let mut finished = false;
    // The sandbox stops at the admitted deadline. Give it time to settle
    // in-flight work and journal the refusal before falling back to our reply.
    #[cfg(ability_package_host_reviewed)]
    const PACKAGED_DEADLINE_FALLBACK: Duration =
        Duration::from_millis(crate::ability_runtime::INFLIGHT_GRACE.as_millis() as u64 + 500);
    #[cfg(ability_package_host_reviewed)]
    let mut stop_at = envelope_end;
    #[cfg(not(ability_package_host_reviewed))]
    let stop_at = envelope_end;
    let cancel_cause = || {
        if planes.routes.get(request.0, request.1).is_none() {
            TerminalCause::RouteClosed
        } else {
            TerminalCause::Cancelled
        }
    };
    loop {
        if terminal.state.lock().unwrap().decided() {
            break;
        }
        tokio::select! {
            biased;
            _ = cancellation.handle().cancelled(), if terminal.packaged_invocation() => {
                terminal.stop(cancel_cause());
            },
            out = outgoing.recv() => if let Some(out) = out {
                if terminal_frame(&out, request) {
                    if terminal.packaged_invocation() && cancellation.handle().is_cancelled() {
                        terminal.stop(cancel_cause());
                    }
                    terminal.accept_route_reply(out);
                } else {
                    if !matches!(tokio::time::timeout_at(envelope_end.min(connection_end), send(&writer, out)).await, Ok(Ok(()))) {
                        outgoing.close();
                        terminal.stop(TerminalCause::Deadline);
                    }
                }
            },
            result = &mut job => {
                finished = true;
                let _ = result;
                if terminal.packaged_invocation() && cancellation.handle().is_cancelled() {
                    terminal.stop(cancel_cause());
                }
                while let Ok(out) = outgoing.try_recv() {
                    if terminal_frame(&out, request) { terminal.accept_route_reply(out); }
                    else { let _ = tokio::time::timeout_at(connection_end, send(&writer, out)).await; }
                }
                // A worker can unwind after authorizing a replacement. Without
                // a selected reply or definitive failure, the outcome is unknown.
                terminal.silence_agent_data_outcome();
                break;
            },
            _ = terminal.changed.notified() => {},
            _ = tokio::time::sleep_until(stop_at) => {
                #[cfg(ability_package_host_reviewed)]
                if stop_at == envelope_end && terminal.packaged_invocation() {
                    stop_at = envelope_end + PACKAGED_DEADLINE_FALLBACK;
                    continue;
                }
                terminal.stop(TerminalCause::Deadline);
            },
            _ = cancellation.handle().cancelled() => {
                terminal.stop(cancel_cause());
            },
            _ = async { while !*drain.borrow_and_update() { if drain.changed().await.is_err() { break; } } } => {
                terminal.stop(TerminalCause::Draining);
            },
        }
    }
    #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
    let picture_text_receipt;
    let (chosen, mut disclosure, silent, release, mut restore, pending, projection_notes) = {
        let mut state = terminal.state.lock().unwrap();
        #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
        {
            picture_text_receipt = state.picture_text_receipt.take();
        }
        let (chosen, disclosure) = match state.stored.take() {
            Some(relay) => {
                debug_assert!(state
                    .chosen
                    .as_ref()
                    .is_some_and(|frame| relay.matches(frame)));
                (Some(relay.reply.frame), Some(relay.reply.check))
            }
            None => (state.chosen.clone(), None),
        };
        (
            chosen,
            disclosure,
            state.silent,
            state.release.take(),
            TakenRestore::take(&mut state, &terminal),
            state.settlement.take(),
            state.reply_projection_notes.take(),
        )
    };
    if let Some(SilentDecision::AgentDataOutcomeUnknown) = silent {
        outgoing.close();
        if let Some(delivery) = terminal.delivery() {
            planes.egress_deadlines.delivered(&[delivery]);
        }
    }
    if let Some(mut chosen) = chosen {
        let cooperative_end = (release.is_none() && restore.is_none() && !finished).then(|| {
            tokio::time::Instant::now() + Duration::from_millis(budgets::RELEASE_BUDGET_MS)
        });
        if let Some(cleanup_end) = cooperative_end {
            // When no held-input release or restore is needed, use their
            // RELEASE_BUDGET_MS allowance for cooperative cancellation
            // cleanup, so the call can end its consent wait before the caller
            // receives the refusal. A stuck worker is detached after the same
            // bounded window.
            let cleanup = async {
                loop {
                    tokio::select! {
                        biased;
                        _ = &mut job => { finished = true; break; },
                        Some(out) = outgoing.recv() => if terminal_frame(&out, request) {
                            terminal.preserve_stop_refusal(out);
                        } else { let _ = send(&writer, out).await; },
                    }
                }
            };
            let _ = tokio::time::timeout_at(cleanup_end, cleanup).await;
        }
        // A stop can select a Mail command's reply before the worker hands its
        // reply to the proxy. The stop still has the original call identity.
        let mail_command = terminal.admitted_mail_command.lock().unwrap().take();
        while let Ok(out) = outgoing.try_recv() {
            if terminal_frame(&out, request) {
                terminal.preserve_stop_refusal(out);
            } else {
                let _ = tokio::time::timeout_at(connection_end, send(&writer, out)).await;
            }
        }
        let (open_app_stop, computer_stop, host_route_closed) = {
            let mut state = terminal.state.lock().unwrap();
            #[cfg(any(windows, test))]
            desktop_launch::finalize_stop(
                &mut state,
                cooperative_end,
                terminal.packaged_invocation(),
            );
            state.reply_finalized = true;
            if let Some(reply) = state.chosen.as_ref().filter(|_| disclosure.is_none()) {
                chosen = reply.clone();
            }
            // The launch worker may have settled during cooperative cleanup. Only
            // describe launch separately if the call never committed navigation.
            if matches!(state.cause, Some(TerminalCause::Deadline))
                && !state.possibly_dispatched
                && !matches!(state.own_browser_startup, OwnBrowserStartup::NotStarted)
            {
                chosen = rebuild_body(chosen, |body| {
                    state.own_browser_startup.annotate_deadline(body);
                });
            }
            (
                state.cause.is_some() && terminal.is_open_app(),
                matches!(
                    state.cause,
                    Some(
                        TerminalCause::Cancelled
                            | TerminalCause::Deadline
                            | TerminalCause::Draining
                            | TerminalCause::RouteClosed
                    )
                ),
                terminal.host_command.load(Ordering::Acquire)
                    && matches!(state.cause, Some(TerminalCause::RouteClosed)),
            )
        };
        if open_app_stop {
            chosen = rebuild_body(chosen, |body| {
                if body["outcome"] == "cancelled" {
                    // The shared computer queue's legacy refusal counts
                    // attempts, which is not an open_app result field.
                    body.as_object_mut()
                        .expect("open_app result is an object")
                        .remove("attempts");
                    body["detail"]["dispatched"] = json!(false);
                }
            });
        }
        // Held-input release first, then the restore, within one shared
        // RELEASE_BUDGET_MS: restoring while a key may still be held would
        // deliver it to the previous application.
        let suffix_end =
            tokio::time::Instant::now() + Duration::from_millis(budgets::RELEASE_BUDGET_MS);
        let mut held = None;
        let mut stopped_typing = None;
        // A release still running when its window ends. With a restore
        // obligation, the owner still restores once it settles; the reply
        // only says the restore failed for now.
        let mut unsettled_release = None;
        if let Some(release) = release {
            let mut release_job = tokio::spawn(release);
            held = Some(
                match tokio::time::timeout_at(suffix_end, &mut release_job).await {
                    Ok(Ok(held)) => {
                        // The worker reports its count before it settles the
                        // release, so reading it here waits for nothing. A
                        // release that ran out of time leaves it unread.
                        stopped_typing = terminal.stopped_typing_remedy(held);
                        held
                    }
                    Ok(Err(_)) => HeldState::Unknown,
                    Err(_) => {
                        unsettled_release = Some(release_job);
                        HeldState::Unknown
                    }
                },
            );
        }
        if let (Some(restore), Some(_)) = (&restore, &unsettled_release) {
            restore.cell.reply_sent_before_release();
        }
        let decided = match &restore {
            Some(restore) => Some(finish_restore(Arc::clone(&restore.cell), suffix_end).await),
            None => None,
        };
        if let Some(release_job) = unsettled_release {
            detach_release(release_job, &planes);
        }
        let receipt = restore.as_mut().map(|restore| {
            let (receipt, flushed) = crate::egress::flush_receipt();
            restore.handoff(Some(Delivery::new(flushed)));
            receipt
        });
        // Consent learns what the action itself did, before a failed restore
        // replaces the outcome naming it.
        terminal.finish_consent(&chosen);
        #[cfg(target_os = "macos")]
        let background = terminal.state.lock().unwrap().background_front.take();
        #[cfg(not(target_os = "macos"))]
        let background: Option<fn(&mut Value)> = None;
        #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
        let picture_text_pending = picture_text_receipt
            .as_deref()
            .is_some_and(|cell| cell.get().is_some());
        #[cfg(not(any(test, feature = "desk-probe", macos_picture_text_reviewed)))]
        let picture_text_pending = false;
        let response = chosen.header.ty == FrameType::Response;
        if held.is_some() || (response && (decided.is_some() || background.is_some())) {
            chosen = crate::tool_result::rebuild_late_reply(
                chosen,
                projection_notes.as_ref(),
                picture_text_pending,
                |body| {
                    if let Some(held) = held {
                        if body["outcome"] == "dispatch_outcome_unknown" {
                            body["detail"]["held_state"] = json!(held.name());
                            if let Some(remedy) = stopped_typing {
                                body["remedy"] = json!(remedy);
                            }
                        }
                        crate::computer_capability::fronting::normalize_fronting_reply(body);
                    }
                    if response {
                        if let (Some(restore), Some(decided)) = (&restore, decided) {
                            restore.cell.disclose(body, decided);
                            crate::computer_capability::fronting::normalize_fronting_reply(body);
                        }
                        if let Some(disclose) = background {
                            // Use the last confirmation, without waiting for the
                            // watcher or a blocked accessibility call to return.
                            disclose(body);
                        }
                    }
                },
            );
        }
        let has_route_closed_outcome = |reply: &Frame| {
            serde_json::from_slice::<Value>(&reply.body)
                .ok()
                .is_some_and(|body| body["outcome"] == "route_closed")
        };
        // A literal route_closed reply is not sent, so a non-open_app stop
        // skips validation rather than turning a suppressed reply into an Error.
        let suppress_before_check = host_route_closed
            || (computer_stop && !open_app_stop && has_route_closed_outcome(&chosen));
        if (open_app_stop || computer_stop) && !suppress_before_check {
            chosen = finish_computer_stop_reply(&terminal.request, chosen, &planes);
        }
        if suppress_before_check || has_route_closed_outcome(&chosen) {
            // A closed Mail route cannot accept a result, even after dispatch.
            // Remove its pending delivery deadline so it cannot kill unrelated
            // routes. Queued browser calls that produced Error(cancelled) above
            // still send that frame and await the writer's flush acknowledgement.
            drop(receipt);
            if let Some(delivery) = terminal.delivery() {
                planes.egress_deadlines.delivered(&[delivery]);
            }
            if let Some(mut pending) = pending {
                if let Some(ticket) = pending.ticket.take() {
                    let calls = Arc::clone(&planes.calls);
                    settle_call_record(&planes, move || {
                        calls.settle_unknown(ticket, wall_clock_ms())
                    })
                    .await;
                }
            }
        } else {
            if disclosure.is_none() {
                if let Some(admission) = mail_command {
                    disclosure = terminal.stopped_mail_reply(
                        &planes,
                        &mut chosen,
                        admission,
                        envelope_end,
                        pending.as_ref(),
                    );
                }
            }
            #[cfg(test)]
            terminal
                .picture_text_boundary_bytes_for_test
                .set(chosen.body.len())
                .unwrap();
            #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
            let chosen = crate::tool_result::finish_arbitrated_response_with_picture_text(
                &planes,
                &terminal.request,
                chosen,
                picture_text_receipt
                    .as_deref()
                    .and_then(std::sync::OnceLock::get),
            );
            #[cfg(not(any(test, feature = "desk-probe", macos_picture_text_reviewed)))]
            let chosen =
                crate::tool_result::finish_arbitrated_response(&planes, &terminal.request, chosen);
            let _ = tokio::time::timeout_at(connection_end, async {
                let _pack_after_handoff = if let Some(mut pending) = pending {
                    crate::tool_dispatch::record_reply(&chosen, &mut pending, &planes).await
                } else {
                    None
                };
                let deliver = Box::pin(async {
                    if let Some(mut check) = disclosure.take() {
                        check.finish_arbitrated(&planes, &terminal.request);
                        planes
                            .egress_deadlines
                            .send_stored(
                                &writer,
                                crate::egress::StoredReply {
                                    frame: chosen,
                                    check,
                                },
                                &planes,
                                Some((terminal.delivery(), receipt, connection_end)),
                            )
                            .await
                    } else {
                        planes
                            .egress_deadlines
                            .send_terminal(&writer, chosen, terminal.delivery(), receipt)
                            .await
                    }
                });
                #[cfg(target_os = "macos")]
                let deliver = crate::egress::BACKGROUND_REPLY_ENQUEUED
                    .scope(Arc::clone(&terminal.replied_to_caller), deliver);
                deliver.await
            })
            .await;
        }
    } else {
        if let Some(mut restore) = restore {
            // The worker sent no reply. After a bounded wait for a restore
            // decision, abandon only if the owner did not take the host.
            // An owner already deciding must keep the lock until it ends.
            let detached = planes.enter_detached_worker();
            let decision = tokio::task::spawn_blocking(move || {
                let give_up =
                    std::time::Instant::now() + Duration::from_millis(OWNER_GONE_AFTER_MS);
                if restore.cell.await_owner(give_up).is_none() {
                    restore.cell.abandon_undecided();
                }
                restore.handoff(None);
            });
            tokio::spawn(async move {
                let _detached = detached;
                let _ = decision.await;
            });
        }
        if let Some(mut pending) = pending {
            if let Some(ticket) = pending.ticket.take() {
                let calls = Arc::clone(&planes.calls);
                settle_call_record(&planes, move || {
                    calls.settle_unknown(ticket, wall_clock_ms())
                })
                .await;
            }
        }
    }
    execution.lock().unwrap().take();
    drop(guard);
    drop(cancellation);
    // Keep the route future and its lane leases alive until it really ends.
    // A detached worker cannot replace a terminal decision.
    let detached = (!finished).then(|| planes.enter_detached_worker());
    tokio::spawn(async move {
        let mut detached = detached;
        if silent.is_some() {
            drop(outgoing);
            if !finished {
                let _ = job.await;
            }
            return;
        }
        loop {
            tokio::select! {
                out = outgoing.recv() => match out {
                    Some(out) if !terminal_frame(&out, request) => { let _ = send(&writer, out).await; },
                    Some(_) => {},
                    None if finished => break,
                    None => { let _ = (&mut job).await; break; },
                },
                _ = &mut job, if !finished => { finished = true; detached.take(); },
            }
        }
    });
}

/// Keep a release that outlived its window running detached until it ends.
fn detach_release(release_job: tokio::task::JoinHandle<HeldState>, planes: &Planes) {
    let detached = planes.enter_detached_worker();
    tokio::spawn(async move {
        let _detached = detached;
        let _ = release_job.await;
    });
}

/// Apply `update` to a JSON reply body and rebuild the frame, so the wire
/// body length agrees with the update. A body that does not parse, or that
/// `update` leaves unchanged, keeps its original bytes.
pub(crate) fn rebuild_body(frame: Frame, update: impl FnOnce(&mut Value)) -> Frame {
    let Ok(original) = serde_json::from_slice::<Value>(&frame.body) else {
        return frame;
    };
    let mut body = original.clone();
    update(&mut body);
    crate::computer_capability::fronting::normalize_fronting_reply(&mut body);
    if body == original {
        return frame;
    }
    Frame::build_with_version(
        frame.header.ver,
        frame.header.ty,
        frame.header.flags,
        frame.header.channel,
        frame.header.epoch,
        frame.header.corr,
        serde_json::to_vec(&body).expect("terminal body serializes"),
    )
    .expect("terminal frame fits")
}

#[cfg(test)]
mod consent_execution_tests {
    use super::*;
    use crate::cingulate_client::card::CardKind;
    use crate::cingulate_client::desk::{CardLifecycle, ConsentDesk, RaisedCard, RegistryStore};
    use crate::cingulate_client::double::ScriptedCingulate;
    use crate::cingulate_client::live_call::SessionKey;
    use crate::cingulate_client::wire::{Execution, ExecutionReason};

    struct Saved(std::sync::Mutex<Vec<RaisedCard>>);
    impl RegistryStore for Saved {
        fn load(&self) -> Result<Vec<RaisedCard>, String> {
            Ok(self.0.lock().unwrap().clone())
        }
        fn save(&self, cards: &[RaisedCard]) -> Result<(), String> {
            *self.0.lock().unwrap() = cards.to_vec();
            Ok(())
        }
    }

    pub(super) fn approved_launch_card() -> Arc<ConsentDesk> {
        approved_app_cards(&[("el_launch", "target")])
    }

    pub(crate) fn approved_app_cards(apps: &[(&str, &str)]) -> Arc<ConsentDesk> {
        Arc::new(ConsentDesk::with_store(
            Arc::new(ScriptedCingulate::new()),
            Arc::new(Saved(std::sync::Mutex::new(
                apps.iter()
                    .map(|&(id, app)| RaisedCard {
                        elicitation_id: id.into(),
                        session: SessionKey {
                            owner: "owner".into(),
                            scope_ref: "scope".into(),
                            scope_epoch: 1,
                        },
                        kind: CardKind::AppControl,
                        subject: app.into(),
                        grant_ids: vec!["allow_30m".into()],
                        decline_id: "deny".into(),
                        next_steps: Default::default(),
                        applied: true,
                        lifecycle: CardLifecycle {
                            answered: true,
                            ..Default::default()
                        },
                    })
                    .collect(),
            ))),
        ))
    }

    #[test]
    fn windows_launch_no_resume_does_not_execute_the_approved_card() {
        for (worker_reply, result) in [
            (false, json!({"outcome":"cancelled"})),
            (
                true,
                json!({"outcome":"launch_failed","detail":{"reason":"pending_reap"}}),
            ),
        ] {
            let desk = approved_launch_card();
            let request = Frame::build(
                FrameType::Request,
                control_flags(),
                1,
                1,
                1,
                br#"{"name":"computer_use","arguments":{"action":"open_app"}}"#.to_vec(),
            )
            .unwrap();
            let terminal = TerminalArbiter::new(request);
            terminal.track_consent(Arc::clone(&desk), "el_launch");
            terminal.prepare_windows_launch();
            assert!(terminal.gate.begin_mutation());
            if worker_reply {
                assert!(terminal.complete(
                    Frame::build(
                        FrameType::Response,
                        control_flags(),
                        1,
                        1,
                        1,
                        serde_json::to_vec(&result).unwrap()
                    )
                    .unwrap()
                ));
            } else {
                assert!(terminal.stop(TerminalCause::Cancelled));
            }
            let reply = terminal.state.lock().unwrap().chosen.clone().unwrap();
            terminal.finish_consent(&reply);
            assert_eq!(
                desk.raised("el_launch")
                    .unwrap()
                    .lifecycle
                    .final_report
                    .unwrap()
                    .execution,
                Execution::ApprovedNotExecuted,
                "{result}"
            );
        }
    }

    #[test]
    fn durable_browser_app_and_takeover_cards_wait_through_another_pending_permission() {
        for (kind, choice) in [
            (CardKind::UserBrowserSite, "allow_origin_always"),
            (CardKind::AppControl, "allow_30m"),
            (CardKind::Takeover, "computer_30m"),
        ] {
            let store = Arc::new(Saved(std::sync::Mutex::new(vec![RaisedCard {
                elicitation_id: "el_saved".into(),
                session: SessionKey {
                    owner: "owner".into(),
                    scope_ref: "scope".into(),
                    scope_epoch: 1,
                },
                kind,
                subject: "target".into(),
                grant_ids: vec![choice.into()],
                decline_id: "deny".into(),
                next_steps: Default::default(),
                applied: true,
                lifecycle: CardLifecycle {
                    answered: true,
                    answer_choice: Some(choice.into()),
                    deferred_use: true,
                    ..Default::default()
                },
            }])));
            let desk = Arc::new(ConsentDesk::with_store(
                Arc::new(ScriptedCingulate::new()),
                store.clone(),
            ));
            for dispatch in [false, true] {
                let request =
                    Frame::build(FrameType::Request, control_flags(), 1, 1, 1, vec![]).unwrap();
                let terminal = TerminalArbiter::new(request);
                terminal.track_consent(Arc::clone(&desk), "el_saved");
                if dispatch {
                    assert!(terminal.gate.begin_mutation());
                }
                let body = if dispatch {
                    json!({"outcome":"ok"})
                } else {
                    json!({"outcome":"consent_pending","input_dispatched":false})
                };
                let reply = Frame::build(
                    FrameType::Response,
                    control_flags(),
                    1,
                    1,
                    1,
                    serde_json::to_vec(&body).unwrap(),
                )
                .unwrap();
                terminal.finish_consent(&reply);
                let card = &store.load().unwrap()[0];
                if dispatch {
                    assert_eq!(
                        card.lifecycle.final_report.unwrap().execution,
                        Execution::Executed,
                        "{kind:?}"
                    );
                } else {
                    assert_eq!(card.lifecycle.final_report, None, "{kind:?}");
                    assert!(!card.lifecycle.dispatch_started);
                }
            }
        }
    }

    #[test]
    fn final_action_reports_distinguish_dispatch_refusal_and_postdispatch_deadline() {
        for kind in [
            CardKind::AppControl,
            CardKind::Takeover,
            CardKind::WebsiteAccessInCall,
            CardKind::UserBrowserSite,
        ] {
            for (dispatch, body, execution, reason) in [
                (true, json!({"outcome":"ok"}), Execution::Executed, None),
                (
                    true,
                    json!({"outcome":"consent_pending"}),
                    Execution::Executed,
                    None,
                ),
                (
                    false,
                    json!({"outcome":"ok","input_dispatched":false}),
                    Execution::Executed,
                    None,
                ),
                (
                    true,
                    json!({"outcome":"dispatch_outcome_unknown"}),
                    Execution::OutcomeUnknown,
                    None,
                ),
                (
                    true,
                    json!({"outcome":"refused","effect_status":"not_dispatched","reason":"target_gone"}),
                    Execution::ApprovedNotExecuted,
                    Some(ExecutionReason::TargetGone),
                ),
                (
                    false,
                    json!({"outcome":"refused","reason":"screen_locked"}),
                    Execution::ApprovedNotExecuted,
                    Some(ExecutionReason::RefusedAtDispatch),
                ),
                (
                    false,
                    json!({"outcome":"refused","reason":"target_gone"}),
                    Execution::ApprovedNotExecuted,
                    Some(ExecutionReason::TargetGone),
                ),
                (
                    false,
                    json!({"outcome":"refused","reason":"grant_store_write_failed"}),
                    Execution::ApprovedNotExecuted,
                    Some(ExecutionReason::GrantStoreUnavailable),
                ),
                (
                    false,
                    json!({"outcome":"route_closed"}),
                    Execution::ApprovedNotExecuted,
                    Some(ExecutionReason::SessionEnded),
                ),
            ] {
                let store = Arc::new(Saved(std::sync::Mutex::new(vec![RaisedCard {
                    elicitation_id: "el_final".into(),
                    session: SessionKey {
                        owner: "owner".into(),
                        scope_ref: "scope".into(),
                        scope_epoch: 1,
                    },
                    kind,
                    subject: "target".into(),
                    grant_ids: vec!["allow".into()],
                    decline_id: "deny".into(),
                    next_steps: Default::default(),
                    applied: true,
                    lifecycle: CardLifecycle {
                        answered: true,
                        ..Default::default()
                    },
                }])));
                let peer = ScriptedCingulate::new();
                let desk = Arc::new(ConsentDesk::with_store(
                    Arc::new(peer.clone()),
                    store.clone(),
                ));
                let request =
                    Frame::build(FrameType::Request, control_flags(), 1, 1, 1, vec![]).unwrap();
                let terminal = TerminalArbiter::new(request);
                terminal.track_consent(Arc::clone(&desk), "el_final");
                assert!(
                    desk.raised("el_final")
                        .unwrap()
                        .lifecycle
                        .final_report
                        .is_none(),
                    "waiting to run is not an execution"
                );
                if dispatch {
                    assert!(terminal.gate.begin_mutation());
                }
                let reply = Frame::build(
                    FrameType::Response,
                    control_flags(),
                    1,
                    1,
                    1,
                    serde_json::to_vec(&body).unwrap(),
                )
                .unwrap();
                terminal.finish_consent(&reply);
                let report = store.load().unwrap()[0].lifecycle.final_report.unwrap();
                assert_eq!(
                    (report.execution, report.reason),
                    (execution, reason),
                    "{kind:?}: {body}"
                );
                terminal.finish_consent(
                    &Frame::build(
                        FrameType::Response,
                        control_flags(),
                        1,
                        1,
                        1,
                        serde_json::to_vec(&json!({"outcome":"ok"})).unwrap(),
                    )
                    .unwrap(),
                );
                assert_eq!(
                    store.load().unwrap()[0].lifecycle.final_report,
                    Some(report),
                    "a late worker result replaced the terminal outcome"
                );
                assert_eq!(peer.opens(), 0, "finalization opened a background route");
            }
        }
    }
}

#[cfg(test)]
mod arbiter_egress_tests;

#[cfg(test)]
mod agent_data_write_tests {
    use super::*;

    const STOPS: [TerminalCause; 4] = [
        TerminalCause::Deadline,
        TerminalCause::Cancelled,
        TerminalCause::Draining,
        TerminalCause::RouteClosed,
    ];

    fn frame(ty: FrameType, body: &[u8]) -> Frame {
        Frame::build_with_version(
            crate::PROTOCOL_VERSION,
            ty,
            control_flags(),
            1,
            1,
            1,
            body.to_vec(),
        )
        .unwrap()
    }

    fn request() -> Frame {
        frame(
            FrameType::Request,
            br#"{"method":"agent_data.abort","params":{}}"#,
        )
    }

    fn result() -> Frame {
        frame(FrameType::Response, br#"{"result":{}}"#)
    }

    #[tokio::test]
    async fn nested_call_scopes_restore_the_previous_call() {
        use crate::ability::call::ABILITY_CALL;
        use crate::computer_capability::call::DESKTOP_CALL;
        use crate::grant_enforcement::PERMISSION_CALL;
        use crate::user_browser::call::CHROME_CALL;

        let outer = Arc::new(TerminalArbiter::new(request()));
        let inner = Arc::new(TerminalArbiter::new(request()));
        let assert_current = |expected: &Arc<TerminalArbiter>| {
            let witness = &expected.witness;
            assert!(CALL_TERMINAL.with(|call| Arc::ptr_eq(call, expected)));
            assert!(CALL_TERMINAL.with(|call| std::ptr::eq(call.witness(), witness)));
            assert!(CURRENT_CALL.with(|call| std::ptr::eq(call.witness(), witness)));
            assert!(DESKTOP_CALL.with(|call| std::ptr::eq(call.witness(), witness)));
            assert!(CHROME_CALL.with(|call| std::ptr::eq(call.witness(), witness)));
            assert!(ABILITY_CALL.with(|call| std::ptr::eq(call.witness(), witness)));
            assert!(PERMISSION_CALL.with(|call| std::ptr::eq(call.witness(), witness)));
        };
        let assert_absent = || {
            assert!(CALL_TERMINAL.try_with(|_| ()).is_err());
            assert!(CURRENT_CALL.try_with(|_| ()).is_err());
            assert!(DESKTOP_CALL.try_with(|_| ()).is_err());
            assert!(CHROME_CALL.try_with(|_| ()).is_err());
            assert!(ABILITY_CALL.try_with(|_| ()).is_err());
            assert!(PERMISSION_CALL.try_with(|_| ()).is_err());
        };

        assert_absent();
        scope_call_sync(outer.clone(), || {
            assert_current(&outer);
            scope_call_sync(inner.clone(), || assert_current(&inner));
            assert_current(&outer);
        });
        assert_absent();

        scope_call(outer.clone(), async {
            assert_current(&outer);
            scope_call_sync(inner.clone(), || assert_current(&inner));
            assert_current(&outer);
            scope_call(inner.clone(), async {
                tokio::task::yield_now().await;
                assert_current(&inner);
            })
            .await;
            assert_current(&outer);
        })
        .await;

        assert_absent();
    }

    fn assert_silent(terminal: &TerminalArbiter) {
        let state = terminal.state.lock().unwrap();
        assert_eq!(state.silent, Some(SilentDecision::AgentDataOutcomeUnknown));
        assert!(state.chosen.is_none());
    }

    #[test]
    fn stop_before_authorization_or_during_intermediate_write_keeps_refusal() {
        for cause in STOPS {
            for intermediate_started in [false, true] {
                let terminal = TerminalArbiter::new(request());
                if intermediate_started {
                    assert!(terminal.authorize_agent_data_write(AgentDataWrite::Intermediate));
                }
                assert!(terminal.stop(cause));
                assert!(!terminal.authorize_agent_data_write(AgentDataWrite::Intermediate));
                assert!(!terminal.authorize_agent_data_write(AgentDataWrite::OutcomeBearing));
                assert!(!terminal.silence_agent_data_outcome());
                let state = terminal.state.lock().unwrap();
                assert!(state.silent.is_none());
                let refusal: Value =
                    serde_json::from_slice(&state.chosen.as_ref().unwrap().body).unwrap();
                assert_eq!(refusal["outcome"], cause.name());
            }
        }
    }

    #[test]
    fn stop_after_outcome_authorization_selects_an_irrevocable_silence() {
        for cause in STOPS {
            let terminal = TerminalArbiter::new(request());
            assert!(
                !terminal.silence_agent_data_outcome(),
                "silence needs authorization"
            );
            assert!(terminal.authorize_agent_data_write(AgentDataWrite::OutcomeBearing));
            assert!(terminal.stop(cause));
            terminal.release_agent_data_outcome();
            assert!(!terminal.complete(result()));
            assert!(!terminal.stop(cause));
            assert!(!terminal.authorize_agent_data_write(AgentDataWrite::Intermediate));
            assert_silent(&terminal);
        }
    }

    #[test]
    fn releasing_outcome_protection_allows_definitive_failure_or_another_write() {
        let terminal = TerminalArbiter::new(request());
        assert!(terminal.authorize_agent_data_write(AgentDataWrite::OutcomeBearing));
        assert!(!terminal.authorize_agent_data_write(AgentDataWrite::Intermediate));
        terminal.release_agent_data_outcome();
        assert!(terminal.authorize_agent_data_write(AgentDataWrite::Intermediate));
        // A replay that found the prior checkpoint can proceed as a fresh write.
        assert!(terminal.authorize_agent_data_write(AgentDataWrite::OutcomeBearing));
        terminal.release_agent_data_outcome();
        assert!(!terminal.silence_agent_data_outcome());
        let error = frame(FrameType::Error, br#"{"code":"unavailable"}"#);
        assert!(terminal.complete(error.clone()));
        let state = terminal.state.lock().unwrap();
        assert_eq!(state.chosen.as_ref(), Some(&error));
        assert!(state.silent.is_none());
    }

    #[test]
    fn reply_selection_ends_outcome_protection_without_silencing_success() {
        let terminal = TerminalArbiter::new(request());
        assert!(terminal.authorize_agent_data_write(AgentDataWrite::OutcomeBearing));
        let result = result();
        assert!(terminal.complete(result.clone()));
        assert!(!terminal.stop(TerminalCause::Deadline));
        assert!(!terminal.silence_agent_data_outcome());
        let state = terminal.state.lock().unwrap();
        assert_eq!(state.chosen.as_ref(), Some(&result));
        assert!(state.silent.is_none());
        assert!(!state.agent_data_outcome);
    }

    #[tokio::test(start_paused = true)]
    async fn silence_wakes_the_route_and_retires_only_its_delivery_before_the_worker_finishes() {
        for stop_at_deadline in [false, true] {
            let planes =
                crate::isolated_test_planes(&Arc::new(cerebellum_core::health::HealthState::new()));
            let request = request();
            let id = request_id(&request);
            let now = tokio::time::Instant::now();
            let envelope_end = now + Duration::from_secs(10);
            let connection_end = envelope_end + Duration::from_secs(1);
            let delivery = planes.egress_deadlines.arm(id, connection_end);
            // Even another delivery generation for this correlation is not ours to retire.
            let other = planes
                .egress_deadlines
                .arm(id, connection_end + Duration::from_secs(10));
            let terminal = Arc::new(TerminalArbiter::new(request).with_delivery(Some(delivery)));
            let watched = terminal.watch_reply();
            let (writer, mut frames) = mpsc::channel(8);
            let (proxy, outgoing) = mpsc::channel(8);
            let (ready, started) = tokio::sync::oneshot::channel();
            let (finish, held) = tokio::sync::oneshot::channel();
            let (late, attempted) = tokio::sync::oneshot::channel();
            let worker = async move {
                let terminal = TerminalArbiter::current().unwrap();
                assert!(terminal.authorize_agent_data_write(AgentDataWrite::OutcomeBearing));
                ready.send(()).unwrap();
                held.await.unwrap();
                late.send(proxy.send(result()).await.is_err()).unwrap();
                Ok(())
            };
            let running = tokio::spawn(run_arbitrated_route(
                worker,
                outgoing,
                writer,
                planes.clone(),
                planes.cancellations.register(id),
                Arc::new(planes.health.enter_request()),
                Arc::clone(&terminal),
                envelope_end,
                connection_end,
            ));
            started.await.unwrap();
            let must_end_by = if stop_at_deadline {
                connection_end
            } else {
                assert!(terminal.silence_agent_data_outcome());
                now + Duration::from_secs(1)
            };
            tokio::time::timeout_at(must_end_by, running)
                .await
                .unwrap()
                .unwrap();
            assert_silent(&terminal);
            assert!(watched.await.is_err());
            assert!(terminal.watch_reply().await.is_err());
            assert!(!terminal.complete(result()));
            {
                let pending = planes.egress_deadlines.pending.lock().unwrap();
                assert_eq!(pending.len(), 1);
                assert!(pending.contains_key(&other));
            }
            assert!(tokio::time::timeout_at(
                connection_end + Duration::from_secs(1),
                planes.egress_deadlines.expired()
            )
            .await
            .is_err());
            assert_eq!(planes.health.detached_workers(), 1);
            finish.send(()).unwrap();
            assert!(
                attempted.await.unwrap(),
                "late result still had an egress receiver"
            );
            assert!(frames.try_recv().is_err());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn protected_worker_unwind_is_silent_but_ordinary_no_reply_is_not() {
        for protected in [false, true] {
            let planes =
                crate::isolated_test_planes(&Arc::new(cerebellum_core::health::HealthState::new()));
            let request = request();
            let id = request_id(&request);
            let envelope_end = tokio::time::Instant::now() + Duration::from_secs(10);
            let connection_end = envelope_end + Duration::from_secs(1);
            let delivery = planes.egress_deadlines.arm(id, connection_end);
            let terminal = Arc::new(TerminalArbiter::new(request).with_delivery(Some(delivery)));
            let (writer, mut frames) = mpsc::channel(8);
            let (proxy, outgoing) = mpsc::channel::<Frame>(8);
            let worker = async move {
                let _proxy = proxy;
                if protected {
                    let terminal = TerminalArbiter::current().unwrap();
                    assert!(terminal.authorize_agent_data_write(AgentDataWrite::OutcomeBearing));
                    panic!("checkpoint worker unwound before reporting its write outcome");
                }
                Ok(())
            };
            run_arbitrated_route(
                worker,
                outgoing,
                writer,
                planes.clone(),
                planes.cancellations.register(id),
                Arc::new(planes.health.enter_request()),
                Arc::clone(&terminal),
                envelope_end,
                connection_end,
            )
            .await;
            if protected {
                assert_silent(&terminal);
            } else {
                assert!(!terminal.state.lock().unwrap().decided());
            }
            assert_eq!(
                planes
                    .egress_deadlines
                    .pending
                    .lock()
                    .unwrap()
                    .contains_key(&delivery),
                !protected
            );
            assert!(frames.try_recv().is_err());
        }
    }
}

#[cfg(test)]
mod terminal_suffix_tests {
    use super::*;
    use crate::{
        handle_frame, journal, management, route_limits, CallObservation, PROTOCOL_VERSION,
    };
    use journal::call_records::{
        Begin, CallRecordError, CallRecordStorage, CallRecords, InMemoryCallRecordStorage,
    };

    struct BlockSettle {
        memory: InMemoryCallRecordStorage,
        writes: std::sync::atomic::AtomicUsize,
        blocked: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }
    impl BlockSettle {
        fn before_write(&self) {
            if self
                .writes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                == 2
            // The header and admission are already written.
            {
                let _ = self.blocked.lock().unwrap().take().unwrap().send(());
                let _ = self.release.lock().unwrap().recv();
            }
        }
    }
    impl CallRecordStorage for BlockSettle {
        fn load(&self) -> Result<Option<Vec<u8>>, CallRecordError> {
            self.memory.load()
        }
        fn append(&self, bytes: &[u8]) -> Result<(), CallRecordError> {
            self.before_write();
            self.memory.append(bytes)
        }
        fn replace(&self, bytes: &[u8]) -> Result<(), CallRecordError> {
            self.before_write();
            self.memory.replace(bytes)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn blocked_release_and_settlement_keep_unknown_and_forward_within_suffix() {
        let mut planes = crate::tests::management_bound_planes(1, 1);
        let memory = InMemoryCallRecordStorage::new();
        let (settle_entered, settling) = tokio::sync::oneshot::channel();
        let (finish_settle, settle_release) = std::sync::mpsc::channel();
        planes.calls = Arc::new(CallRecords::open(
            Box::new(BlockSettle {
                memory: memory.clone(),
                writes: std::sync::atomic::AtomicUsize::new(0),
                blocked: std::sync::Mutex::new(Some(settle_entered)),
                release: std::sync::Mutex::new(settle_release),
            }),
            0,
        ));
        let Begin::Execute(ticket) =
            planes
                .calls
                .begin("suffix-principal", "suffix-key", "conversation", 0)
        else {
            panic!("admission")
        };
        let (ready, started) = tokio::sync::oneshot::channel();
        let (finish_worker, worker_done) = tokio::sync::oneshot::channel();
        let (finish_release, release_done) = tokio::sync::oneshot::channel();
        let inputs = std::sync::Mutex::new(Some((ticket, ready, worker_done, release_done)));
        planes.route_test_handler = Some(Arc::new(move || {
            let (ticket, ready, worker_done, release_done) = inputs.lock().unwrap().take().unwrap();
            Box::pin(async move {
                let terminal = TerminalArbiter::current().unwrap();
                terminal.set_step(CallStep::Dispatch);
                assert!(terminal.gate.begin_mutation());
                terminal.set_release(async move {
                    let _ = release_done.await;
                    HeldState::Released
                });
                terminal.state.lock().unwrap().settlement = Some(PendingSettlement {
                    ticket: Some(ticket),
                    observation: CallObservation::new(),
                    unattributed_at_start:
                        cerebellum_core::dispatch_witness::unattributed_commit_count(),
                    request: (1, 1, 1),
                });
                ready.send(()).unwrap();
                let _ = worker_done.await;
                // Late evidence is diagnostic only; it cannot change settlement.
                terminal.witness.mark_committed();
            })
        }));
        let request = Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::Request,
            control_flags(),
            1,
            1,
            1,
            serde_json::to_vec(&json!({"method":management::OPEN_TARGET,"params":{}})).unwrap(),
        )
        .unwrap();
        let (envelope_ms, reply_ms) = route_limits(&request, &planes);
        let arrival = tokio::time::Instant::now();
        let (tx, mut rx) = mpsc::channel(8);
        handle_frame(request, &tx, &planes).await.unwrap();
        started.await.unwrap();
        tokio::time::advance(Duration::from_millis(envelope_ms)).await;
        settling.await.unwrap();
        tokio::time::advance(Duration::from_millis(budgets::CALL_RECORD_SETTLE_MS)).await;
        let reply = rx.recv().await.unwrap();
        let body: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(body["outcome"], "dispatch_outcome_unknown");
        assert_eq!(body["detail"]["held_state"], "unknown");
        assert!(arrival.elapsed() <= Duration::from_millis(reply_ms));
        assert!(
            arrival.elapsed()
                <= Duration::from_millis(
                    envelope_ms + budgets::RELEASE_BUDGET_MS + budgets::CALL_RECORD_SETTLE_MS
                )
        );
        finish_worker.send(()).unwrap();
        finish_release.send(()).unwrap();
        finish_settle.send(()).unwrap();
        let replay = tokio::task::spawn_blocking({
            let calls = Arc::clone(&planes.calls);
            move || {
                calls.begin(
                    "suffix-principal",
                    "suffix-key",
                    "conversation",
                    wall_clock_ms(),
                )
            }
        })
        .await
        .unwrap();
        let Begin::Replay(replay) = replay else {
            panic!("settled replay")
        };
        assert_eq!(replay.readdressed(PROTOCOL_VERSION, 1, 1, 1), reply);
        while planes.health.detached_workers() != 0 {
            tokio::task::yield_now().await;
        }
        assert!(rx.try_recv().is_err());
    }
}
