//! Policy for the person's Chrome, separate from owned browser processes.
//!
//! The bridge carries version-one CDP plans. Metadata reads establish the
//! committed document without returning page content. Authorized captures use
//! the pipe driver's AX traversal, DOM classifier and state-text renderer.
//! Every input step is a separate plan carrying the last authorized read's
//! interaction epoch; the extension rechecks it and group membership atomically
//! before dispatch. No path in this adapter closes a tab or terminates Chrome.

use crate::tool_result::refusal_text;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use subc_protocol::Frame;
use tokio::sync::mpsc;

use crate::authorization::{self, Action, HazardClass, Severity};
use crate::browser::dom_layout::{self, DomLandmark};
use crate::browser::navigation::{
    ax_index::AxRoleNames, classify_flattened_document, snapshot_from_capture,
};
use crate::browser::state_text::{self, Filters, RenderInput, Zoom};
use crate::browser_standing_grants::{always_subject, RevokeTarget, StandingBrowserGrants};
use crate::cingulate_client::card::CardKind;
use crate::cingulate_client::desk::{Apply, ApplyFailed, Detach, Ending, InCall, RaisedCard};
#[cfg(test)]
use crate::cingulate_client::subject;
use crate::cingulate_client::wire::Record;
use crate::classification::{
    canonical_grant_origin, canonical_origin_from_url, NonTypeClassificationRecord,
};
use crate::consent_drain::{AppliedSettlement, ConsentEffects};
use crate::snapshot_store::{BackendNodeIdentity, CommittedDocument, FrameDocument};
use crate::tool_provider::argument_check::matches_schema;
use crate::user_browser_bridge::{
    ActionOutcome, ClaimRelease, DispatchFence, Route, Terminal, UserBrowserBridge,
};
use crate::{AcceptedBindFacts, CancelHandle, Planes};

/// Bound the in-call site-card wait. If the person has not answered, detach the
/// card so a later admitted session call can apply the answer without holding work.
pub(crate) const CONSENT_DEADLINE: Duration = Duration::from_secs(120);
const MAX_SNAPSHOTS: usize = 64;
pub(crate) const NAVIGATION_READ_DEADLINE: Duration = Duration::from_secs(30);
/// How long a snapshot or screenshot waits for the page's interaction
/// observer before refusing `observer_unavailable`. After a document commits,
/// the extension injects its observer into the new document and into each
/// child frame as that frame commits; a read sees the observer only once every
/// live frame answers. That normally takes well under a second after a commit,
/// so two seconds is ample, and a program, which cannot sleep, needs the read
/// itself to wait rather than refuse at once. The wait spends the action's own
/// work allowance: the action deadline still ends the call on time.
const OBSERVER_WAIT: Duration = Duration::from_secs(2);
/// The pause between document reads while waiting for the observer. Each read
/// is a whole extension plan (a debugger attach and detach), so poll at a
/// modest rate rather than back to back.
const OBSERVER_POLL: Duration = Duration::from_millis(50);

// A method the extension permits is not necessarily safe to call a read when
// choosing a timeout reply. Use the separate fixed set so admitting a new
// method cannot silently hide a possible mutation from the caller.
// The shared JSON explicitly includes debugger-domain enables and frame/DOM
// queries: they observe pages without changing them, even in a child session.
// Unknown methods still count as mutations rather than inheriting that policy.
static TERMINAL_READ_ONLY_METHODS: std::sync::LazyLock<Vec<String>> =
    std::sync::LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../extension/terminal-read-only-methods.json"
        ))
        .expect("checked-in read-only method set is valid JSON")
    });

pub(super) fn mutating_plan(command: &Value) -> bool {
    match command["action"].as_str() {
        // Ending the emulated focus of a finished call sends nothing to the page.
        Some("status" | "release_focus") => false,
        // Giving a page focus before its element is looked up is not the
        // action. A call stopped after it can say that nothing was sent.
        Some("cdp") if command["focus_hold"] == "begin" => {
            command["commands"].as_array().is_none_or(|commands| {
                let method = input::focus_emulation()["method"].clone();
                commands.iter().any(|command| command["method"] != method)
            })
        }
        Some("cdp") => command["commands"]
            .as_array()
            .is_none_or(|commands| mutating_commands(commands)),
        _ => true,
    }
}

fn mutating_commands(commands: &[Value]) -> bool {
    commands.iter().any(|command| {
        let method = command["method"].as_str().unwrap_or_default();
        !TERMINAL_READ_ONLY_METHODS.iter().any(|read| read == method)
    })
}

tokio::task_local! {
    static POPUP_SEEN: Cell<bool>;
    pub(super) static EXECUTION: Arc<UserExecution>;
    pub(super) static EXECUTION_PERMITS: Arc<crate::blocking_permits::CallPermits>;
}

// Bind plans to the document being read or acted on. Reference input keeps its
// saved snapshot's generation: internal classification reads must not lend a
// repaired observer's baseline to that older snapshot.
fn bind_observer_continuity(continuity: u64) {
    let _ = EXECUTION.try_with(|execution| {
        execution
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .observer_continuity = Some(continuity);
    });
}

#[derive(Default)]
struct ExecutionState {
    stopped: bool,
    in_flight: bool,
    quarantined: bool,
    held: bool,
    /// The caller was answered before the extension let go (see `unproven`).
    unproven: bool,
    /// The release permit, while the call or one of its actions keeps it.
    release_permit: std::sync::Weak<tokio::sync::OwnedSemaphorePermit>,
    observer_continuity: Option<u64>,
    focus_hold: focus_hold::FocusHold,
    embedded_blocks: embedded_blocks::EmbeddedBlocks,
    extension_frame: extension_frame::ExtensionFrame,
}

// Permission waits pause work only for time actually spent waiting. An unused
// permission allowance must not become extra time for slow extension plans.
struct WorkClock {
    work_end: tokio::time::Instant,
    call_end: tokio::time::Instant,
    parked: Duration,
    park_left: Duration,
    parking: Option<tokio::time::Instant>,
}

// A detached bridge task keeps both its quarantine cell and capacity alive.
// The terminal hook only locks this small cell, never the target registry.
pub(super) struct UserExecution {
    route: Route,
    tab: Option<String>,
    action: String,
    release_handoff: Option<Arc<DispatchFence>>,
    opened_tab: Option<Arc<opened_tab::OpenedTab>>,
    state: Mutex<ExecutionState>,
    done: tokio::sync::Notify,
    clock: Mutex<WorkClock>,
    clock_changed: tokio::sync::Notify,
}

impl UserExecution {
    pub(super) fn deadline(&self) -> tokio::time::Instant {
        let clock = self.clock.lock().unwrap();
        let pending = if clock.parking.is_some() {
            CONSENT_DEADLINE.min(clock.park_left)
        } else {
            Duration::ZERO
        };
        (clock.work_end + clock.parked + pending).min(clock.call_end)
    }

    async fn expired(&self) {
        loop {
            let changed = self.clock_changed.notified();
            tokio::select! {
                _ = changed => {},
                _ = tokio::time::sleep_until(self.deadline()) => {
                    if tokio::time::Instant::now() >= self.deadline() { return; }
                }
            }
        }
    }

    fn park(self: &Arc<Self>) -> ConsentPark {
        // The page must not keep a made-up focus while a person decides.
        debug_assert!(!self.state.lock().unwrap().focus_hold.is_open());
        self.clock.lock().unwrap().parking = Some(tokio::time::Instant::now());
        self.clock_changed.notify_one();
        ConsentPark(Arc::clone(self))
    }

    pub(super) fn begin(&self, held: bool) {
        let mut state = self.state.lock().unwrap();
        state.in_flight = true;
        state.held = held;
    }

    /// An action of this call has ended. One that never `began` says nothing
    /// about an earlier one that hasn't ended yet.
    pub(super) fn finish(&self, began: bool, safe: bool) {
        let mut state = self.state.lock().unwrap();
        if !began && (state.in_flight || state.unproven) {
            return;
        }
        state.unproven = false;
        state.in_flight = false;
        state.quarantined = !safe;
        state.held &= !safe;
        self.done.notify_waiters();
    }

    fn stop(&self) {
        let mut state = self.state.lock().unwrap();
        state.stopped = true;
        state.quarantined |= state.in_flight;
    }

    /// Wait until no plan of this call is left in the extension.
    async fn idle(&self) {
        loop {
            let done = self.done.notified();
            if !self.state.lock().unwrap().in_flight {
                return;
            }
            done.await;
        }
    }

    pub(super) fn stopped(&self) -> bool {
        self.state.lock().unwrap().stopped
    }

    /// The action keeps the returned permit until its own end, which can come
    /// after the end of the call.
    pub(super) fn release_receipt(
        self: &Arc<Self>,
        terminal: &crate::TerminalArbiter,
        permits: &crate::blocking_permits::CallPermits,
    ) -> Option<Arc<tokio::sync::OwnedSemaphorePermit>> {
        let Some(permit) = permits.take_release().map(Arc::new) else {
            return self.state.lock().unwrap().release_permit.upgrade();
        };
        self.state.lock().unwrap().release_permit = Arc::downgrade(&permit);
        let kept = Arc::clone(&permit);
        let watch = Arc::clone(self);
        terminal.set_release(async move {
            let _permit = permit;
            loop {
                let done = watch.done.notified();
                {
                    let state = watch.state.lock().unwrap();
                    if !state.in_flight {
                        return if state.held {
                            crate::HeldState::Unknown
                        } else {
                            crate::HeldState::Released
                        };
                    }
                }
                done.await;
            }
        });
        Some(kept)
    }
}

struct ConsentPark(Arc<UserExecution>);

impl Drop for ConsentPark {
    fn drop(&mut self) {
        let mut clock = self.0.clock.lock().unwrap();
        if let Some(start) = clock.parking.take() {
            let spent = start.elapsed().min(CONSENT_DEADLINE).min(clock.park_left);
            clock.parked += spent;
            clock.park_left -= spent;
        }
        self.0.clock_changed.notify_one();
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TabIdentity {
    tab: String,
    claimed: bool,
    handed: bool,
    interaction_epoch: u64,
    #[serde(default)]
    site: tab_site::TabSite,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    tabs: Vec<TabIdentity>,
    connection_epoch: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claimed {
    tab: String,
    interaction_epoch: u64,
    connection_epoch: u64,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CommandResult {
    Result(Success),
    Error(Failure),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Success {
    result: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Failure {
    error: CdpError,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanReply {
    tab: String,
    results: Vec<CommandResult>,
    interaction_epoch: u64,
    observer_available: bool,
    #[serde(default)]
    observer_problem: Option<observer::Problem>,
    #[serde(default)]
    error_page: Option<error_page::Cause>,
    observer_continuity: u64,
    connection_epoch: u64,
    #[serde(default)]
    popup_activated_briefly: bool,
    #[serde(default)]
    frame_mappings: Vec<FrameMapping>,
    #[serde(default)]
    interaction_cause: Option<String>,
    #[serde(default)]
    download: Option<DownloadStarted>,
    #[serde(default, rename = "download_observation")]
    _download_observation: Option<String>,
    #[serde(default)]
    navigation_settled: bool,
    #[serde(default)]
    embedded_blocked: Vec<String>,
    #[serde(default)]
    embedded_blocked_more: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DownloadStarted {
    url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FrameMapping {
    frame_id: String,
    parent_id: Option<String>,
    loader_id: String,
    session_id: String,
    url: String,
    web_navigation_frame_id: Option<u64>,
    document_id: Option<String>,
    remote_ip_address: Option<String>,
    unreadable_reason: Option<FrameReadFailure>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum FrameReadFailure {
    Ambiguous,
    Stale,
}

impl FrameReadFailure {
    fn label(self) -> &'static str {
        match self {
            Self::Ambiguous => "ambiguous",
            Self::Stale => "stale",
        }
    }

    fn refusal(self) -> Value {
        refusal(&format!("frame_{}", self.label()))
    }

    fn marker(self) -> String {
        format!("[embedded frame not readable: {}]", self.label())
    }

    fn from_reply(reply: &Value) -> Option<Self> {
        match reply["reason"].as_str()? {
            "frame_ambiguous" => Some(Self::Ambiguous),
            "frame_stale" | "frame_changed" | "cdp_error" => Some(Self::Stale),
            _ => None,
        }
    }
}

#[derive(Clone)]
struct ShownRef {
    identity: BackendNodeIdentity,
    frame: FrameDocument,
    classification: Option<NonTypeClassificationRecord>,
    role_name: Option<(String, String)>,
}

#[derive(Clone)]
struct Image {
    width: u64,
    height: u64,
    viewport: Value,
    frame: crate::coordinate::TransformInputs,
}

#[derive(Clone)]
struct Snapshot {
    route: Route,
    tab: String,
    connection: u64,
    interaction: u64,
    observer_continuity: u64,
    document: CommittedDocument,
    refs: BTreeMap<String, ShownRef>,
    outline: Option<Arc<state_text::action_report::Outline>>,
    /// Identities used to keep report lines stable, not admitted as input refs.
    outline_refs: Arc<StableOutlineRefs>,
    image: Option<Image>,
}

/// The number in each captured element's ref (`e12` is 12) and the backend
/// node it names, grouped by the document that holds the element. Many
/// snapshots each keep one for a whole page, so it repeats neither the
/// document nor the ref's text per element.
type StableOutlineRefs = Vec<(FrameDocument, Vec<(u64, u64)>)>;

fn outline_refs(refs: &BTreeMap<String, ShownRef>) -> StableOutlineRefs {
    let mut documents = StableOutlineRefs::new();
    for (name, shown) in refs {
        let Some(number) = name
            .strip_prefix('e')
            .and_then(|number| number.parse().ok())
        else {
            continue;
        };
        let element = (shown.identity.backend_node_id, number);
        match documents
            .iter_mut()
            .find(|(document, _)| document.same_document(&shown.frame))
        {
            Some((_, elements)) => elements.push(element),
            None => documents.push((shown.frame.clone(), vec![element])),
        }
    }
    for (_, elements) in &mut documents {
        elements.shrink_to_fit();
    }
    documents
}

/// The refs earlier reads of one page gave its elements.
#[derive(Default)]
struct PriorRefs {
    names: Vec<(FrameDocument, HashMap<u64, String>)>,
    /// The refs those reads printed. Only these are known to the agent.
    printed: BTreeSet<String>,
}

impl PriorRefs {
    fn name(&self, frame: &FrameDocument, backend: u64) -> Option<&String> {
        self.names
            .iter()
            .find(|(document, _)| document.same_document(frame))?
            .1
            .get(&backend)
    }

    fn document(&mut self, frame: &FrameDocument) -> &mut HashMap<u64, String> {
        let index = self
            .names
            .iter()
            .position(|(document, _)| document.same_document(frame))
            .unwrap_or_else(|| {
                self.names.push((frame.clone(), HashMap::new()));
                self.names.len() - 1
            });
        &mut self.names[index].1
    }
}

#[derive(Default)]
struct State {
    connection: Option<u64>,
    /// Ended routes whose work was in flight when they ended (see `route_work`).
    ended_routes: BTreeSet<Route>,
    in_flight: BTreeMap<Route, usize>,
    claims: BTreeMap<String, Arc<Route>>,
    /// Claimed tabs that an agent opened, not the person.
    opened: BTreeSet<String>,
    ended_claims: BTreeMap<String, ended_claims::EndedClaim>,
    prompts: BTreeMap<String, prompts::TabPrompts>,
    unobserved_blank: BTreeSet<String>,
    /// Tabs that have had a reply reporting `settled: false` since they were
    /// claimed. Settlement is never observed on the person's browser, so the
    /// text of later replies about the same tab leaves the settlement note
    /// out (their `settled` field still says it). A route whose reader takes
    /// the raw JSON reply gets no separate text projection, but its replies
    /// count too.
    settlement_noted: BTreeSet<String>,
    snapshots: BTreeMap<String, Snapshot>,
    snapshot_order: Vec<String>,
    executions: BTreeMap<String, Arc<UserExecution>>,
}

impl State {
    fn claim_owner(&self, tab: &str) -> Option<Route> {
        self.claims.get(tab).map(|owner| **owner)
    }
}

pub(crate) struct UserBrowser {
    strict_document_peers: std::sync::atomic::AtomicBool,
    state: Mutex<State>,
    sessions: Mutex<SessionClaims>,
    next_ref: std::sync::atomic::AtomicU64,
    grants: Arc<StandingBrowserGrants>,
    workers: crate::blocking_permits::PermitPool,
}

impl UserBrowser {
    pub(crate) fn new(grants: Arc<StandingBrowserGrants>) -> Self {
        Self {
            strict_document_peers: document_peers::REQUIRE_USER_BROWSER_PUBLIC_PEERS.into(),
            state: Mutex::new(State::default()),
            sessions: Mutex::new(SessionClaims::default()),
            next_ref: std::sync::atomic::AtomicU64::new(1),
            grants,
            workers: crate::blocking_permits::PermitPool::new(
                crate::budgets::MAX_BLOCKING_WORKERS_BROWSER,
            ),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether `route` held any claim.
    pub(crate) fn release(&self, route: Route) -> bool {
        let mut state = self.state();
        let before = state.claims.len();
        state.claims.retain(|_, owner| **owner != route);
        let released = state.claims.len() < before;
        let claimed: BTreeSet<_> = state.claims.keys().cloned().collect();
        state.ended_claims.retain(|_, ended| ended.route != route);
        state.opened.retain(|tab| claimed.contains(tab));
        state.prompts.retain(|tab, _| claimed.contains(tab));
        state.unobserved_blank.retain(|tab| claimed.contains(tab));
        state.settlement_noted.retain(|tab| claimed.contains(tab));
        state
            .snapshots
            .retain(|_, snapshot| snapshot.route != route);
        let retained: BTreeSet<_> = state.snapshots.keys().cloned().collect();
        state.snapshot_order.retain(|id| retained.contains(id));
        released
    }

    pub(crate) fn end_route(&self, route: Route) -> bool {
        self.mark_ended(route);
        self.release(route)
    }

    pub(crate) fn disconnect(&self) {
        let mut state = self.state();
        let ended_routes = std::mem::take(&mut state.ended_routes);
        let in_flight = std::mem::take(&mut state.in_flight);
        let executions = std::mem::take(&mut state.executions);
        state.end_claims();
        let ended_claims = std::mem::take(&mut state.ended_claims);
        *state = State {
            ended_routes,
            in_flight,
            executions,
            ended_claims,
            ..State::default()
        };
    }

    pub(crate) fn quarantine(
        &self,
        route: Route,
        tab: Option<&str>,
    ) -> Option<crate::browser_queue::QueueRefusal> {
        let state = self.state();
        state.executions.values().find_map(|execution| {
            // A tab is busy for whoever names it. The work of one tab doesn't
            // stop a call that names none, such as `open_tab`: it waits for its
            // turn in the bridge, like a call on any other tab.
            let same = match tab {
                Some(_) => execution.tab.as_deref() == tab,
                None => execution.tab.is_none() && execution.route == route,
            };
            if !same {
                return None;
            }
            let watch = execution.state.lock().unwrap();
            watch
                .quarantined
                .then(|| crate::browser_queue::QueueRefusal::TargetBusy {
                    capability: crate::flat_tools::BROWSER_USE,
                    remedy: Some(if tab.is_some() {
                        unproven::TAB_BUSY_REMEDY
                    } else {
                        unproven::CHROME_BUSY_REMEDY
                    }),
                    step: "queue",
                    reason: watch
                        .held
                        .then_some(crate::browser_session::HELD_INPUT_UNCONFIRMED),
                    call: execution.action.clone(),
                })
        })
    }

    fn execution(
        &self,
        route: Route,
        action: &str,
        args: &Value,
        budget: &crate::budgets::ActionBudget,
    ) -> Arc<UserExecution> {
        let work_ms = budget.work_ms;
        // The consent allowance follows the budget, not the action name: an
        // `open_tab` that also navigates asks about its site like navigate.
        let consents = crate::budgets::user_consent_count(budget.action);
        let tab = args["tab"].as_str().map(str::to_owned);
        let key = tab
            .clone()
            .unwrap_or_else(|| format!("route:{}:{}", route.channel, route.epoch));
        let execution = Arc::new(UserExecution {
            route,
            tab,
            action: action.into(),
            release_handoff: (action == "release_tab").then(Arc::default),
            opened_tab: (action == "open_tab").then(Arc::default),
            state: Mutex::new(ExecutionState::default()),
            done: tokio::sync::Notify::new(),
            clock: Mutex::new(WorkClock {
                work_end: tokio::time::Instant::now() + Duration::from_millis(work_ms),
                call_end: crate::call_context::CALL_DEADLINE
                    .try_with(|end| *end)
                    .unwrap_or_else(|_| {
                        tokio::time::Instant::now()
                            + Duration::from_millis(
                                work_ms + consents * crate::budgets::USER_CONSENT_MS,
                            )
                    }),
                parked: Duration::ZERO,
                park_left: Duration::from_millis(consents * crate::budgets::USER_CONSENT_MS),
                parking: None,
            }),
            clock_changed: tokio::sync::Notify::new(),
        });
        self.state().executions.insert(key, Arc::clone(&execution));
        if let Some(terminal) = crate::TerminalArbiter::current() {
            if let Some(handoff) = &execution.release_handoff {
                terminal.track_browser_release(Arc::clone(handoff));
            }
            if let Some(opened) = &execution.opened_tab {
                terminal.track_opened_tab(Arc::clone(opened));
            }
            let watch = Arc::clone(&execution);
            if !terminal.publish_or_close(Box::new(move || watch.stop())) {
                execution.stop();
            }
        }
        execution
    }

    pub(crate) fn synchronize(&self, connection: u64) {
        let mut state = self.state();
        if state.connection != Some(connection) {
            let ended_routes = std::mem::take(&mut state.ended_routes);
            let in_flight = std::mem::take(&mut state.in_flight);
            state.end_claims();
            let ended_claims = std::mem::take(&mut state.ended_claims);
            *state = State {
                connection: Some(connection),
                ended_routes,
                in_flight,
                ended_claims,
                ..State::default()
            };
        }
    }

    fn owned(&self, route: Route, tab: &str, connection: u64) -> Result<(), Value> {
        let state = self.state();
        if state.connection != Some(connection) {
            return Err(read_again(false));
        }
        if state.claim_owner(tab) != Some(route) {
            return Err(state.unclaimed(route, tab, "tab_not_claimed_by_route"));
        }
        Ok(())
    }

    fn snapshot(
        &self,
        route: Route,
        tab: &str,
        connection: u64,
        args: &Value,
    ) -> Result<Snapshot, Value> {
        let state = self.state();
        let snapshot = if let Some(id) = args.get("snapshot_id").and_then(Value::as_str) {
            state.snapshots.get(id)
        } else {
            let reference = args.get("ref").and_then(Value::as_str);
            state
                .snapshot_order
                .iter()
                .rev()
                .filter_map(|id| state.snapshots.get(id))
                .find(|snapshot| {
                    reference.is_some_and(|reference| snapshot.refs.contains_key(reference))
                })
        }
        .ok_or_else(|| refusal("snapshot_scope_mismatch"))?;
        if snapshot.route != route || snapshot.tab != tab || snapshot.connection != connection {
            return Err(refusal("snapshot_scope_mismatch"));
        }
        if let Some(reference) = args.get("ref").and_then(Value::as_str) {
            if !snapshot.refs.contains_key(reference) {
                // A filtered view may omit a previously shown ref, but it does
                // not refresh that ref across a person interaction or an observer gap.
                let shown = state
                    .snapshot_order
                    .iter()
                    .rev()
                    .filter_map(|id| state.snapshots.get(id))
                    .filter(|prior| {
                        snapshot.image.is_none()
                            && prior.route == route
                            && prior.tab == tab
                            && prior.connection == connection
                            && prior.document == snapshot.document
                            && prior.interaction == snapshot.interaction
                            && prior.observer_continuity == snapshot.observer_continuity
                    })
                    .find_map(|prior| prior.refs.get(reference))
                    .ok_or_else(|| refusal("ref_scope_mismatch"))?;
                let mut snapshot = snapshot.clone();
                snapshot.refs.insert(reference.into(), shown.clone());
                return Ok(snapshot);
            }
        }
        Ok(snapshot.clone())
    }

    /// The newest read (snapshot or screenshot) this route took of `tab` on
    /// this connection. A page scroll names no ref, so it acts under this
    /// read: it refuses if the person has used the page since.
    fn latest_read(&self, route: Route, tab: &str, connection: u64) -> Result<Snapshot, Value> {
        let state = self.state();
        state
            .snapshot_order
            .iter()
            .rev()
            .filter_map(|id| state.snapshots.get(id))
            .find(|snapshot| {
                snapshot.route == route && snapshot.tab == tab && snapshot.connection == connection
            })
            .cloned()
            .ok_or_else(|| {
                let mut reply = refusal("fresh_read_required");
                reply["remedy"] = json!("Take a snapshot of this tab first; a scroll acts only on a page read since the person last used it.");
                reply
            })
    }

    fn retain(&self, id: String, snapshot: Snapshot) {
        let mut state = self.state();
        if state.ended_routes.contains(&snapshot.route)
            || state.connection != Some(snapshot.connection)
        {
            return;
        }
        state.snapshot_order.push(id.clone());
        state.snapshots.insert(id, snapshot);
        while state.snapshot_order.len() > MAX_SNAPSHOTS {
            let old = state.snapshot_order.remove(0);
            state.snapshots.remove(&old);
        }
    }

    fn prior_refs(&self, snapshot: &Snapshot) -> PriorRefs {
        let state = self.state();
        let mut refs = PriorRefs::default();
        for previous in state
            .snapshot_order
            .iter()
            .rev()
            .filter_map(|id| state.snapshots.get(id))
        {
            if previous.route != snapshot.route
                || previous.tab != snapshot.tab
                || previous.connection != snapshot.connection
                || previous.document != snapshot.document
            {
                continue;
            }
            for (name, shown) in &previous.refs {
                refs.document(&shown.frame)
                    .entry(shown.identity.backend_node_id)
                    .or_insert_with(|| name.clone());
                refs.printed.insert(name.clone());
            }
            for (frame, elements) in previous.outline_refs.iter() {
                let names = refs.document(frame);
                for (backend, number) in elements {
                    names
                        .entry(*backend)
                        .or_insert_with(|| format!("e{number}"));
                }
            }
        }
        refs
    }

    fn covers(
        &self,
        agent: &str,
        origin: &str,
        severity: Severity,
        hazards: &BTreeSet<HazardClass>,
    ) -> bool {
        self.grants
            .covering_row(agent, origin, severity, hazards, self.grants.now_ms())
            .is_some_and(|row| {
                !matches!(
                    row.subject,
                    crate::browser_standing_grants::StandingSubject::AllSites
                )
            })
    }
}

fn opaque(prefix: &str) -> String {
    let mut bytes = [0; 16];
    getrandom::getrandom(&mut bytes).expect("user-browser handle entropy unavailable");
    format!(
        "{prefix}{}",
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    )
}

fn refusal(reason: &str) -> Value {
    let mut reply =
        json!({"browser":"user", "outcome":"refused", "reason":reason, "input_dispatched":false});
    if reason == "classification_changed" {
        reply["remedy"] = json!(crate::classification::CLASSIFICATION_CHANGED_REMEDY);
    }
    reply
}

/// The extension knows no tab under this handle, which says nothing about the
/// tab itself: a tab gets a new handle, or none, when its claim ends. `status`
/// lists only handed-over tabs, so a tab the agent opened needs another way back.
pub(crate) const UNKNOWN_TAB_REMEDY: &str = "This handle is no longer valid, but the tab may still be open. Call status: use claim_tab with the handle of a listed tab. A tab you opened with open_tab isn't listed once your claim on it has ended. Open its page again with open_tab, or ask the person to hand the tab over to you.";

fn type_field_refusal(record: &NonTypeClassificationRecord) -> Option<Value> {
    let reason_code = crate::classification::type_field_reason(record)?;
    let input_type = record.effective_input_type.as_deref().unwrap_or("none");
    Some(json!({
        "browser":"user", "outcome":"refused", "input_dispatched":false,
        "detail":{"field":"ref","reason_code":reason_code},
        "remedy":crate::classification::type_field_remedy(reason_code, input_type, true)
    }))
}

fn classification_failure(
    step: &str,
    frame_url: &str,
    node_resolved: Option<bool>,
    cause: &str,
) -> Value {
    // Derive URL details only through the fixed scheme allowlist, so private
    // paths and query values cannot enter the diagnostic. The step label and
    // classifier facts describe structure rather than page content.
    let scheme = match frame_url.split_once(':').map(|(scheme, _)| scheme) {
        Some("http") => "http",
        Some("https") => "https",
        Some("about") => "about",
        Some("blob") => "blob",
        Some("data") => "data",
        Some("file") => "file",
        _ => "other",
    };
    let resolved = node_resolved.map_or("unknown", |found| if found { "yes" } else { "no" });
    let problem =
        format!("frame_url_scheme={scheme}; node_resolved_in_capture={resolved}; cause={cause}");
    let mut reply = refusal("classification_unavailable");
    reply["detail"] = json!({"step":step,"problem":problem});
    // The step and cause above are for us; the agent gets what they mean.
    let advice = if node_resolved != Some(false) {
        "It couldn't be checked what this element does, so no further input was sent. Take a new snapshot once the page has loaded, and use a ref from it. If it's refused again, ask the person to do this step."
    } else if step == CLICK_HIT_CLASSIFICATION_STEP {
        "What lies at the click position isn't part of the page as Chrome lists it, so no further input was sent. Take a new snapshot and choose a ref with a visible surface, such as the label of a styled checkbox."
    } else {
        "The page changed, and this element isn't on it any more. No further input was sent. Take a new snapshot and use a ref from it. The old ref won't work again."
    };
    reply["remedy"] = json!(advice);
    reply
}

fn classify_frame_capture<'a>(
    capture: Option<&'a Value>,
    identity: &BackendNodeIdentity,
    frame: &FrameDocument,
    epoch: u64,
    step: &str,
) -> Result<
    (
        &'a serde_json::Map<String, Value>,
        NonTypeClassificationRecord,
    ),
    Value,
> {
    let resolved = capture
        .and_then(|capture| capture["nodes"].as_array())
        .map(|nodes| {
            nodes
                .iter()
                .any(|node| node["backendNodeId"].as_u64() == Some(identity.backend_node_id))
        });
    let fail = |cause: &str| classification_failure(step, &frame.url, resolved, cause);
    let dom = capture
        .and_then(Value::as_object)
        .ok_or_else(|| fail("flattened_document_result_missing"))?;
    let record = classify_flattened_document(dom, identity, epoch, &frame.origin)
        .map_err(|cause| fail(&cause.to_string()))?;
    Ok((dom, record))
}

#[derive(Clone, Copy)]
enum InputCheck {
    PreDispatch,
    PostFocus,
    PreInsertion,
}

impl InputCheck {
    fn name(self) -> &'static str {
        match self {
            Self::PreDispatch => "pre-dispatch",
            Self::PostFocus => "post-focus",
            Self::PreInsertion => "pre-insertion",
        }
    }
}

/// Every name `classification_changed` can report in `detail.changed_fields`.
/// The result schema closes the field over this set, so a renamed or added
/// record field that isn't listed here is withheld rather than sent.
pub(crate) const CLASSIFICATION_FIELD_NAMES: &[&str] = &[
    "schema",
    "node_identity",
    "activation_target_identity",
    "document_epoch",
    "target_kind",
    "effective_input_type",
    "activation_invokes_form_submit",
    "form_owner",
    "current_top_level_origin",
    "activation_destination_origin",
    "target_autocomplete_tokens",
    "target_password",
    "associated_form_controls",
    "required_tier",
    "credential",
    "financial",
];

fn classification_changed(
    expected: &NonTypeClassificationRecord,
    observed: &NonTypeClassificationRecord,
    check: InputCheck,
) -> Value {
    let mut changed_fields = Vec::new();
    // Match PartialEq's closed authorization fields, excluding login hints.
    // Return only field names: origins, identities and DOM metadata stay private.
    macro_rules! compare {
        ($($field:ident),+ $(,)?) => {
            $(if expected.$field != observed.$field {
                changed_fields.push(stringify!($field));
            })+
        };
    }
    compare!(
        schema,
        node_identity,
        activation_target_identity,
        document_epoch,
        target_kind,
        effective_input_type,
        activation_invokes_form_submit,
        form_owner,
        current_top_level_origin,
        activation_destination_origin,
        target_autocomplete_tokens,
        target_password,
        associated_form_controls,
        required_tier,
        credential,
        financial,
    );
    let mut reply = refusal("classification_changed");
    reply["detail"] = json!({"check":check.name(),"changed_fields":changed_fields});
    reply
}

/// A reply from a current extension that still could not be decoded. It stays
/// fail-closed, but names the decoding `step` and, when serde reports one, the
/// field, so the next contract drift is diagnosable from the refusal alone.
/// serde's full message is never relayed: an "invalid type" message quotes the
/// offending value, which can be page content. Field names come from the
/// extension's own reply keys, and anything that does not look like one is
/// dropped.
fn protocol_error(step: &str, error: Option<&serde_json::Error>) -> Value {
    let mut reply = refusal("protocol_error");
    let mut detail = json!({"step":step});
    if let Some(error) = error {
        let message = error.to_string();
        let (problem, field) = if let Some(rest) = message.strip_prefix("missing field `") {
            ("missing_field", rest.split('`').next())
        } else if let Some(rest) = message.strip_prefix("unknown field `") {
            ("unknown_field", rest.split('`').next())
        } else {
            ("wrong_type", None)
        };
        detail["problem"] = json!(problem);
        if let Some(field) = field.filter(|field| {
            !field.is_empty()
                && field.len() <= 64
                && field.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }) {
            detail["field"] = json!(field);
        }
    }
    reply["detail"] = detail;
    reply
}

/// [`protocol_error`] for a reply value that is present but not the expected
/// type, at a named field of a named step.
fn protocol_field_error(step: &str, field: &str) -> Value {
    let mut reply = protocol_error(step, None);
    reply["detail"]["field"] = json!(field);
    reply["detail"]["problem"] = json!("wrong_type");
    reply
}

/// Decode an extension reply as `T`, refusing with [`protocol_error`] for
/// `step` when it does not match.
fn decode<T: serde::de::DeserializeOwned>(step: &str, raw: Value) -> Result<T, Value> {
    serde_json::from_value(raw).map_err(|error| protocol_error(step, Some(&error)))
}

fn read_again(input_dispatched: bool) -> Value {
    let mut reply = refusal("state_changed_by_person");
    reply["remedy"] = json!("The page changed, or the person used it, after your last read. Take a new snapshot and act on what it shows now.");
    reply["input_dispatched"] = json!(input_dispatched);
    reply
}

/// The trusted page events the extension's observer (`extension/sentinel.js`)
/// counts as a person's input. A cause code names one of these.
const OBSERVED_INPUT_EVENTS: [&str; 14] = [
    "pointerdown",
    "pointerup",
    "mousedown",
    "mouseup",
    "click",
    "dblclick",
    "keydown",
    "keypress",
    "keyup",
    "beforeinput",
    "input",
    "wheel",
    "touchstart",
    "touchend",
];

/// The extension's code for why a tab's interaction epoch last moved, kept
/// only when it is in the extension's closed vocabulary:
/// `input.<event>.<main|subframe>` for a person's input event in the main
/// frame or a child frame, or `navigation.main` for a main-frame navigation
/// the agent did not start. `navigation.subframe` is also accepted, though
/// the extension no longer counts child-frame navigations. Any other string
/// becomes `unrecognized`, so no page-supplied text can reach a reply.
fn recognized_cause(code: Option<String>) -> Option<String> {
    let code = code?;
    let known = match code.split('.').collect::<Vec<_>>().as_slice() {
        ["input", event, "main" | "subframe"] => OBSERVED_INPUT_EVENTS.contains(event),
        ["navigation", "main" | "subframe"] => true,
        _ => false,
    };
    Some(if known { code } else { "unrecognized".into() })
}

/// [`read_again`] when the tab's interaction epoch moved since the read,
/// naming in `detail` the extension's code for the last thing that moved it
/// (`unknown` when the extension gave none).
fn epoch_moved(input_dispatched: bool, cause: Option<&str>) -> Value {
    let mut reply = read_again(input_dispatched);
    reply["detail"] = json!({"check":"interaction_epoch","cause":cause.unwrap_or("unknown")});
    reply
}

/// [`read_again`] when the tab's committed document differs from the one the
/// read saw, naming in `detail` which parts of its identity changed. Only
/// booleans are reported, never the URLs or ids themselves.
fn document_moved(
    input_dispatched: bool,
    before: &CommittedDocument,
    after: &CommittedDocument,
) -> Value {
    let mut reply = read_again(input_dispatched);
    reply["detail"] = json!({
        "check":"committed_document",
        "history_entry_changed":before.entry_id != after.entry_id,
        "history_index_changed":before.current_index != after.current_index,
        "history_length_changed":before.history.len() != after.history.len(),
        "url_changed":before.url != after.url,
        "loader_changed":before.loader_id != after.loader_id,
    });
    reply
}

fn invalid(field: &str, reason: &str) -> Value {
    json!({"browser":"user", "outcome":"invalid_request", "detail":{"field":field,"reason_code":reason}, "input_dispatched":false})
}

/// An unanswered user-browser site card chooses `deny`.
const SITE_DENY: &str = "deny";

/// A legacy card fixture asking the person whether the agent may use their own
/// signed-in Chrome on `origin`, at severity `tier` with `hazards`. "Always
/// on this site" is offered only when `standing`: this route's agent may hold
/// standing grants and the grant store can record one.
///
/// `GrantCardRequest::user_browser_site` builds the params sent to Cingulate.
/// The agent and the standing grant use the elicitation id Cingulate returns.
#[cfg(test)]
pub(crate) fn site_question(
    origin: &str,
    tier: u8,
    hazards: &BTreeSet<HazardClass>,
    standing: bool,
) -> Value {
    let mut choices = crate::management::offered_browser_grant_choices(
        &[origin.into()],
        hazards,
        Severity::new(tier, false, false),
        standing,
    );
    choices.retain(|choice| {
        matches!(
            choice,
            crate::management::BrowserGrantChoice::SiteThirtyMinutes
                | crate::management::BrowserGrantChoice::OriginAlways
        )
    });
    site_question_with_choices(origin, tier, hazards, &choices, false)
}

#[cfg(test)]
pub(crate) fn site_question_with_choices(
    origin: &str,
    tier: u8,
    hazards: &BTreeSet<HazardClass>,
    choices: &[crate::management::BrowserGrantChoice],
    all_sites: bool,
) -> Value {
    use crate::consent_card::*;
    let tier = site_grant_tier(tier);
    let hazard_names: Vec<&str> = hazards.iter().map(|hazard| hazard.as_str()).collect();
    let hazard_detail = site_hazard_detail(tier, hazards);
    let mut facts = vec![
        Fact::new("Browser", "Your own Chrome, signed in as you"),
        Fact::new("Site", origin),
        Fact::new(
            "Can",
            crate::management::browser_grant_capabilities(tier, false).trim_end_matches('.'),
        ),
    ];
    if !hazard_names.is_empty() {
        facts.push(Fact::new(
            "Includes",
            hazard_names
                .iter()
                .map(|name| site_hazard_words(name))
                .collect::<Vec<_>>()
                .join("; "),
        ));
    }
    let host = crate::login_import::origin_host(origin).unwrap_or_else(|| origin.into());
    let scope = crate::browser_standing_grants::domain_scope(origin).map_or_else(
        || host.clone(),
        |domain| format!("{domain} and its subdomains"),
    );
    let options = choices
        .iter()
        .filter(|choice| all_sites || !choice.all_sites())
        .map(|choice| {
            let option = crate::management::browser_grant_option(
                *choice,
                &[
                    if *choice == crate::management::BrowserGrantChoice::SiteThirtyMinutes {
                        host.clone()
                    } else {
                        scope.clone()
                    },
                ],
                Severity::new(tier, false, false),
            );
            if let Some(detail) = &hazard_detail {
                option.with_detail(detail)
            } else {
                option
            }
        })
        .collect();
    ConsentCard {
        title: "Allow access in your Chrome".into(),
        prompt: format!("Allow use of {origin} in your Chrome?"),
        target: Target {
            kind: TargetKind::Site,
            label: origin.into(),
        },
        facts,
        grants: options,
        decline: ConsentOption::decline(SITE_DENY, "Don't allow"),
        expires_in: CONSENT_DEADLINE,
        material_damage: true,
        late_execution: LateExecution::Execute,
        urgency: Urgency::High,
        scope: Scope::new()
            .with("browser", "user")
            .with("origins", json!([origin]))
            .with("severity_tier", tier)
            .with("hazards", json!(hazard_names)),
    }
    .render()
}

/// The option's main line when the card carries hazards: the ceiling's own
/// words plus the sensitive forms, so the person sees them without opening
/// Details. A lasting-changes card keeps saying lasting changes.
#[cfg(test)]
fn site_hazard_detail(tier: u8, hazards: &BTreeSet<HazardClass>) -> Option<String> {
    let sensitive_forms = match (
        hazards.contains(&HazardClass::CredentialFormSubmit),
        hazards.contains(&HazardClass::FinancialFormSubmit),
    ) {
        (true, true) => Some("sign-in and payment forms"),
        (true, false) => Some("sign-in forms"),
        (false, true) => Some("payment forms"),
        (false, false) => None,
    };
    let unverified_forms = hazards
        .contains(&HazardClass::UnverifiedFormContents)
        .then_some("forms it can't fully check");
    let forms = [sensitive_forms, unverified_forms]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    let reach = if tier >= authorization::MUTATE_DURABLE {
        "Up to making lasting changes"
    } else if sensitive_forms.is_some() {
        "Up to filling in and submitting forms"
    } else {
        "Up to filling in forms"
    };
    (!forms.is_empty()).then(|| format!("{reach}, including {}.", forms.join(" and ")))
}

#[cfg(test)]
fn site_hazard_words(hazard: &str) -> &'static str {
    match hazard {
        "credential_form_submit" => "submitting sign-in forms",
        "financial_form_submit" => "submitting payment forms",
        "unverified_form_contents" => "submitting forms it can't fully check",
        _ => "other sensitive actions",
    }
}

/// A legacy card offered reversible changes even when a read raised the card.
pub(crate) fn site_grant_tier(tier: u8) -> u8 {
    tier.max(authorization::MUTATE_REVERSIBLE)
}

/// The refusal when the site card ended without an answer, or could not be
/// raised. The reason stays `consent_unavailable` whatever the ending; when no
/// card could be raised at all, `detail.reason` names why, as the other
/// flows' `consent_unavailable` replies do, and the remedy says what the
/// caller can change.
fn consent_unavailable(ending: &Ending) -> Value {
    let mut reply = refusal("consent_unavailable");
    if let Ending::NoCard(why) = ending {
        if let Some(reason) = why.reason() {
            reply["detail"] = json!({ "reason": reason });
        }
        if let Some(remedy) = why.remedy() {
            reply["remedy"] = json!(remedy);
        }
    }
    reply
}

/// The site cards that calls in this process are holding, with a count for
/// calls that joined the same request.
///
/// A holder applies its own answer. After detachment, the session drain stores
/// durable answers using the authority retained with the card.
#[derive(Default)]
pub(crate) struct SiteCardHolders(Mutex<BTreeMap<String, usize>>);

impl SiteCardHolders {
    fn holds(&self, id: &str) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(id)
    }
}

/// One call raising or holding a site card, counted in [`SiteCardHolders`]
/// until it is dropped, however the call ends.
struct SiteCardHold<'a> {
    holders: &'a SiteCardHolders,
    id: String,
}

impl<'a> SiteCardHold<'a> {
    fn enter(holders: &'a SiteCardHolders, id: &str) -> Self {
        *holders
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(id.to_string())
            .or_default() += 1;
        Self {
            holders,
            id: id.to_string(),
        }
    }

    fn is_last(&self) -> bool {
        self.holders
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&self.id)
            == Some(&1)
    }
}

impl Drop for SiteCardHold<'_> {
    fn drop(&mut self) {
        let mut held = self
            .holders
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = held.get_mut(&self.id) {
            *count -= 1;
            if *count == 0 {
                held.remove(&self.id);
            }
        }
    }
}

/// Calls still waiting on a site card store their own answers. For answers that
/// arrive after the wait ends, ConsentDrain uses the card's retained holder,
/// site and severity, not the action requested by the call reading the answer feed.
struct SiteCardEffects {
    holders: Arc<SiteCardHolders>,
    management: std::sync::Weak<crate::management::ManagementPlane>,
    desk: std::sync::Weak<crate::cingulate_client::desk::ConsentDesk>,
}

impl ConsentEffects for SiteCardEffects {
    fn has_pending(&self, card: &RaisedCard) -> bool {
        card.lifecycle.deferred_use || self.holders.holds(&card.elicitation_id)
    }

    fn apply(
        &self,
        card: &RaisedCard,
        record: &Record,
        ending: &Ending,
    ) -> Result<AppliedSettlement, ApplyFailed> {
        if self.holders.holds(&card.elicitation_id) {
            return Err(ApplyFailed(
                "the held site call has not stored its answer yet".into(),
            ));
        }
        let applied = if matches!(ending, Ending::Granted { .. }) {
            let management = self
                .management
                .upgrade()
                .ok_or_else(|| ApplyFailed("grant store is unavailable".into()))?;
            let desk = self
                .desk
                .upgrade()
                .ok_or_else(|| ApplyFailed("consent registry is unavailable".into()))?;
            desk.settle_website(card, record, management.agent_grants(), true)
                .map_err(ApplyFailed)?
        } else {
            false
        };
        Ok(AppliedSettlement {
            effect: if applied {
                Apply::Applied
            } else {
                Apply::NoRecord
            },
            completion: None,
        })
    }
}

/// Register the site card's drain adapter with the session drain.
pub(crate) fn register(planes: &Planes) {
    planes.consent_drain.register(
        CardKind::UserBrowserSite,
        Arc::new(SiteCardEffects {
            holders: Arc::clone(&planes.user_browser_cards),
            management: Arc::downgrade(&planes.management),
            desk: Arc::downgrade(&planes.consent),
        }),
    );
}

fn origin(url: &str) -> Result<String, Value> {
    canonical_origin_from_url(url).ok_or_else(|| refusal("ungrantable_origin"))
}

async fn invoke(
    bridge: &UserBrowserBridge,
    route: Route,
    cancel: &CancelHandle,
    action: &str,
    mut command: Value,
    connection: Option<u64>,
) -> Result<(Value, Option<bool>), Value> {
    command["version"] = json!(2);
    command["action"] = json!(action);
    let (minimum_revision, required_revision) = revision::needed(&command);
    let outcome = bridge
        .invoke_on_connection(route, command, cancel.clone(), connection)
        .await;
    decode_invocation(action, minimum_revision, required_revision, outcome)
}

fn decode_invocation(
    action: &str,
    minimum_revision: u64,
    required_revision: u64,
    outcome: ActionOutcome,
) -> Result<(Value, Option<bool>), Value> {
    let compatible = |revision: Option<u64>| {
        revision.is_some_and(|revision| (minimum_revision..=EXTENSION_REVISION).contains(&revision))
    };
    if let Some(found) = outcome.attachment_revision_mismatch {
        let mut reply = extension_revision_mismatch(found, Some(false), required_revision);
        reply["outcome"] = serde_json::to_value(outcome.terminal).expect("terminal serializes");
        return Err(reply);
    }
    if outcome.terminal == Terminal::Completed {
        let mut result = outcome.result.ok_or_else(|| {
            let mut reply = protocol_error("reply", None);
            reply["input_dispatched"] = json!(outcome.input_dispatched);
            reply
        })?;
        // Check the revision before any decoding, so an extension speaking
        // another contract is named as such rather than surfacing as
        // whichever field it happens to lack. Remove it here so the per-action
        // reply types, which deny unknown fields, never see it.
        let revision = result
            .as_object_mut()
            .and_then(|fields| fields.remove("extension_revision"))
            .and_then(|revision| revision.as_u64());
        if !compatible(revision) {
            return Err(extension_revision_mismatch(
                revision,
                outcome.input_dispatched,
                required_revision,
            ));
        }
        // The checks that ask for a status read the revision from its reply.
        if action == "status" {
            result["extension_revision"] = json!(revision);
        }
        return Ok((result, outcome.input_dispatched));
    }
    // A current extension encodes every refusal as JSON carrying its
    // revision, so a refusal without one (or with another) comes from an
    // extension speaking another contract, whose reason cannot be trusted.
    if let Some(reason) = &outcome.extension_reason {
        let revision = serde_json::from_str::<Value>(reason)
            .ok()
            .and_then(|detail| detail.get("extension_revision").and_then(Value::as_u64));
        if !compatible(revision) {
            let mut reply =
                extension_revision_mismatch(revision, outcome.input_dispatched, required_revision);
            reply["outcome"] = serde_json::to_value(outcome.terminal).expect("terminal serializes");
            return Err(reply);
        }
    }
    let mut reply = refusal(
        outcome
            .extension_reason
            .as_deref()
            .unwrap_or("bridge_refused"),
    );
    reply["outcome"] = serde_json::to_value(outcome.terminal).expect("terminal serializes");
    reply["input_dispatched"] = json!(outcome.input_dispatched);
    if let Some(reason) = outcome.reason {
        reply["reason"] = serde_json::to_value(reason).expect("reason serializes");
    }
    if let Some(reason) = outcome.extension_reason {
        // The extension encodes its machine reason and human remedy as JSON
        // inside the bridge's refusal string. Do not expose that envelope as a
        // machine code or copy arbitrary diagnostic/page fields into the reply.
        match serde_json::from_str::<Value>(&reason) {
            Ok(detail) if detail["reason"].as_str().is_some() => {
                reply["reason"] = detail["reason"].clone();
                // What stopped the call, as one word. Only words from our own
                // closed list pass, so no page text can.
                if let Some(word) = detail["cancel_cause"]
                    .as_str()
                    .filter(|word| refusal_text::cancel_causes().contains(word))
                {
                    reply["detail"] = json!({ "cancel_cause": word });
                }
                // Older copies of the extension sent "read again" for
                // every refusal without a remedy, which tells an agent nothing.
                let remedy = detail["remedy"]
                    .as_str()
                    .filter(|remedy| *remedy != "read again")
                    .map(str::to_owned)
                    .or_else(|| refusal_text::text(reply.as_object()?));
                if let Some(remedy) = remedy {
                    reply["remedy"] = json!(remedy);
                }
                if reply["reason"] == "observer_unavailable" {
                    if let Ok(problem) = serde_json::from_value(detail["observer_problem"].clone())
                    {
                        reply["remedy"] = observer::unavailable(Some(problem))["remedy"].clone();
                    }
                }
                if reply["reason"] == "cdp_error" || reply["reason"] == "extension_error" {
                    if let Some(detail) = command_error(&detail["command_error"]) {
                        reply["detail"] = detail;
                    }
                }
                extension_frame::note(&detail);
                if detail["tab_left_open"] == true {
                    opened_tab::set(opened_tab::Stage::LeftOpen);
                }
                if navigation_guard::is_blocked(&reply) {
                    navigation_guard::blocked_reply(&mut reply, &detail)?;
                }
            }
            _ => reply["reason"] = json!(reason),
        }
    }
    if let Some(remedy) = outcome
        .remedy
        .filter(|_| reply["reason"] != "tab_release_unconfirmed")
    {
        let why = reply["remedy"]
            .as_str()
            .filter(|_| reply["reason"] == "observer_unavailable");
        reply["remedy"] =
            json!(why.map_or_else(|| remedy.to_string(), |why| format!("{remedy} {why}")));
    }
    if reply["reason"] == "unknown_tab" {
        reply["remedy"] = json!(UNKNOWN_TAB_REMEDY);
    }
    Err(reply)
}

struct Plan {
    results: Vec<Value>,
    interaction: u64,
    interaction_cause: Option<String>,
    observer_available: bool,
    observer_problem: Option<observer::Problem>,
    error_page: Option<error_page::Cause>,
    observer_continuity: u64,
    popup: bool,
    download: Option<DownloadStarted>,
    frame_mappings: Vec<FrameMapping>,
    navigation_settled: bool,
}

#[allow(clippy::too_many_arguments)]
async fn plan(
    bridge: &UserBrowserBridge,
    route: Route,
    tab: &str,
    connection: u64,
    interaction: Option<u64>,
    cancel: &CancelHandle,
    commands: Vec<Value>,
    scroll_is_input: bool,
    navigation_policy: Option<&navigation_guard::Policy>,
) -> Result<Plan, Value> {
    if !crate::grant_enforcement::commit_current() {
        return Err(refusal("grant_revoked"));
    }
    let count = commands.len();
    let methods: Vec<String> = commands
        .iter()
        .map(|command| command["method"].as_str().unwrap_or_default().to_owned())
        .collect();
    let input_commands: Vec<bool> = commands
        .iter()
        .map(|command| {
            command["method"].as_str().is_some_and(|method| {
                method.starts_with("Input.")
                    || method == "DOM.focus"
                    || method == "Runtime.callFunctionOn"
                    || method == input::NATIVE_SELECT_METHOD
                    || method == typing::PREPARE_TYPE_CLEAR_METHOD
                    // A click scrolls its target into view only to measure
                    // it, before any input. For a scroll action, scrolling
                    // is the action itself, so once Chrome has done it the
                    // call has had its effect.
                    || (scroll_is_input && method == "DOM.scrollIntoViewIfNeeded")
            })
        })
        .collect();
    let mut command = json!({"tab":tab,"commands":commands});
    if let Some(policy) = navigation_policy {
        command["navigation_guard"] = json!(policy);
    }
    let observer_continuity = EXECUTION
        .try_with(|execution| {
            execution
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .observer_continuity
        })
        .ok()
        .flatten();
    if let Some(continuity) = observer_continuity {
        command["observer_continuity"] = json!(continuity);
    }
    if let Some(epoch) = interaction {
        command["interaction_epoch"] = json!(epoch);
    }
    focus_hold::mark(&mut command);
    extension_frame::mark(&mut command);
    let (raw, input_acknowledged) = invoke(bridge, route, cancel, "cdp", command, Some(connection))
        .await
        .map_err(|reply| {
            focus_hold::forget();
            match navigation_policy {
                Some(policy) => policy.explain_block(reply),
                None => reply,
            }
        })?;
    // Only the extension's final reply can confirm that no input was sent.
    // Without that, a plan with input may have reached the page.
    let unproven = input_acknowledged != Some(false);
    let maybe_sent = unproven && input_commands.contains(&true);
    let reply: PlanReply =
        decode("cdp_reply", raw).map_err(|reply| prior_input(reply, maybe_sent))?;
    if reply.popup_activated_briefly {
        let _ = POPUP_SEEN.try_with(|seen| seen.set(true));
    }
    embedded_blocks::note(reply.embedded_blocked, reply.embedded_blocked_more)
        .map_err(|reply| prior_input(reply, maybe_sent))?;
    let mut results = Vec::new();
    if reply.results.len() > count {
        return Err(prior_input(
            protocol_field_error("cdp_reply", "results"),
            maybe_sent,
        ));
    }
    let mut dispatched = false;
    for (index, result) in reply.results.into_iter().enumerate() {
        match result {
            CommandResult::Result(success) => {
                dispatched |= input_commands[index];
                results.push(success.result);
            }
            CommandResult::Error(failure) => {
                // Chrome can answer with an error although the page already got
                // the input, for example when the tab closes in between.
                dispatched |=
                    unproven && input_commands[index] && !failure.error.is_about_a_missing_node();
                let mut refusal = refusal("cdp_error");
                refusal["detail"] = cdp_error_detail(&methods[index], failure.error);
                refusal["input_dispatched"] = json!(dispatched);
                refusal["remedy"] = json!(CDP_ERROR_REMEDY);
                return Err(refusal);
            }
        }
    }
    dispatched |= maybe_sent && results.len() != count;
    if reply.tab != tab
        || reply.connection_epoch != connection
        || bridge.connected_epoch() != Some(connection)
    {
        return Err(read_again(dispatched));
    }
    let navigates = methods.iter().any(|method| method == "Page.navigate");
    if !navigates && interaction.is_some() {
        observer::require(
            reply.observer_available,
            reply.observer_continuity,
            observer_continuity,
            reply.observer_problem,
        )
        .map_err(|reply| prior_input(reply, dispatched))?;
    }
    let interaction_cause = recognized_cause(reply.interaction_cause);
    if !navigates && interaction.is_some_and(|expected| expected != reply.interaction_epoch) {
        return Err(epoch_moved(dispatched, interaction_cause.as_deref()));
    }
    if results.len() != count {
        return Err(prior_input(
            protocol_field_error("cdp_reply", "results"),
            dispatched,
        ));
    }
    Ok(Plan {
        results,
        interaction: reply.interaction_epoch,
        interaction_cause,
        observer_available: reply.observer_available,
        observer_problem: reply.observer_problem,
        error_page: reply.error_page,
        observer_continuity: reply.observer_continuity,
        popup: reply.popup_activated_briefly,
        download: reply.download,
        frame_mappings: reply.frame_mappings,
        navigation_settled: reply.navigation_settled,
    })
}

fn command(method: &str, params: Value) -> Value {
    json!({"method":method,"params":params})
}

fn scope_commands(frame: &FrameDocument, mut commands: Vec<Value>) -> Vec<Value> {
    for command in &mut commands {
        command["frame_id"] = json!(frame.frame_id);
        command["loader_id"] = json!(frame.loader_id);
        command["session_id"] = json!(frame.session_id);
    }
    commands
}

pub(crate) const CDP_ERROR_REMEDY: &str = "Take a fresh snapshot, then try again. If Chrome rejects it again, don't keep repeating it: try another way, or tell the person.";

/// The flattened DOM read used to classify and re-verify input targets.
/// Chrome refuses `DOM.getFlattenedDocument` with "DOM agent hasn't been
/// enabled" unless `DOM.enable` ran earlier on the same debugger attachment,
/// and the extension attaches afresh for every plan and detaches after it. So
/// every plan that reads the flattened DOM enables the DOM agent first; the
/// document is the plan's last result.
fn flattened_document() -> Vec<Value> {
    vec![
        command("DOM.enable", json!({})),
        command(
            "DOM.getFlattenedDocument",
            json!({"depth":-1,"pierce":true}),
        ),
    ]
}

struct Document {
    committed: CommittedDocument,
    frames: Vec<FrameDocument>,
    frame_coverage_complete: bool,
    interaction: u64,
    interaction_cause: Option<String>,
    observer_available: bool,
    observer_problem: Option<observer::Problem>,
    error_page: Option<error_page::ErrorPage>,
    observer_continuity: u64,
    unreadable_frames: BTreeMap<String, FrameReadFailure>,
}

impl Document {
    /// An error page has no observer and never will, so say what the tab shows
    /// instead of suggesting another read of it.
    fn check_observer(&self, continuity: Option<u64>) -> Result<(), Value> {
        if let Some(error_page) = &self.error_page {
            return Err(error_page.refusal());
        }
        observer::require(
            self.observer_available,
            self.observer_continuity,
            continuity,
            self.observer_problem,
        )
    }
}

async fn document(
    bridge: &UserBrowserBridge,
    route: Route,
    tab: &str,
    connection: u64,
    cancel: &CancelHandle,
) -> Result<Document, Value> {
    let plan = plan(
        bridge,
        route,
        tab,
        connection,
        None,
        cancel,
        vec![
            command("Page.getNavigationHistory", json!({})),
            command("Page.getFrameTree", json!({})),
        ],
        false,
        None,
    )
    .await?;
    let history = plan.results[0]
        .as_object()
        .ok_or_else(|| protocol_error("navigation_history", None))?;
    let tree = plan.results[1]
        .as_object()
        .ok_or_else(|| protocol_error("frame_tree", None))?;
    let committed = crate::browser::navigation::committed_document_from(history, tree)
        .ok_or_else(|| refusal("document_not_ready"))?;
    let mut frames = Vec::new();
    let mut frame_count = 0;
    let mut unreadable_frames = BTreeMap::new();
    collect_frames(
        &plan.results[1]["frameTree"],
        &plan.frame_mappings,
        &mut frames,
        0,
        &mut frame_count,
        &mut unreadable_frames,
    )?;
    Ok(Document {
        committed,
        frames,
        frame_coverage_complete: tree.get("frame_coverage_complete").and_then(Value::as_bool)
            == Some(true),
        interaction: plan.interaction,
        interaction_cause: plan.interaction_cause,
        observer_available: plan.observer_available,
        observer_problem: plan.observer_problem,
        error_page: error_page::ErrorPage::from_tree(&plan.results[1], plan.error_page),
        observer_continuity: plan.observer_continuity,
        unreadable_frames,
    })
}

fn collect_frames(
    tree: &Value,
    mappings: &[FrameMapping],
    frames: &mut Vec<FrameDocument>,
    depth: usize,
    count: &mut usize,
    unreadable: &mut BTreeMap<String, FrameReadFailure>,
) -> Result<(), Value> {
    if depth > 64 || *count >= 256 {
        return Err(refusal("frame_limit"));
    }
    *count += 1;
    let frame = &tree["frame"];
    let text = |field: &str| {
        frame[field]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| protocol_field_error("frame_tree", field))
    };
    let url = text("url")?;
    let id = text("id")?;
    let loader = text("loaderId")?;
    let matching: Vec<_> = mappings
        .iter()
        .filter(|mapping| mapping.frame_id == id)
        .collect();
    let mapping = (matching.len() == 1).then(|| matching[0]);
    let parent_id =
        (depth != 0).then(|| frame["parentId"].as_str().unwrap_or("embedded").to_owned());
    let reason = mapping
        .and_then(|mapping| mapping.unreadable_reason)
        .or_else(|| {
            if matching.len() > 1 {
                Some(FrameReadFailure::Ambiguous)
            } else if mapping.is_none_or(|mapping| {
                mapping.url != url
                    || mapping.loader_id != loader
                    || mapping.parent_id != parent_id
                    || mapping.session_id.is_empty()
                    || (depth == 0 && mapping.web_navigation_frame_id != Some(0))
                    || mapping.document_id.as_ref().is_some_and(String::is_empty)
            }) {
                Some(FrameReadFailure::Stale)
            } else {
                None
            }
        });
    if let Some(reason) = reason {
        unreadable.insert(id.clone(), reason);
    }
    // The only origins a frame at this URL can have: the URL's own, the
    // parent's for a blank or srcdoc frame, or an opaque one ("null").
    let url_origin = if matches!(url.as_str(), "about:blank" | "about:srcdoc") {
        parent_id
            .as_ref()
            .and_then(|id| frames.iter().find(|frame| &frame.frame_id == id))
            .map(|frame| frame.origin.clone())
            .unwrap_or_else(|| "null".into())
    } else {
        origin(&url).unwrap_or_else(|_| "null".into())
    };
    // `securityOrigin` comes from the page's renderer. It can show that a
    // sandboxed document is opaque, but a compromised renderer could also name
    // a site the person approved. Treat any other origin as opaque: no site
    // approval matches "null", so the frame is hidden and the page still reads.
    let frame_origin = match frame["securityOrigin"].as_str().map(origin) {
        None => url_origin,
        Some(Ok(reported)) if reported == url_origin => url_origin,
        Some(_) => "null".into(),
    };
    frames.push(FrameDocument {
        network: crate::browser::document_network::DocumentNetwork {
            remote_ip_address: mapping
                .filter(|mapping| reason.is_none() && mapping.document_id.is_some())
                .and_then(|mapping| mapping.remote_ip_address.as_deref())
                .and_then(crate::browser::document_network::peer_address),
            private_origin_seen: false,
        },
        navigation_revision: 0,
        frame_id: id,
        parent_id,
        session_id: mapping.map_or_else(|| "root".into(), |mapping| mapping.session_id.clone()),
        loader_id: loader,
        origin: frame_origin,
        url,
    });
    if let Some(children) = tree["childFrames"].as_array() {
        for child in children {
            collect_frames(child, mappings, frames, depth + 1, count, unreadable)?;
        }
    }
    Ok(())
}

/// `request` is the inbound call (channel, epoch, corr): its cancellation and
/// its consent liveness. `route` keys this call's claims, snapshots, refs,
/// quarantine and extension bookkeeping; admitted head routes and their runs
/// use the head's oldest tools route (see `codemode::user_browser_route`).
pub(crate) async fn serve(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    writer: &mpsc::Sender<Frame>,
    request: (u16, u32, u64),
    route: Route,
    action: &str,
    args: &Value,
) -> Value {
    let Some(budget) = crate::budgets::user_browser_call(action, args) else {
        return static_refusal(invalid("action", "unsupported_value"));
    };
    let _work = planes.user_browser.target().begin_work(route);
    let Some(permits) = planes.user_browser.target().workers.try_call() else {
        return static_refusal(
            json!({"browser":"user","outcome":"blocking_capacity_exhausted",
            "detail":{"dispatched":false,"step":"queue"}}),
        );
    };
    if let Some(connection) = planes.user_browser.connected_epoch() {
        planes.user_browser.target().synchronize(connection);
    }
    let execution = planes
        .user_browser
        .target()
        .execution(route, action, args, budget);
    let result = EXECUTION_PERMITS.scope(Arc::new(permits),
        EXECUTION.scope(Arc::clone(&execution), POPUP_SEEN.scope(Cell::new(false), async {
            tokio::select! {
                biased;
                _ = execution.expired() => None,
                reply = serve_scoped(planes, facts, writer, request, route, action, args) => Some(reply),
            }
        })),
    ).await;
    let mut reply = result.unwrap_or_else(|| {
        if let Some(terminal) = crate::TerminalArbiter::current() {
            terminal.stop(crate::TerminalCause::Deadline);
        }
        let dispatched = execution.release_handoff.as_ref().is_some_and(|handoff| handoff.abandon());
        static_refusal(json!({"outcome":"action_deadline_exceeded","detail":{"dispatched":dispatched,"step":"dispatch"}}))
    });
    opened_tab::finish(planes.user_browser.target(), &execution, &mut reply);
    reply
}

// Only mark a refusal at the point where it leaves the adapter. A refusal
// caught by an intermediate check says nothing about the final page reply.
fn static_refusal(reply: Value) -> Value {
    crate::grant_enforcement::reply_release::static_refusal();
    reply
}

fn provider_metadata(reply: Value) -> Value {
    crate::grant_enforcement::reply_release::provider_metadata();
    reply
}

async fn serve_scoped(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    writer: &mpsc::Sender<Frame>,
    request: (u16, u32, u64),
    route: Route,
    action: &str,
    args: &Value,
) -> Value {
    let mut reply = match validate(action, args) {
        Err(reply) => static_refusal(reply),
        Ok(()) => crate::browser::filtered_wait::read(
            args["wait_for_ms"].as_u64(),
            args["max_bytes"].as_u64().map(|n| n as usize),
            || serve_inner(planes, facts, writer, request, route, action, args),
        )
        .await
        .unwrap_or_else(|reply| reply),
    };
    // One browser_use call can contain several detached plans. Preserve popup
    // reports from metadata and refused plans, not only from the last input.
    if POPUP_SEEN.with(Cell::get) {
        reply["popup_activated_briefly"] = json!(true);
    }
    embedded_blocks::report(&mut reply);
    reply = dispatched_outcome(reply);
    if let Some(store) = planes.management.unified_agent_grants() {
        crate::browser::apply_pending_grant_recovery_remedy(&mut reply, store);
    }
    if crate::browser::validate_user_browser_result(action, &reply).is_err() {
        let input = reply
            .get("input_dispatched")
            .cloned()
            .unwrap_or(Value::Null);
        reply = static_refusal(refusal("result_schema_violation"));
        reply["input_dispatched"] = input;
    }
    reply = dispatched_outcome(reply);
    note_settlement_once(planes.user_browser.target(), &reply);
    let record_origin = args
        .get("url")
        .and_then(Value::as_str)
        .and_then(|url| origin(url).ok());
    if planes
        .browser
        .journal_user_browser(
            &facts.identity,
            action,
            record_origin.as_deref(),
            reply["outcome"].as_str().unwrap_or("refused"),
            reply.get("input_dispatched").and_then(Value::as_bool),
            request_key(action, args),
        )
        .await
        .is_err()
    {
        let mut failure = refusal("journal_unavailable");
        // Only a reply made without running a plan leaves this out, so the
        // refusal's `false` is right for it.
        if let Some(input) = reply.get("input_dispatched") {
            failure["input_dispatched"] = input.clone();
        }
        failure = dispatched_outcome(failure);
        if failure["outcome"] != "refused" && reply["outcome"] != "ok" {
            failure["outcome"] = reply["outcome"].clone();
        }
        if action == "release_tab"
            && (reply["outcome"] == "ok" || reply["effect_status"] == "effect_indeterminate")
        {
            failure["effect_status"] = json!("effect_indeterminate");
            failure["remedy"] = json!(release_tab::STATUS_REMEDY);
        }
        if POPUP_SEEN.with(Cell::get) {
            failure["popup_activated_briefly"] = json!(true);
        }
        return static_refusal(failure);
    }
    reply
}

fn request_key(action: &str, args: &Value) -> Option<crate::browser::keys::Key> {
    (action == "press_key")
        .then(|| {
            args["key"]
                .as_str()
                .and_then(crate::browser::keys::Key::parse)
        })
        .flatten()
}

/// Print the settlement note once per claimed tab. Settlement is never
/// observed on the person's browser, so every read of a tab reports
/// `settled: false`. Where a text projection is made, the first such reply
/// after the tab is claimed carries the note and later ones leave it out;
/// raw-JSON replies count toward this too. The reply itself is not changed.
fn note_settlement_once(target: &UserBrowser, reply: &Value) {
    if reply["settled"] != false {
        return;
    }
    if reply["settlement_reason"] == state_text::action_report::SETTLEMENT_UNCONFIRMED {
        return;
    }
    let Some(tab) = reply["tab"].as_str() else {
        return;
    };
    if !target.state().settlement_noted.insert(tab.to_owned()) {
        crate::tool_result::omit_settlement_note();
    }
}

fn validate(action: &str, args: &Value) -> Result<(), Value> {
    crate::browser::filtered_wait::validate(args, action)
        .map_err(|_| invalid("wait_for_ms", "unsupported_value"))?;
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments", "wrong_type"))?;
    let mut fields = crate::flat_tools::browser_action_schema(action).unwrap_or_default();
    if action == "close" {
        fields.clear();
    }
    if matches!(
        action,
        "navigate"
            | "snapshot"
            | "screenshot"
            | "scroll"
            | "click"
            | "press_key"
            | "type"
            | "click_point"
            | "claim_tab"
            | "present"
            | "resume"
    ) {
        fields.insert("tab".into(), json!({"type":"string","minLength":1}));
    }
    if action == "type" {
        fields.insert("snapshot_id".into(), json!({"type":"string"}));
    }
    if action == "click_point" {
        fields.remove("x_px");
        fields.remove("y_px");
        fields.insert("point".into(), json!({"type":"object","properties":{"x":{"type":"integer"},"y":{"type":"integer"}},"required":["x","y"],"additionalProperties":false}));
    }
    if action == "revoke_access" {
        fields.insert("origin".into(), json!({"type":"string"}));
    }
    // The extension can open a tab directly at a URL, but cerebellum opens it
    // blank and then runs the same per-site grant, navigation and landing
    // checks as `navigate` (see `serve_inner`), so one call can open and load
    // a page without bypassing site consent.
    if action == "open_tab" {
        fields.insert("url".into(), json!({"type":"string","minLength":1}));
    }
    if action == "open_grant" {
        fields.insert(
            "origins".into(),
            json!({"type":"array","minItems":1,"maxItems":1,"items":{"type":"string"}}),
        );
        fields.insert(
            "hazards".into(),
            json!({"type":"array","items":{"type":"string"}}),
        );
        fields.insert(
            "severity_tier".into(),
            json!({"type":"integer","minimum":1,"maximum":4}),
        );
    }
    // Own-only management actions are refused as unsupported, not decoded into
    // own-browser login or handoff requests.
    if matches!(action, "import_login" | "capture_login") {
        return Ok(());
    }
    for (field, value) in object {
        let schema = fields.get(field).ok_or_else(|| {
            let mut reply = invalid(field, "unknown_field");
            reply["remedy"] = json!(argument_text::unknown(action, field, fields.keys()));
            reply
        })?;
        if !matches_schema(value, schema) {
            let mut reply = invalid(field, "wrong_type_or_range");
            reply["remedy"] = json!(argument_text::wrong(action, field, schema));
            return Err(reply);
        }
    }
    let mut required: Vec<&str> = crate::flat_tools::browser_required_fields(action).to_vec();
    if matches!(action, "close" | "present") {
        required.clear();
    }
    if matches!(
        action,
        "navigate"
            | "snapshot"
            | "screenshot"
            | "scroll"
            | "click"
            | "press_key"
            | "type"
            | "click_point"
            | "present"
            | "resume"
    ) {
        required.push("tab");
    }
    // As on browser:own, a scroll either brings one printed ref into view or
    // moves the page by a direction (and optional amount), never both.
    if action == "scroll" {
        if object.contains_key("ref") {
            if object.contains_key("direction") || object.contains_key("amount") {
                return Err(invalid("direction", "unsupported_value"));
            }
        } else if !object.contains_key("direction") {
            return Err(invalid("direction", "missing_field"));
        }
    }
    for field in required {
        if !object.contains_key(field) {
            return Err(invalid(field, "missing_field"));
        }
    }
    // Chrome skips C0 characters in char events. Tab and line breaks have
    // explicit editor commands; refuse other controls before sending anything.
    if action == "type"
        && object
            .get("text")
            .and_then(Value::as_str)
            .is_some_and(|text| {
                text.chars()
                    .any(|scalar| scalar < ' ' && !matches!(scalar, '\t' | '\r' | '\n'))
            })
    {
        return Err(invalid("text", "unsupported_value"));
    }
    if action == "snapshot" && object.get("mode").is_some_and(|mode| mode != "actionable") {
        for field in ["zoom", "text_filter", "role_filter"] {
            if field == "zoom" && object.get("mode").is_some_and(|mode| mode == "dom_full") {
                continue;
            }
            if object.contains_key(field) {
                if field == "zoom" {
                    return Err(invalid(field, "unsupported_value"));
                }
                let mode = object
                    .get("mode")
                    .and_then(Value::as_str)
                    .unwrap_or("this mode");
                let mut reply = invalid(field, "unsupported_mode");
                reply["remedy"] = json!(format!(
                    "{field} is not accepted in {mode} mode. Use actionable mode or omit {field}."
                ));
                return Err(reply);
            }
        }
    }
    Ok(())
}

struct InvocationGrant {
    authorizing_row: Option<crate::agent_grants::GrantUse>,
    classification: Option<Arc<crate::agent_grants::ClassificationUse>>,
    origin: String,
    severity: Severity,
    hazards: BTreeSet<HazardClass>,
    once: bool,
}

fn site_demand_hazards(
    severity: Severity,
    mut hazards: BTreeSet<HazardClass>,
) -> BTreeSet<HazardClass> {
    // A declaration or a sensitive target can raise severity even without a
    // classified form submit. A site answer stores hazards and derives its
    // flags from them, so disclose those risks before asking for the answer.
    if severity.credential {
        hazards.insert(HazardClass::CredentialFormSubmit);
    }
    if severity.financial {
        hazards.insert(HazardClass::FinancialFormSubmit);
    }
    hazards
}

impl InvocationGrant {
    fn covers(&self, origin: &str, severity: Severity, hazards: &BTreeSet<HazardClass>) -> bool {
        if self
            .authorizing_row
            .as_ref()
            .is_some_and(|row| !row.is_live())
        {
            return false;
        }
        let covered = (self.once || self.authorizing_row.is_some())
            && self.origin == origin
            && self.severity.covers(severity)
            && hazards.is_subset(&self.hazards);
        if covered && self.once {
            crate::grant_enforcement::reply_release::untracked_permission();
        }
        covered
    }
}

struct Context<'a> {
    planes: &'a Planes,
    facts: &'a AcceptedBindFacts,
    /// The key of every claim, snapshot and extension message of this call.
    route: Route,
    /// The route the call arrived on. A codemode run's `route` is its head's,
    /// but raising a card needs the inbound call's own route to be live.
    inbound: Route,
    cancel: CancelHandle,
    connection: u64,
    action: &'a str,
    key: Option<crate::browser::keys::Key>,
    waited_for_revoke_drain: std::sync::atomic::AtomicBool,
}

impl Context<'_> {
    fn target(&self) -> &UserBrowser {
        self.planes.user_browser.target()
    }
    fn bridge(&self) -> &UserBrowserBridge {
        &self.planes.user_browser
    }
    fn agent(&self) -> &str {
        &self.facts.identity.agent_project_id
    }
    fn granted(
        &self,
        origin: &str,
        severity: Severity,
        hazards: &BTreeSet<HazardClass>,
        once: Option<&InvocationGrant>,
    ) -> bool {
        self.granted_with_peer(origin, severity, hazards, once, PeerScope::Eligible)
    }

    fn granted_with_peer(
        &self,
        origin: &str,
        severity: Severity,
        hazards: &BTreeSet<HazardClass>,
        once: Option<&InvocationGrant>,
        peer: PeerScope,
    ) -> bool {
        let hazards = site_demand_hazards(severity, hazards.clone());
        let demand = || crate::agent_grants::GrantDemand::Browser {
            target: crate::agent_grants::BrowserTarget::UserBrowser,
            origin: origin.into(),
            severity,
            hazards: hazards.clone(),
        };
        if let Some(grant) = once {
            if let Some(used) = &grant.authorizing_row {
                return peer.permits(used.row())
                    && (grant.covers(origin, severity, &hazards)
                        || (self.strict_peers()
                            && grant.is_all_sites()
                            && used.is_live()
                            && grant.severity.covers(severity)
                            && hazards.is_subset(&grant.hazards)
                            && demand().covers(used.row())));
            }
        }
        if let Some(store) = self.planes.management.unified_agent_grants() {
            return crate::permission_scope::authorizing_holder(self.facts)
                .and_then(|holder| {
                    store.authorize_filtered(&holder, demand(), |row| peer.permits(row))
                })
                .is_some_and(|used| {
                    crate::grant_enforcement::track(&used);
                    true
                });
        }
        let covered = once.is_some_and(|grant| grant.covers(origin, severity, &hazards))
            || (!crate::permission_scope::is_worker(self.facts)
                && self
                    .target()
                    .covers(self.agent(), origin, severity, &hazards));
        if covered {
            crate::grant_enforcement::reply_release::untracked_permission();
        }
        covered
    }

    async fn authorize(
        &self,
        origin: &str,
        severity: Severity,
        hazards: BTreeSet<HazardClass>,
    ) -> Result<InvocationGrant, Value> {
        self.authorize_with_peer(origin, severity, hazards, PeerScope::Eligible)
            .await
    }

    async fn authorize_site(
        &self,
        origin: &str,
        severity: Severity,
        hazards: BTreeSet<HazardClass>,
        peer: PeerScope,
        usage: agent_enforcement::SiteUse<'_>,
    ) -> Result<InvocationGrant, Value> {
        let mut grant = InvocationGrant {
            authorizing_row: None,
            classification: None,
            origin: origin.into(),
            severity,
            hazards: site_demand_hazards(severity, hazards),
            once: false,
        };
        if severity.tier > 4 {
            return Err(refusal("severity_ungrantable"));
        }
        if let Some(store) = self.planes.management.unified_agent_grants() {
            let holder = crate::permission_scope::authorizing_holder(self.facts);
            let demand = crate::agent_grants::GrantDemand::Browser {
                target: crate::agent_grants::BrowserTarget::UserBrowser,
                origin: origin.into(),
                severity,
                hazards: grant.hazards.clone(),
            };
            let mut used = holder.as_ref().and_then(|holder| {
                store.authorize_filtered(holder, demand.clone(), |row| peer.permits(row))
            });
            if used.is_none()
                && holder
                    .as_ref()
                    .is_some_and(|holder| store.covered_while_draining(holder, &demand))
                && !self
                    .waited_for_revoke_drain
                    .swap(true, std::sync::atomic::Ordering::Relaxed)
            {
                store.revoke_drain.wait().await;
                used = holder.as_ref().and_then(|holder| {
                    store.authorize_filtered(holder, demand.clone(), |row| peer.permits(row))
                });
            }
            if let Some(used) = used {
                usage.track(&mut grant, used);
                return Ok(grant);
            }
            if matches!(peer, PeerScope::Unknown | PeerScope::NonPublic)
                && holder.as_ref().is_some_and(|holder| {
                    store
                        .authorize(holder, demand)
                        .is_some_and(|used| !peer.permits(used.row()))
                })
            {
                return Err(peer.refusal());
            }
        }
        if self.planes.management.unified_agent_grants().is_none()
            && !crate::permission_scope::is_worker(self.facts)
            && self
                .target()
                .covers(self.agent(), origin, severity, &grant.hazards)
        {
            crate::grant_enforcement::reply_release::untracked_permission();
            return Ok(grant);
        }
        if self.facts.flow_id.is_some() || crate::browser_held::resuming() {
            return Err(refusal("consent_unavailable"));
        }
        let store = self
            .planes
            .management
            .unified_agent_grants()
            .map(Arc::as_ref);
        let can_record = store.map_or_else(
            || self.target().grants.can_record(),
            |store| store.can_record(),
        );
        let holder = crate::permission_scope::minting_holder(self.facts)
            .ok_or_else(|| refusal("no_grant_holder"))?;
        if !can_record {
            let error = crate::permission_cards::GrantCardRefusal::GrantStoreUnavailable;
            let mut reply = refusal(error.reason());
            if let Some(remedy) = error.pending_recovery_remedy(store) {
                reply["remedy"] = json!(remedy);
            }
            return Err(reply);
        }
        register(self.planes);
        let live = crate::browser_consent::live(
            self.facts,
            self.planes,
            self.inbound.channel,
            self.inbound.epoch,
        )
        .map_err(|ending| consent_unavailable(&ending))?;
        let mut session = self
            .planes
            .consent
            .session(&live)
            .await
            .map_err(|error| consent_unavailable(&Ending::of_refusal(&error)))?;
        let approvals = self.planes.approval_settings();
        let website_offer::FrozenSiteOffer {
            card,
            subject,
            grant_ids,
            intent,
        } = self.freeze_site_offer(&session, approvals, holder, &grant, peer)?;
        if self
            .planes
            .consent
            .take_lost_answer(live.session(), &subject)
        {
            return Err(self.grant_answer_refusal(
                "answer_lost",
                "The person's answer was lost, so nothing was done. Call again to ask once more.",
            ));
        }
        // Register the exact offer and its hold before this session can drain
        // an answer. A program that does not wait leaves its offer to the drain.
        let codemode = crate::codemode::active();
        let serialization = self.planes.consent.settlement_lock(live.session());
        let settlement = serialization.lock().await;
        if session.delivered_grant_ids(&card) != grant_ids {
            return Err(consent_unavailable(&Ending::DeliveryFailed));
        }
        let mut joined_program = false;
        let expected = match self
            .planes
            .consent
            .open_website_offer(live.session(), &subject)
        {
            Some(existing)
                if existing.kind == card.kind
                    && existing.grant_ids == grant_ids
                    && existing.decline_id == card.decline_id
                    && existing
                        .lifecycle
                        .user_browser_grant
                        .as_ref()
                        .is_some_and(|retained| retained.same_offer(&intent)) =>
            {
                if codemode {
                    existing
                } else {
                    joined_program = existing.lifecycle.program_waits;
                    self.planes
                        .consent
                        .reclaim_website_hold(&existing)
                        .map_err(|_| refusal("grant_storage_unavailable"))?
                }
            }
            Some(_) => return Err(refusal("unrecognized_answer")),
            None => {
                let store = self.planes.management.agent_grants();
                let raising = self
                    .planes
                    .consent
                    .begin_website_raise(live.session(), &subject, &grant_ids, &intent, store)
                    .map_err(|_| refusal("grant_storage_unavailable"))?;
                let ask_id = session
                    .raise_with_grant_ids(card, &subject, &grant_ids, store)
                    .await
                    .map_err(|ending| consent_unavailable(&ending))?;
                let raised = self
                    .planes
                    .consent
                    .raised(&ask_id)
                    .ok_or_else(|| refusal("grant_not_recorded"))?;
                let expected = raising
                    .register(&raised, store)
                    .map_err(|_| refusal("grant_storage_unavailable"))?;
                if crate::codemode::ends_on_card() {
                    match session
                        .detach_or_withdraw(&ask_id)
                        .await
                        .map_err(|ending| consent_unavailable(&ending))?
                    {
                        Detach::Detached(reply) => {
                            let _ = self.planes.consent.record_website_detach(&expected, &reply);
                        }
                        // The live drain can still apply the answer, but a
                        // settled reply doesn't prove that the card detached.
                        Detach::AlreadySettled(_) => {}
                        Detach::NotDetached => {
                            return Err(consent_unavailable(&Ending::DeliveryFailed))
                        }
                    }
                }
                expected
            }
        };
        let ask_id = &expected.elicitation_id;
        if codemode {
            // The retained grant above is what the session drain mints when
            // the person approves, so the run's retry finds it and asks again
            // for nothing.
            session
                .hold_for_program(ask_id, CardKind::UserBrowserSite)
                .await
                .map_err(|ending| consent_unavailable(&ending))?;
            crate::codemode::origin(origin);
            let mut pending = crate::management::website_offer::website_pending_reply(ask_id);
            pending["browser"] = json!("user");
            pending["input_dispatched"] = json!(false);
            return Err(pending);
        }
        let holding = SiteCardHold::enter(&self.planes.user_browser_cards, ask_id);
        let mut upgrade = usage.hold(self, &grant, &expected);
        drop(settlement);
        let mut drain = self.planes.drain_signal.subscribe();
        let cancel = &self.cancel;
        let cancelled = async move {
            tokio::select! {
                _ = cancel.cancelled() => {}
                _ = drain.wait_for(|draining| *draining) => {}
            }
        };
        let guard = crate::call_context::ROUTE_GUARD.try_with(Arc::clone).ok();
        let parked = guard.as_ref().map(|guard| guard.park_on_consent());
        // A bounded call cannot hold an unanswered card forever. Detachment
        // transfers responsibility for waking the agent to the consent service.
        let work_park = EXECUTION.try_with(|execution| execution.park()).ok();
        let (ended, record) = session
            .hold_recording(ask_id, CONSENT_DEADLINE, cancelled)
            .await;
        drop(work_park);
        drop(parked);
        if !matches!(&ended, InCall::Settled(Ending::Granted { .. })) {
            drop(upgrade.take());
        }
        // A program's call may still be suspended on the card. Then this call
        // leaves the card and its grant intent alone. The intent goes back on
        // disk only with the last waiting call: no other can cancel it then.
        // Run this only under the settlement lock. A joining call takes that
        // lock too, so it can't join between the check and the save.
        let leave_to_program = || {
            let held = crate::codemode::program_holds(ask_id);
            if held && holding.is_last() {
                self.planes.consent.set_program_waits(ask_id, true);
            }
            held
        };
        if matches!(&ended, InCall::Cancelled | InCall::RouteClosed) {
            let _settlement = serialization.lock().await;
            if !leave_to_program() {
                self.planes.consent.void_grant_intent(ask_id);
            }
        }
        let ending = match ended {
            InCall::Settled(ending) => ending,
            InCall::LeftToProgram(ending) => {
                let _settlement = serialization.lock().await;
                if !leave_to_program() && joined_program && holding.is_last() {
                    self.planes.consent.set_program_waits(ask_id, true);
                }
                return Err(consent_unavailable(&ending));
            }
            InCall::Cancelled if *self.planes.drain_signal.borrow() => {
                return Err(refusal("module_draining"))
            }
            InCall::Cancelled => {
                return Err(json!({
                    "browser":"user", "outcome":"cancelled", "input_dispatched":false,
                }))
            }
            InCall::RouteClosed => return Err(refusal("route_closed")),
            InCall::Pending { ask_id } => {
                let _settlement = serialization.lock().await;
                if !crate::codemode::program_holds(&ask_id)
                    && (!session.is_held()
                        || self.cancel.is_cancelled()
                        || *self.planes.drain_signal.borrow())
                {
                    self.planes.consent.void_grant_intent(&ask_id);
                } else if let Some(reply) = record.as_ref().filter(|_| holding.is_last()) {
                    // A joined caller still waiting on this card can cancel it.
                    // Save detach proof only when the last holder gives it up.
                    let _ = self.planes.consent.record_website_detach(&expected, reply);
                }
                drop(holding);
                let mut pending = crate::management::website_offer::website_pending_reply(&ask_id);
                pending["browser"] = json!("user");
                pending["input_dispatched"] = json!(false);
                return Err(pending);
            }
        };
        let _settlement = serialization.lock().await;
        if !session.is_held() || self.cancel.is_cancelled() {
            if !leave_to_program() {
                self.planes.consent.void_grant_intent(ask_id);
            }
            return Err(refusal("consent_unavailable"));
        }
        let decided = match &ending {
            Ending::Granted { choice_id } if grant_ids.contains(choice_id) => {
                if let Some(terminal) = crate::TerminalArbiter::current() {
                    terminal.track_consent(Arc::clone(&self.planes.consent), ask_id);
                }
                let record = record
                    .as_ref()
                    .ok_or_else(|| refusal("unrecognized_answer"))?;
                let grant = self.record_agent_answer(grant, &expected, record, peer, usage)?;
                if self.action == "click_point" {
                    return Err(
                        json!({"browser":"user","outcome":"not_started","detail":{"consent":"approved","ask_id":ask_id},"input_dispatched":false,"remedy":"Approved; call again to run it."}),
                    );
                }
                return Ok(grant);
            }
            Ending::Declined { choice_id } if choice_id == SITE_DENY => {
                let mut reply = refusal("consent_declined");
                reply["detail"] = json!({"decision":"deny"});
                Err(reply)
            }
            // A choice the card did not offer is never read as a refusal or
            // as consent: nothing can be concluded from it.
            Ending::Granted { .. } | Ending::Declined { .. } => Err(self.grant_answer_refusal(
                "unrecognized_answer",
                "The person's answer couldn't be read, so it doesn't count as a yes. Call again to ask once more. If it happens again, tell the person.",
            )),
            // No readable answer grants access. A still-pending card returned
            // above remains detached rather than being withdrawn here.
            ending => {
                if joined_program && holding.is_last() {
                    // This call lost the consent service, not the card. The
                    // program it joined ended meanwhile, so a detach is owed.
                    self.planes.consent.set_program_waits(ask_id, true);
                }
                return Err(consent_unavailable(ending));
            }
        };
        if let Some(record) = &record {
            self.planes.consent.note_website_answer(&expected, record);
        }
        let _ = self.planes.consent.mark_applied(ask_id);
        decided
    }

    async fn cdp(
        &self,
        tab: &str,
        interaction: Option<u64>,
        commands: Vec<Value>,
    ) -> Result<Plan, Value> {
        self.cdp_with_navigation_policy(tab, interaction, commands, None)
            .await
    }

    async fn cdp_with_navigation_policy(
        &self,
        tab: &str,
        interaction: Option<u64>,
        commands: Vec<Value>,
        policy: Option<&navigation_guard::Policy>,
    ) -> Result<Plan, Value> {
        let browser = &self.planes.browser;
        // The audit row for a dispatch also makes a stopped call report that
        // its action may have run. Giving the page focus is not that yet.
        let only_focus = focus_hold::begins();
        if !only_focus && mutating_commands(&commands) {
            browser
                .journal_user_browser_dispatch(&self.facts.identity, self.action, self.key, || {
                    prompts::guard_dispatch(self, tab)
                })
                .await
                .map_err(|_| refusal("journal_unavailable"))??;
            // A handoff can begin during the journal write itself. Do not send
            // a mutating plan after the person takes control.
            prompts::guard_dispatch(self, tab)?;
        } else {
            browser
                .journal_user_browser(
                    &self.facts.identity,
                    self.action,
                    None,
                    "read_committed",
                    None,
                    self.key,
                )
                .await
                .map_err(|_| refusal("journal_unavailable"))?;
            if only_focus {
                prompts::guard_dispatch(self, tab)?;
            }
        }
        plan(
            self.bridge(),
            self.route,
            tab,
            self.connection,
            interaction,
            &self.cancel,
            commands,
            self.action == "scroll",
            policy,
        )
        .await
    }

    async fn cdp_frame(
        &self,
        tab: &str,
        interaction: Option<u64>,
        frame: &FrameDocument,
        commands: Vec<Value>,
    ) -> Result<Plan, Value> {
        self.cdp(tab, interaction, scope_commands(frame, commands))
            .await
    }

    async fn document(&self, tab: &str) -> Result<Document, Value> {
        if self.strict_peers() {
            self.target().owned(self.route, tab, self.connection)?;
            revision::require_revision(self, revision::DOCUMENT_PEERS_MIN_REVISION).await?;
        }
        for attempt in 0..3 {
            self.target().owned(self.route, tab, self.connection)?;
            let observed = document(
                self.bridge(),
                self.route,
                tab,
                self.connection,
                &self.cancel,
            )
            .await;
            if observed
                .as_ref()
                .is_err_and(|reply| reply["reason"] == "document_not_ready")
                && attempt < 2
            {
                // History and frame metadata can straddle the first document
                // commit. Retry only that incomplete read, never stale input.
                tokio::time::sleep(Duration::from_millis(25)).await;
                continue;
            }
            return observed;
        }
        unreachable!("the bounded document loop returns on its last attempt")
    }

    /// Read `tab`'s document, waiting up to [`OBSERVER_WAIT`] for its
    /// interaction observer when the first read finds none. The last read is
    /// taken at the bound, so a caller refusing an unobserved result never
    /// refuses before the bound has passed.
    async fn observed_document(&self, tab: &str) -> Result<Document, Value> {
        let bound = tokio::time::Instant::now() + OBSERVER_WAIT;
        loop {
            let observed = self.document(tab).await?;
            let now = tokio::time::Instant::now();
            if observed.observer_available || observed.error_page.is_some() || now >= bound {
                return Ok(observed);
            }
            tokio::time::sleep(OBSERVER_POLL.min(bound - now)).await;
        }
    }
}

async fn serve_inner(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    _writer: &mpsc::Sender<Frame>,
    request: (u16, u32, u64),
    route: Route,
    action: &str,
    args: &Value,
) -> Result<Value, Value> {
    let bridge = &planes.user_browser;
    let target = bridge.target();
    if matches!(action, "launch" | "import_login" | "capture_login") {
        let mut reply = refusal("unsupported_action");
        reply["remedy"] = json!("This action works only in the Fonso browser (browser own), not in the person's Chrome. Here, use open_tab for a new tab or claim_tab for one the person handed over.");
        return Err(static_refusal(reply));
    }
    if action == "revoke_access" {
        let revoke = match args.get("origin").and_then(Value::as_str) {
            Some(value) => match always_subject(
                canonical_grant_origin(value)
                    .ok_or_else(|| invalid("origin", "noncanonical_origin"))?,
            ) {
                crate::browser_standing_grants::StandingSubject::Origin(origin) => {
                    RevokeTarget::Origin(origin)
                }
                crate::browser_standing_grants::StandingSubject::Domain(domain) => {
                    RevokeTarget::Domain(domain)
                }
                crate::browser_standing_grants::StandingSubject::AllSites => {
                    unreachable!("one-site subject")
                }
            },
            None => RevokeTarget::Everything,
        };
        let mut reply = if let Some(store) = planes.management.unified_agent_grants() {
            agent_enforcement::revoke_access(
                store,
                crate::permission_scope::authorizing_holder(facts),
                &revoke,
            )
            .await
        } else {
            target
                .grants
                .revoke(&facts.identity.agent_project_id, &revoke)
        };
        reply["browser"] = json!("user");
        return Ok(provider_metadata(reply));
    }
    let Some(cancel) = planes.cancellations.get(request) else {
        return Err(static_refusal(refusal("request_not_interruptible")));
    };
    let Some(connection) = bridge.connected_epoch() else {
        if action == "status" {
            target.disconnect();
            return Ok(provider_metadata(
                json!({"browser":"user","outcome":"ok","connected":false,"tabs":[]}),
            ));
        }
        if action == "close" {
            target.release(route);
            return Ok(provider_metadata(
                json!({"browser":"user","outcome":"closed","input_dispatched":false}),
            ));
        }
        let mut reply = refusal("not_connected");
        reply["remedy"] = json!(crate::user_browser_bridge::NOT_CONNECTED_REMEDY);
        return Err(static_refusal(reply));
    };
    target.synchronize(connection);
    let context = Context {
        waited_for_revoke_drain: Default::default(),
        planes,
        facts,
        route,
        inbound: Route {
            channel: request.0,
            epoch: request.1,
        },
        cancel,
        connection,
        action,
        key: request_key(action, args),
    };
    if action == "status" {
        let (mut raw, _) = invoke(
            bridge,
            route,
            &context.cancel,
            "status",
            json!({}),
            Some(context.connection),
        )
        .await?;
        let running = revision::take_installed(&mut raw);
        let inventory: Inventory = decode("status_reply", raw)?;
        if inventory.connection_epoch != connection {
            return Err(static_refusal(read_again(false)));
        }
        let mut visible = Vec::new();
        let mut state = target.state();
        if state.ended_routes.contains(&route) || state.connection != Some(connection) {
            return Err(static_refusal(refusal("route_closed")));
        }
        for tab in inventory.tabs {
            if tab.tab.is_empty() {
                return Err(static_refusal(protocol_field_error("status_reply", "tab")));
            }
            if state
                .claim_owner(&tab.tab)
                .is_some_and(|owner| owner != route)
            {
                continue;
            }
            if tab.claimed {
                state
                    .claims
                    .entry(tab.tab.clone())
                    .or_insert_with(|| Arc::new(route));
                if !tab.handed {
                    state.opened.insert(tab.tab.clone());
                }
                visible.push(tab.site.name_in(json!({"tab":tab.tab,"claim":"claimed_by_this_route","interaction_epoch":tab.interaction_epoch})));
            } else if tab.handed {
                visible.push(tab.site.name_in(json!({"tab":tab.tab,"claim":"unclaimed_handed","interaction_epoch":tab.interaction_epoch})));
            }
        }
        return Ok(provider_metadata(
            json!({"browser":"user","outcome":"ok","connected":true,"connection_epoch":connection,"extension_revision":running,"tabs":visible}),
        ));
    }
    if action == "release_tab" {
        let tab = args["tab"].as_str().expect("validated tab");
        return release_tab::release(&context, tab).await;
    }
    if action == "close" {
        let result = invoke(
            bridge,
            route,
            &context.cancel,
            "close",
            json!({}),
            Some(context.connection),
        )
        .await;
        target.release(route);
        result?;
        return Ok(provider_metadata(
            json!({"browser":"user","outcome":"closed","input_dispatched":false}),
        ));
    }
    if matches!(action, "open_tab" | "claim_tab") {
        if action == "claim_tab" {
            let tab = args["tab"].as_str().expect("validated tab");
            if let Some(stale) = target.stale_claim(tab, route, &planes.routes) {
                bridge.goodbye(stale, ClaimRelease::IdleTakeover);
            }
            if target
                .state()
                .claim_owner(tab)
                .is_some_and(|owner| owner != route)
            {
                return Err(static_refusal(refusal("tab_already_claimed")));
            }
        }
        // `open_tab` with a page URL opens the tab blank and then navigates it
        // exactly as `navigate` would. The site is asked about first, so a
        // refused site opens no tab at all.
        let open_url = (action == "open_tab")
            .then(|| args.get("url").and_then(Value::as_str))
            .flatten()
            .filter(|url| *url != "about:blank");
        let once = match open_url {
            Some(url) => {
                let site = origin(url)?;
                let severity = authorization::effective_severity(
                    Action::Navigate,
                    Action::Navigate.floor(),
                    None,
                )
                .map_err(|_| refusal("severity_below_floor"))?;
                Some(
                    context
                        .authorize(&site, severity, BTreeSet::new())
                        .await
                        .map_err(static_refusal)?,
                )
            }
            None => None,
        };
        let mut command = args.clone();
        if open_url.is_some() {
            if let Some(fields) = command.as_object_mut() {
                fields.remove("url");
            }
        }
        planes
            .browser
            .journal_user_browser(
                &facts.identity,
                action,
                None,
                "dispatch_committed",
                None,
                None,
            )
            .await
            .map_err(|_| refusal("journal_unavailable"))?;
        opened_tab::set(opened_tab::Stage::MayBeOpen);
        let (raw, _) = invoke(
            bridge,
            route,
            &context.cancel,
            action,
            command.clone(),
            Some(context.connection),
        )
        .await
        .map_err(opened_tab::not_opened)?;
        opened_tab::set(opened_tab::Stage::LeftOpen);
        let claimed: Claimed = decode("tab_reply", raw)?;
        if claimed.connection_epoch != connection || bridge.connected_epoch() != Some(connection) {
            return Err(static_refusal(read_again(false)));
        }
        if action == "claim_tab" && args["tab"] != claimed.tab {
            return Err(static_refusal(protocol_field_error("tab_reply", "tab")));
        }
        {
            let mut state = target.state();
            if state.ended_routes.contains(&route) || state.connection != Some(connection) {
                return Err(static_refusal(refusal("route_closed")));
            }
            if state
                .claim_owner(&claimed.tab)
                .is_some_and(|owner| owner != route)
            {
                return Err(static_refusal(refusal("tab_already_claimed")));
            }
            state
                .claims
                .entry(claimed.tab.clone())
                .or_insert_with(|| Arc::new(route));
            // A newly claimed tab's first reply prints the settlement note again.
            state.settlement_noted.remove(&claimed.tab);
            if action == "open_tab" {
                state.opened.insert(claimed.tab.clone());
            }
            if action == "open_tab"
                && command.get("opener_tab").is_none()
                && command
                    .get("url")
                    .and_then(Value::as_str)
                    .is_none_or(|url| url == "about:blank")
            {
                state.unobserved_blank.insert(claimed.tab.clone());
            }
        }
        // From here on a refusal names the tab, for a retry with `navigate`.
        opened_tab::set(opened_tab::Stage::Claimed(claimed.tab.clone()));
        let (Some(url), Some(once)) = (open_url, once) else {
            return Ok(provider_metadata(
                json!({"browser":"user","outcome":"ok","tab":claimed.tab,"interaction_epoch":claimed.interaction_epoch,"connection_epoch":connection,"input_dispatched":false}),
            ));
        };
        let tab = claimed.tab;
        let navigation = json!({"tab":tab,"url":url});
        let current = context.document(&tab).await?;
        return navigate(&context, &tab, &navigation, &current, &once).await;
    }
    if action == "open_grant" {
        let value = args["origins"][0].as_str().expect("validated origin");
        let site = canonical_grant_origin(value)
            .ok_or_else(|| invalid("origins", "noncanonical_origin"))?;
        let hazards = args["hazards"]
            .as_array()
            .expect("validated hazards")
            .iter()
            .map(|hazard| {
                HazardClass::from_wire(hazard.as_str().unwrap())
                    .ok_or_else(|| invalid("hazards", "unsupported_value"))
            })
            .collect::<Result<BTreeSet<_>, _>>()?;
        let tier = args["severity_tier"].as_u64().unwrap_or(1) as u8;
        context
            .authorize_with_peer(
                &site,
                Severity::new(
                    tier,
                    hazards.contains(&HazardClass::CredentialFormSubmit),
                    hazards.contains(&HazardClass::FinancialFormSubmit),
                ),
                hazards,
                if context.strict_peers() {
                    // This is the explicit site-approval remedy when an existing
                    // all-sites row cannot cover a committed document.
                    PeerScope::SiteOnly
                } else {
                    PeerScope::Eligible
                },
            )
            .await
            .map_err(static_refusal)?;
        // The next user-browser call is scoped to this site, so name what was authorized.
        return Ok(provider_metadata(
            json!({"browser":"user","outcome":"ok","origin":site,"input_dispatched":false}),
        ));
    }
    let tab = args["tab"].as_str().expect("validated tab");
    if matches!(action, "present" | "resume") {
        return prompts::control(&context, tab).await.map(provider_metadata);
    }
    // A read issued just after a navigation can arrive before the new
    // document's observer is installed. Wait for it, bounded, rather than
    // refusing a read the caller cannot postpone. Input does not wait: it
    // acts only under the observer its snapshot saw, and a reinstalled one
    // can never match that. Navigation does not wait either, so an
    // agent-created blank tab, which has no observer yet, navigates at once.
    let current = if matches!(action, "snapshot" | "screenshot") {
        context.observed_document(tab).await?
    } else {
        let current = match context.document(tab).await {
            Err(refused) if action == "navigate" => {
                return extension_frame::navigate(&context, tab, args, refused).await;
            }
            read => read?,
        };
        prompts::guard_action(&context, tab, &current).await?;
        current
    };
    let created_blank = action == "navigate"
        && current.committed.url == "about:blank"
        && target.state().unobserved_blank.contains(tab);
    let leaves_error_page = action == "navigate" && current.error_page.is_some();
    if !created_blank && !leaves_error_page {
        current.check_observer(None).map_err(static_refusal)?;
    }
    if matches!(action, "snapshot" | "screenshot" | "navigate") {
        let site = if action == "navigate" {
            origin(args["url"].as_str().unwrap())?
        } else {
            origin(&current.committed.url)?
        };
        let severity = if action == "navigate" {
            authorization::effective_severity(Action::Navigate, declared_severity(args)?, None)
                .map_err(|_| refusal("severity_below_floor"))?
        } else {
            Severity::new(1, false, false)
        };
        let peer = if action == "navigate" {
            PeerScope::Eligible
        } else {
            context.peer_scope(&site, current.root_network())
        };
        let once = context
            .authorize_with_peer(&site, severity, BTreeSet::new(), peer)
            .await
            .map_err(static_refusal)?;
        if action == "navigate" {
            return navigate(&context, tab, args, &current, &once).await;
        }
        let observed = context.document(tab).await?;
        observed
            .check_observer(Some(current.observer_continuity))
            .map_err(static_refusal)?;
        if observed.committed != current.committed || observed.interaction != current.interaction {
            return Err(static_refusal(read_again(false)));
        }
        bind_observer_continuity(observed.observer_continuity);
        let settlement = if args["wait"] == "settle" {
            Some(settle::observe(&context, tab, &observed).await?)
        } else {
            None
        };
        if action == "screenshot" {
            let mut reply = screenshot::capture(&context, tab, args, &observed, &once).await?;
            if let Some(person) = prompts::probe(&context, tab, &observed, Some(&once)).await {
                prompts::add(&mut reply, person);
            }
            if let Some(settled) = settlement {
                state_text::action_report::mark_settlement(&mut reply, settled);
            }
            return Ok(reply);
        }
        let known_zoom = args["zoom"].as_str().is_some_and(|reference| {
            target
                .state()
                .snapshots
                .values()
                .any(|snapshot| snapshot.refs.contains_key(reference))
        });
        let zoom = if known_zoom {
            Some(target.snapshot(route, tab, connection, &json!({"ref":args["zoom"]}))?)
        } else {
            None
        };
        let mut reply = capture(
            &context,
            tab,
            args,
            &observed,
            (&once).into(),
            zoom.as_ref(),
        )
        .await?;
        if let Some(settled) = settlement {
            state_text::action_report::mark_settlement(&mut reply, settled);
        }
        return Ok(reply);
    }
    if action == "scroll" {
        return scroll(&context, tab, args, &current).await;
    }
    input::input(&context, tab, action, args, &current).await
}

/// Navigate a claimed tab to `args["url"]` after `once` authorized that site,
/// then confirm the landing document is observed and its site authorized.
/// `current` is the document read before authorization. `navigate` and
/// `open_tab` with a URL share this, so both apply the same checks.
async fn navigate(
    context: &Context<'_>,
    tab: &str,
    args: &Value,
    current: &Document,
    once: &InvocationGrant,
) -> Result<Value, Value> {
    let policy = context.navigation_policy(once.severity, &once.hazards, [once]);
    navigate_with_policy(context, tab, args, current, once, policy).await
}

async fn navigate_with_policy(
    context: &Context<'_>,
    tab: &str,
    args: &Value,
    current: &Document,
    once: &InvocationGrant,
    policy: navigation_guard::Policy,
) -> Result<Value, Value> {
    let observed = match context.document(tab).await {
        Ok(observed) => observed,
        Err(refused) => {
            return extension_frame::navigate_from(
                context, tab, args, current, refused, once, policy,
            )
            .await;
        }
    };
    let created_blank = current.committed.url == "about:blank"
        && observed.committed.url == "about:blank"
        && context.target().state().unobserved_blank.contains(tab)
        && (!current.observer_available || !observed.observer_available);
    // An openerless agent-created blank document may not have an observer
    // before an HTTP document commits. Only explicit initial navigation may lack
    // observation; reference input and handed tabs never receive this exception.
    // Chrome's error page can never have one, in any tab, so navigation may
    // leave it too. The extension checks both exceptions again on the live tab.
    let unobserved =
        created_blank || (current.error_page.is_some() && observed.error_page.is_some());
    if !unobserved {
        current.check_observer(None)?;
        observed.check_observer(Some(current.observer_continuity))?;
    }
    if !unobserved
        && (current.committed != observed.committed || current.interaction != observed.interaction)
    {
        return Err(read_again(false));
    }
    if !unobserved {
        bind_observer_continuity(observed.observer_continuity);
    }
    let sent = Sent {
        interaction: (!unobserved).then_some(observed.interaction),
        left_url: Some(&current.committed.url),
    };
    send_navigation(context, tab, args, sent, once, policy).await
}

/// What a navigation is sent from.
struct Sent<'a> {
    /// The person's use of the page the call decided on, if it was watched.
    interaction: Option<u64>,
    /// The page's address, unless the call leaves the page beforehand.
    left_url: Option<&'a str>,
}

async fn send_navigation(
    context: &Context<'_>,
    tab: &str,
    args: &Value,
    sent: Sent<'_>,
    once: &InvocationGrant,
    policy: navigation_guard::Policy,
) -> Result<Value, Value> {
    let navigation = context
        .cdp_with_navigation_policy(
            tab,
            sent.interaction,
            vec![command("Page.navigate", json!({"url":args["url"]}))],
            Some(&policy),
        )
        .await?;
    if navigation.results[0].get("errorText").is_some() {
        return Err(refusal("navigation_failed"));
    }
    context.target().state().unobserved_blank.remove(tab);
    let loader = navigation.results[0]["loaderId"].as_str();
    let deadline = tokio::time::Instant::now() + NAVIGATION_READ_DEADLINE;
    let mut ticks = tokio::time::interval(Duration::from_millis(25));
    let mut observer_deadline = None;
    let landed = loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(refusal("navigation_read_deadline"));
        }
        ticks.tick().await;
        let landed = context.document(tab).await?;
        if loader.is_some_and(|loader| landed.committed.loader_id == loader)
            || (loader.is_none()
                && (landed.committed.url == args["url"].as_str().unwrap()
                    || sent
                        .left_url
                        .is_some_and(|left| landed.committed.url != left)))
        {
            if landed.observer_available {
                break landed;
            }
            if let Some(error_page) = &landed.error_page {
                return Err(error_page.refusal());
            }
            let limit = observer_deadline
                .get_or_insert_with(|| tokio::time::Instant::now() + Duration::from_secs(5));
            // The landing document has committed, so the navigation took
            // effect. A missing observer withholds only the page read and the
            // input baseline, never the navigation's own outcome.
            if tokio::time::Instant::now() >= *limit {
                break landed;
            }
        }
    };
    let landing = origin(&landed.committed.url)?;
    let peer = context.peer_scope(&landing, landed.root_network());
    let load = authorization::Action::Navigate.floor();
    // `once` is the approval for the requested site. A redirect can end on
    // another site the person approved separately, so look for that site's own
    // approval instead of asking whether the first one also covers it.
    let requested = landing == once.origin;
    if !context.granted_with_peer(
        &landing,
        load,
        &BTreeSet::new(),
        requested.then_some(once),
        peer,
    ) {
        return Err(context.landing_refusal(&landing, peer));
    }
    let landing_grant;
    let once = if requested {
        once
    } else {
        landing_grant = context
            .authorize_with_peer(&landing, load, BTreeSet::new(), peer)
            .await?;
        &landing_grant
    };
    let mut reply = json!({"browser":"user","outcome":"ok","tab":tab,"connection_epoch":context.connection,"interaction_epoch":landed.interaction,"input_dispatched":false});
    // Plans carry command results, not the Page/Network event stream
    // the own-browser Tracker uses to establish network quiet.
    reply["settled"] = json!(false);
    reply["settlement_reason"] = json!("settlement isn't observed on the person's browser");
    if args["wait"] == "settle" && landed.observer_available {
        state_text::action_report::mark_settlement(&mut reply, navigation.navigation_settled);
    }
    if navigation.popup {
        reply["popup_activated_briefly"] = json!(true);
    }
    if !landed.observer_available {
        // Without an observer the landed page cannot be read, and its
        // interaction epoch cannot authorize input until a snapshot finds one.
        reply["observer_available"] = json!(false);
        reply["remedy"] = json!("The page changed; take a snapshot before acting.");
        if args["read_page"] == true {
            reply["read_page"] = observer::unavailable(landed.observer_problem);
        }
        return Ok(reply);
    }
    if args["read_page"] == true {
        // The navigation has committed whatever happens to its read, so a
        // read that cannot be taken is reported beside the committed outcome,
        // never as a refusal of the navigation itself.
        reply["read_page"] = match read_landed_page(context, tab, args, landed, once).await {
            Ok(read) => {
                prompts::add(&mut reply, read["needs_person"].clone());
                read
            }
            Err(mut refused) => {
                if refused.get("remedy").is_none() {
                    refused["remedy"] =
                        json!("The page read is not available; take a snapshot of the tab.");
                }
                refused
            }
        };
    } else if let Some(person) = prompts::probe(context, tab, &landed, Some(once)).await {
        prompts::add(&mut reply, person);
    }
    Ok(reply)
}

/// Read the page a navigation landed on. The landing document's observer was
/// confirmed before this read, but a page that is still committing child
/// frames can replace it during the capture. Then wait for the observer once,
/// bounded by [`OBSERVER_WAIT`], and read again if the tab still shows the
/// same committed document, whose site the navigation already authorized.
async fn read_landed_page(
    context: &Context<'_>,
    tab: &str,
    args: &Value,
    landed: Document,
    once: &InvocationGrant,
) -> Result<Value, Value> {
    bind_observer_continuity(landed.observer_continuity);
    let refused = match capture(context, tab, args, &landed, once.into(), None).await {
        Err(refused) if refused["reason"] == "observer_unavailable" => refused,
        read => return read,
    };
    let again = context.observed_document(tab).await?;
    if !again.observer_available || again.committed != landed.committed {
        return Err(refused);
    }
    bind_observer_continuity(again.observer_continuity);
    capture(context, tab, args, &again, once.into(), None).await
}

fn baseline(context: &Context<'_>, tab: &str, document: &Document) -> Snapshot {
    Snapshot {
        route: context.route,
        tab: tab.into(),
        connection: context.connection,
        interaction: document.interaction,
        observer_continuity: document.observer_continuity,
        document: document.committed.clone(),
        refs: BTreeMap::new(),
        outline: None,
        outline_refs: Default::default(),
        image: None,
    }
}

async fn confirm(context: &Context<'_>, tab: &str, expected: &Document) -> Result<Document, Value> {
    let observed = context.document(tab).await?;
    observed.check_observer(Some(expected.observer_continuity))?;
    if observed.committed != expected.committed
        || observed.interaction != expected.interaction
        || observed.frames.len() != expected.frames.len()
        || !observed
            .frames
            .iter()
            .zip(&expected.frames)
            .all(|(a, b)| a.same_document(b))
    {
        return Err(read_again(false));
    }
    Ok(observed)
}

async fn capture(
    context: &Context<'_>,
    tab: &str,
    args: &Value,
    document: &Document,
    grants: frame_privacy::ReadGrants<'_>,
    zoom: Option<&Snapshot>,
) -> Result<Value, Value> {
    let mut retry_document = None;
    for attempt in 0..2 {
        let current = retry_document.as_ref().unwrap_or(document);
        let result = capture_attempt(context, tab, args, current, grants, zoom, attempt != 0)
            .await
            .map_err(|mut reply| {
                // The extension can also refuse with no plan command to name.
                if args.get("zoom").is_some() && reply["detail"]["method"].is_string() {
                    reply["detail"]["step"] = reply["detail"]["method"].clone();
                }
                reply
            });
        if attempt == 0
            && result
                .as_ref()
                .err()
                .is_some_and(|reply| reply["reason"] == "frame_tree_changed")
        {
            let current = context.document(tab).await?;
            if current.committed != document.committed
                || current.interaction != document.interaction
            {
                return Err(read_again(false));
            }
            retry_document = Some(current);
        } else {
            return result;
        }
    }
    unreachable!("the second capture returns its partial result")
}

fn mark_unreadable_frame(
    records: &mut Vec<crate::snapshot_store::AxRecord>,
    record_frames: &mut Vec<String>,
    snapshot: &mut Snapshot,
    facts: &mut HashMap<String, state_text::NodeFacts>,
    frame_id: &str,
    owner_index: Option<usize>,
    name: String,
) {
    let marker = crate::snapshot_store::AxRecord {
        depth: owner_index.map_or(1, |index| records[index].depth),
        role: "StaticText".into(),
        name,
        value: None,
        reference: None,
    };
    if let Some(index) = owner_index {
        // Chrome can include child text without a frame tag in the parent's
        // accessibility capture. Replacing only the owner would leave that
        // unreadable document's text or refs beneath its omission marker.
        let end = records[index + 1..]
            .iter()
            .position(|record| record.depth <= records[index].depth)
            .map_or(records.len(), |offset| index + 1 + offset);
        for record in &records[index..end] {
            if let Some(reference) = &record.reference {
                snapshot.refs.remove(reference);
                facts.remove(reference);
            }
        }
        records.splice(index..end, [marker]);
        record_frames.splice(index..end, [frame_id.to_owned()]);
    } else {
        records.push(marker);
        record_frames.push(frame_id.to_owned());
    }
}

async fn capture_attempt(
    context: &Context<'_>,
    tab: &str,
    args: &Value,
    document: &Document,
    grants: frame_privacy::ReadGrants<'_>,
    zoom: Option<&Snapshot>,
    allow_partial_change: bool,
) -> Result<Value, Value> {
    let id = opaque("us");
    let mut snapshot = baseline(context, tab, document);
    let mut prior_refs = context.target().prior_refs(&snapshot);
    let mut records = Vec::new();
    let mut record_frames = Vec::new();
    let mut frame_owners = BTreeMap::new();
    let mut included_owners = BTreeSet::new();
    let mut failed_frames = BTreeSet::new();
    let mut facts = HashMap::new();
    let mut html = Vec::new();
    let mut landmark_html = BTreeMap::new();
    let mut popup = false;
    let mut ax_truncated = false;
    let mut refs_truncated = false;
    let mut zoom_target = None;
    let mut zoom_notice = String::new();
    let mut omitted_frames = 0;
    let top_origin = origin(&document.committed.url)?;
    // `hidden` covers only child frames, so the top document's own connected
    // address has to be checked separately.
    let top_peer = context.peer_scope(&top_origin, document.root_network());
    let hidden = frame_privacy::hidden(context, document, grants);
    let mut excluded = BTreeSet::new();
    let mut prompt_page = None;
    let zoom_ref = args["zoom"].as_str();
    let expected_zoom =
        zoom.and_then(|snapshot| zoom_ref.and_then(|reference| snapshot.refs.get(reference)));
    if zoom.is_some_and(|snapshot| {
        snapshot.document != document.committed || snapshot.interaction != document.interaction
    }) {
        return Err(read_again(false));
    }
    if expected_zoom.is_some_and(|reference| {
        !document
            .unreadable_frames
            .contains_key(&reference.frame.frame_id)
            && !document
                .frames
                .iter()
                .any(|frame| frame.same_document(&reference.frame))
    }) {
        return Err(refusal("frame_changed"));
    }
    for frame in &document.frames {
        if frame
            .parent_id
            .as_deref()
            .is_some_and(|id| excluded.contains(id))
        {
            excluded.insert(frame.frame_id.as_str());
            continue;
        }
        let frame_peer = context.peer_scope(&frame.origin, frame.network);
        let omit_for_peer = frame.parent_id.is_some()
            && context.restrict_frames(grants.primary)
            && frame_peer != PeerScope::Eligible;
        if records.len() >= crate::snapshot_store::MAX_REFS {
            refs_truncated = true;
        }
        if !grants.covers_with_peer(context, &top_origin, top_peer) {
            return Err(top_peer.refusal());
        }
        let denied = hidden.get(frame.frame_id.as_str()).and_then(Option::as_ref);
        let owner_index = {
            if let Some(parent_id) = &frame.parent_id {
                let parent = document
                    .frames
                    .iter()
                    .find(|parent| &parent.frame_id == parent_id)
                    .ok_or_else(|| refusal("frame_changed"))?;
                let owner = context
                    .cdp_frame(
                        tab,
                        Some(document.interaction),
                        parent,
                        vec![command(
                            "DOM.getFrameOwner",
                            json!({"frameId":frame.frame_id}),
                        )],
                    )
                    .await;
                let owner = match owner {
                    Ok(owner) => owner,
                    Err(reply) if FrameReadFailure::from_reply(&reply).is_some() => {
                        if omit_for_peer {
                            return Err(frame_peer.refusal());
                        }
                        mark_unreadable_frame(
                            &mut records,
                            &mut record_frames,
                            &mut snapshot,
                            &mut facts,
                            &frame.frame_id,
                            None,
                            denied.cloned().unwrap_or_else(|| {
                                FrameReadFailure::from_reply(&reply).unwrap().marker()
                            }),
                        );
                        excluded.insert(frame.frame_id.as_str());
                        omitted_frames += 1;
                        continue;
                    }
                    Err(reply) => return Err(reply),
                };
                let backend = owner.results[0]["backendNodeId"]
                    .as_u64()
                    .ok_or_else(|| protocol_field_error("DOM.getFrameOwner", "backendNodeId"))?;
                let owner_ref = snapshot
                    .refs
                    .iter()
                    .find(|(_, reference)| {
                        reference.frame.same_document(parent)
                            && reference.identity.backend_node_id == backend
                    })
                    .map(|(name, _)| name);
                let index = owner_ref.and_then(|name| {
                    records
                        .iter()
                        .position(|record: &crate::snapshot_store::AxRecord| {
                            record.reference.as_ref() == Some(name)
                        })
                });
                index
            } else {
                None
            }
        };
        if let Some(index) = owner_index {
            if let Some(reference) = &records[index].reference {
                frame_owners.insert(frame.frame_id.clone(), reference.clone());
            }
        }
        if omit_for_peer {
            if owner_index.is_none() {
                // Without a verified owner we cannot remove child text that
                // Chrome can inline in the parent's accessibility tree.
                return Err(frame_peer.refusal());
            }
            mark_unreadable_frame(
                &mut records,
                &mut record_frames,
                &mut snapshot,
                &mut facts,
                &frame.frame_id,
                owner_index,
                "[embedded frame not readable: site approval required]".into(),
            );
            excluded.insert(frame.frame_id.as_str());
            omitted_frames += 1;
            continue;
        }
        if frame.parent_id.is_some() {
            if let Some(marker) = denied.cloned().or_else(|| {
                document
                    .unreadable_frames
                    .get(&frame.frame_id)
                    .copied()
                    .or_else(|| {
                        (owner_index.is_none() || records.len() >= crate::snapshot_store::MAX_REFS)
                            .then_some(FrameReadFailure::Stale)
                    })
                    .map(FrameReadFailure::marker)
            }) {
                mark_unreadable_frame(
                    &mut records,
                    &mut record_frames,
                    &mut snapshot,
                    &mut facts,
                    &frame.frame_id,
                    owner_index,
                    marker,
                );
                excluded.insert(frame.frame_id.as_str());
                omitted_frames += 1;
                continue;
            }
        }
        let plan = context
            .cdp_frame(
                tab,
                Some(document.interaction),
                frame,
                prompts::commands(frame),
            )
            .await;
        let plan = match plan {
            Ok(plan) => plan,
            Err(reply)
                if frame.parent_id.is_some() && FrameReadFailure::from_reply(&reply).is_some() =>
            {
                mark_unreadable_frame(
                    &mut records,
                    &mut record_frames,
                    &mut snapshot,
                    &mut facts,
                    &frame.frame_id,
                    owner_index,
                    FrameReadFailure::from_reply(&reply).unwrap().marker(),
                );
                excluded.insert(frame.frame_id.as_str());
                omitted_frames += 1;
                continue;
            }
            Err(reply) => return Err(reply),
        };
        popup |= plan.popup;
        let nodes = plan.results[1]["nodes"]
            .as_array()
            .ok_or_else(|| protocol_field_error("Accessibility.getFullAXTree", "nodes"))?;
        let dom = plan.results[3]
            .as_object()
            .ok_or_else(|| protocol_error("DOM.getFlattenedDocument", None))?;
        let observation = snapshot_from_capture(
            nodes,
            dom,
            tab,
            &frame.frame_id,
            document.interaction,
            &frame.url,
            &frame.origin,
        )
        .map_err(|_| {
            let mut reply = refusal("snapshot_not_ready");
            reply["remedy"] = json!("Chrome didn't give a complete picture of the page, for example because it's still loading. Take the snapshot again after a moment. If it fails again, tell the person.");
            reply
        });
        let mut observation = match observation {
            Ok(observation) => observation,
            Err(_) if frame.parent_id.is_some() => {
                mark_unreadable_frame(
                    &mut records,
                    &mut record_frames,
                    &mut snapshot,
                    &mut facts,
                    &frame.frame_id,
                    owner_index,
                    FrameReadFailure::Stale.marker(),
                );
                excluded.insert(frame.frame_id.as_str());
                omitted_frames += 1;
                continue;
            }
            Err(reply) => return Err(reply),
        };
        if frame.parent_id.is_none() {
            prompt_page = Some(prompts::Page::from_capture(&observation, dom, frame));
        }
        ax_truncated |= observation.ax_truncated;
        refs_truncated |= observation.refs_truncated;
        let remaining = crate::snapshot_store::MAX_REFS.saturating_sub(records.len());
        if let Some(index) = owner_index {
            if observation.records.is_empty()
                || observation.ax_truncated
                || observation.refs_truncated
                || observation.records.len() > remaining
                || snapshot.refs.len() + observation.refs.len() > crate::snapshot_store::MAX_REFS
            {
                // No child records, or records/refs cut by a capture limit,
                // cannot establish a complete embedded document. Replace the
                // iframe element with an unreadable marker, not just a flag.
                refs_truncated |= observation.records.len() > remaining;
                mark_unreadable_frame(
                    &mut records,
                    &mut record_frames,
                    &mut snapshot,
                    &mut facts,
                    &frame.frame_id,
                    Some(index),
                    FrameReadFailure::Stale.marker(),
                );
                excluded.insert(frame.frame_id.as_str());
                omitted_frames += 1;
                continue;
            }
            if let Some(reference) = &records[index].reference {
                included_owners.insert(reference.clone());
            }
        }
        if observation.records.len() > remaining {
            observation.records.truncate(remaining);
            ax_truncated = true;
            refs_truncated = true;
        }
        let mut renamed = BTreeMap::new();
        let names = AxRoleNames::new(nodes);
        for reference in observation.refs {
            if snapshot.refs.len() >= crate::snapshot_store::MAX_REFS {
                refs_truncated = true;
                continue;
            }
            let Some(mut identity) = reference.backend_identity else {
                continue;
            };
            // The AX projection's frame id comes from Chrome. Never bind a
            // ref from another document into this frame's authorized scope.
            if identity.frame_id != frame.frame_id {
                continue;
            }
            identity.target_id = tab.into();
            // Repeated accessibility nodes for one DOM node share a ref in the
            // first read too, so the next read finds each of them unchanged.
            let fresh = prior_refs
                .document(frame)
                .entry(identity.backend_node_id)
                .or_insert_with(|| {
                    // Never recycle numbers after releasing a route or reconnecting:
                    // a ref from another tab must not accidentally name a local node.
                    format!(
                        "e{}",
                        context
                            .target()
                            .next_ref
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    )
                })
                .clone();
            if expected_zoom.is_some_and(|expected| expected.identity == identity) {
                zoom_target = Some(fresh.clone());
            }
            renamed.insert(reference.captured.reference.clone(), fresh.clone());
            snapshot.refs.insert(
                fresh,
                ShownRef {
                    role_name: names.get(identity.backend_node_id),
                    identity,
                    frame: frame.clone(),
                    classification: reference.classification.ok().map(|record| *record),
                },
            );
        }
        for record in &mut observation.records {
            if let Some(old) = record.reference.take() {
                record.reference = renamed.get(&old).cloned();
            }
            // Refs cannot retain field values after their DOM classification was
            // withheld. The shared renderer also withholds unknown field values.
        }
        for (old, value) in observation.facts {
            if let Some(fresh) = renamed.get(&old) {
                facts.insert(fresh.clone(), value);
            }
        }
        let owners = vec![frame.frame_id.clone(); observation.records.len()];
        if let Some(owner_index) = owner_index {
            let index = owner_index + 1;
            let depth = records[owner_index].depth + 1;
            for record in &mut observation.records {
                record.depth += depth;
            }
            records.splice(index..index, observation.records);
            record_frames.splice(index..index, owners);
        } else {
            records.extend(observation.records);
            record_frames.extend(owners);
        }
        if args["mode"] == "dom_full" {
            if zoom_ref.is_some() && zoom_target.is_none() {
                continue;
            }
            if expected_zoom.is_some_and(|reference| !reference.frame.same_document(frame)) {
                continue;
            }
            let root = expected_zoom
                .map(|reference| reference.identity.backend_node_id)
                .or_else(|| {
                    nodes
                        .first()
                        .and_then(|node| node["backendDOMNodeId"].as_u64())
                });
            let Some(root) = root else {
                if frame.parent_id.is_some() {
                    failed_frames.insert(frame.frame_id.clone());
                    continue;
                }
                return Err(refusal("snapshot_not_ready"));
            };
            let root = if expected_zoom.is_some() {
                let (root, kind) = crate::browser::zoom::enclosing_element(dom, root)
                    .map_err(|_| protocol_field_error("DOM.getFlattenedDocument", "nodes"))?;
                if let (Some(reference), Some(kind)) = (zoom_ref, kind) {
                    zoom_notice = crate::browser::zoom::enclosing_notice(reference, kind);
                }
                root
            } else {
                root
            };
            // Read only outermost landmarks in the requested subtree. Nested
            // landmarks are already held by their parent's markup, and a cap
            // bounds the extra CDP reads on pages with many landmarks.
            let frame_records: Vec<_> = records
                .iter()
                .zip(&record_frames)
                .filter(|(_, owner)| *owner == &frame.frame_id)
                .map(|(record, _)| record)
                .collect();
            let start = zoom_target
                .as_ref()
                .and_then(|target| {
                    frame_records
                        .iter()
                        .position(|record| record.reference.as_ref() == Some(target))
                })
                .unwrap_or(0);
            let mut inside = None;
            let mut landmarks = Vec::new();
            for record in frame_records.iter().skip(start + 1) {
                if record.depth <= frame_records[start].depth {
                    break;
                }
                if inside.is_some_and(|depth| record.depth > depth) {
                    continue;
                }
                inside = None;
                if !dom_layout::is_landmark(&record.role) {
                    continue;
                }
                if let Some(reference) = record
                    .reference
                    .as_ref()
                    .filter(|reference| snapshot.refs.contains_key(*reference))
                {
                    landmarks.push(reference.clone());
                    inside = Some(record.depth);
                    if landmarks.len() == 16 {
                        break;
                    }
                }
            }
            let mut commands = vec![command("DOM.getOuterHTML", json!({"backendNodeId":root}))];
            commands.extend(landmarks.iter().map(|reference| {
                command(
                    "DOM.getOuterHTML",
                    json!({"backendNodeId":snapshot.refs[reference].identity.backend_node_id}),
                )
            }));
            let outer = context
                .cdp_frame(tab, Some(document.interaction), frame, commands)
                .await;
            let outer = match outer {
                Ok(outer) => outer,
                Err(reply)
                    if frame.parent_id.is_some()
                        && FrameReadFailure::from_reply(&reply).is_some() =>
                {
                    failed_frames.insert(frame.frame_id.clone());
                    continue;
                }
                Err(reply) => return Err(reply),
            };
            html.push((
                frame.frame_id.clone(),
                outer.results[0]["outerHTML"]
                    .as_str()
                    .ok_or_else(|| protocol_field_error("DOM.getOuterHTML", "outerHTML"))?
                    .to_owned(),
            ));
            for (reference, result) in landmarks.into_iter().zip(outer.results.iter().skip(1)) {
                landmark_html.insert(
                    reference,
                    result["outerHTML"]
                        .as_str()
                        .ok_or_else(|| protocol_field_error("DOM.getOuterHTML", "outerHTML"))?
                        .to_owned(),
                );
            }
        }
    }
    // A parent AX tree can expose an iframe that neither frame discovery nor
    // auto-attach accounted for. Completeness must be checked against visible
    // owners too; checking only the discovered child list silently loses them.
    let mut index = 0;
    while index < records.len() {
        let record = &records[index];
        if (record.role.eq_ignore_ascii_case("iframe")
            || record.role.eq_ignore_ascii_case("iframepresentational"))
            && !record
                .reference
                .as_ref()
                .is_some_and(|reference| included_owners.contains(reference))
        {
            let frame_id = frame_owners
                .iter()
                .find(|(_, owner)| record.reference.as_ref() == Some(owner))
                .map(|(frame, _)| frame.clone())
                .unwrap_or_else(|| format!("unmapped-owner-{index}"));
            mark_unreadable_frame(
                &mut records,
                &mut record_frames,
                &mut snapshot,
                &mut facts,
                &frame_id,
                Some(index),
                FrameReadFailure::Stale.marker(),
            );
            omitted_frames += 1;
        }
        index += 1;
    }
    let omitted_zoom = expected_zoom.is_some_and(|reference| {
        document
            .unreadable_frames
            .contains_key(&reference.frame.frame_id)
            || records.iter().zip(&record_frames).any(|(record, frame)| {
                frame == &reference.frame.frame_id && frame_privacy::is_marker(&record.name)
            })
            || hidden.contains_key(reference.frame.frame_id.as_str())
    });
    let observed = context.document(tab).await?;
    observed.check_observer(Some(document.observer_continuity))?;
    if observed.committed != document.committed || observed.interaction != document.interaction {
        return Err(read_again(false));
    }
    // The permission can end, and the reported address can change, while the
    // page is being read.
    let observed_peer = context.peer_scope(&top_origin, observed.root_network());
    if !grants.covers_with_peer(context, &top_origin, observed_peer) {
        return Err(observed_peer.refusal());
    }
    if !document
        .frames
        .iter()
        .filter(|frame| frame.parent_id.is_some() && !excluded.contains(frame.frame_id.as_str()))
        .all(|frame| grants.covers_frame(context, frame))
    {
        return Err(refusal("frame_tree_changed"));
    }
    if let Some(requested) = zoom_ref.filter(|_| zoom_target.is_none() && !omitted_zoom) {
        let text = state_text::missing_zoom(
            requested,
            records.iter().filter(|record| {
                record
                    .reference
                    .as_ref()
                    .is_some_and(|name| prior_refs.printed.contains(name))
            }),
        );
        return Ok(
            json!({"browser":"user", "outcome":"ref_not_found", "tab":tab,
            "state_text":text,"input_dispatched":false}),
        );
    }
    let mut changed = failed_frames;
    for frame in document
        .frames
        .iter()
        .chain(&observed.frames)
        .filter(|frame| frame.parent_id.is_some())
    {
        let before = document
            .frames
            .iter()
            .find(|candidate| candidate.frame_id == frame.frame_id);
        let after = observed
            .frames
            .iter()
            .find(|candidate| candidate.frame_id == frame.frame_id);
        if before.zip(after).is_none_or(|(before, after)| {
            !before.same_document(after)
                || (context.restrict_frames(grants.primary) && before.network != after.network)
        }) || document.unreadable_frames.get(&frame.frame_id)
            != observed.unreadable_frames.get(&frame.frame_id)
        {
            changed.insert(frame.frame_id.clone());
        }
    }
    if !changed.is_empty() && !allow_partial_change {
        return Err(refusal("frame_tree_changed"));
    }
    if !changed.is_empty() {
        // A child whose document or verified mapping changes during both read
        // attempts cannot supply current text or refs. Omit its subtree while
        // preserving the unchanged top document and sibling captures.
        for _ in 0..64 {
            let mut added = false;
            for frame in document.frames.iter().chain(&observed.frames) {
                if frame
                    .parent_id
                    .as_ref()
                    .is_some_and(|id| changed.contains(id))
                {
                    added |= changed.insert(frame.frame_id.clone());
                }
            }
            if !added {
                break;
            }
        }
        let affected: Vec<_> = document
            .frames
            .iter()
            .chain(&observed.frames)
            .filter(|frame| {
                changed.contains(&frame.frame_id)
                    && !frame
                        .parent_id
                        .as_ref()
                        .is_some_and(|id| changed.contains(id))
            })
            .cloned()
            .collect();
        let mut marked = BTreeSet::new();
        for frame in affected {
            if !marked.insert(frame.frame_id.clone()) {
                continue;
            }
            let reason = observed
                .unreadable_frames
                .get(&frame.frame_id)
                .copied()
                .unwrap_or(FrameReadFailure::Stale);
            let owner_index = frame_owners
                .get(&frame.frame_id)
                .and_then(|owner| {
                    records
                        .iter()
                        .position(|record| record.reference.as_ref() == Some(owner))
                })
                .or_else(|| record_frames.iter().position(|id| id == &frame.frame_id));
            mark_unreadable_frame(
                &mut records,
                &mut record_frames,
                &mut snapshot,
                &mut facts,
                &frame.frame_id,
                owner_index,
                reason.marker(),
            );
        }
        let mut markers = BTreeSet::new();
        let pairs = std::mem::take(&mut records)
            .into_iter()
            .zip(std::mem::take(&mut record_frames));
        for (record, owner) in pairs {
            if !changed.contains(&owner)
                || (frame_privacy::is_marker(&record.name) && markers.insert(owner.clone()))
            {
                records.push(record);
                record_frames.push(owner);
            }
        }
        snapshot
            .refs
            .retain(|_, reference| !changed.contains(&reference.frame.frame_id));
        facts.retain(|reference, _| snapshot.refs.contains_key(reference));
        html.retain(|(frame, _)| !changed.contains(frame));
        omitted_frames = omitted_frames.max(markers.len());
    }
    let max_bytes = args["max_bytes"]
        .as_u64()
        .unwrap_or(if crate::codemode::program() {
            262_144
        } else {
            5000
        })
        .min(262144) as usize;
    let max_bytes = crate::browser::filtered_wait::text_budget(args, max_bytes);
    let mut filters = Filters {
        text: args["text_filter"].as_str().map(str::to_owned),
        roles: args["role_filter"]
            .as_array()
            .map(|roles| {
                roles
                    .iter()
                    .filter_map(|role| role.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
    };
    if args["mode"] == "ax" {
        // Matching every captured role expands the full accessibility tree
        // through the same renderer that masks protected or unknown values.
        filters.roles = records
            .iter()
            .map(|record| record.role.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
    }
    let (rendered, outline) = state_text::action_report::render(
        &RenderInput {
            records: &records,
            facts: &facts,
            page_url: &document.committed.url,
            snapshot_id: &id,
            zoom: zoom_ref.filter(|_| !omitted_zoom).map(|requested| Zoom {
                requested,
                target: zoom_target.as_deref(),
            }),
            filters: &filters,
            max_bytes,
        },
        &document.committed.loader_id,
        ax_truncated || refs_truncated,
        omitted_frames > 0 || zoom_ref.is_some(),
    );
    if zoom_ref.is_none() {
        snapshot.outline_refs = Arc::new(outline_refs(&snapshot.refs));
        snapshot.outline = Some(outline);
    }
    let filter_matched = rendered.filter_matched;
    let (mut text, mut text_truncated) = if args["mode"] == "dom_full" {
        let mut seen = BTreeSet::new();
        let mut documents = Vec::new();
        for frame in document.frames.iter().chain(&observed.frames) {
            if expected_zoom.is_some_and(|reference| !reference.frame.same_document(frame)) {
                continue;
            }
            if !seen.insert(&frame.frame_id) {
                continue;
            }
            if let Some((marker, _)) = records.iter().zip(&record_frames).find(|(record, owner)| {
                *owner == &frame.frame_id && frame_privacy::is_marker(&record.name)
            }) {
                documents.push(marker.name.as_str());
            } else if let Some((_, html)) = html.iter().find(|(owner, _)| owner == &frame.frame_id)
            {
                documents.push(html.as_str());
            }
        }
        for (record, frame) in records.iter().zip(&record_frames) {
            if !seen.contains(frame)
                && frame_privacy::is_marker(&record.name)
                && expected_zoom.is_none_or(|reference| &reference.frame.frame_id == frame)
            {
                documents.push(record.name.as_str());
            }
        }
        let landmarks: Vec<_> = records
            .iter()
            .filter_map(|record| {
                let reference = record.reference.as_ref()?;
                snapshot.refs.get(reference)?;
                Some((
                    record,
                    reference,
                    dom_layout::strip_frame_owners(
                        landmark_html.get(reference)?,
                        omitted_frames != 0,
                    ),
                ))
            })
            .collect();
        let landmarks: Vec<_> = landmarks
            .iter()
            .map(|(record, reference, markup)| DomLandmark {
                role: &record.role,
                reference,
                markup,
            })
            .collect();
        while zoom_notice.len() > max_bytes {
            zoom_notice.pop();
        }
        let max_bytes = max_bytes.saturating_sub(zoom_notice.len());
        let documents = documents.join("\n");
        let documents = dom_layout::strip_frame_owners(&documents, omitted_frames != 0);
        let layout = dom_layout::lay_out(&documents, &landmarks, max_bytes);
        snapshot
            .refs
            .retain(|reference, _| layout.named_refs.contains(reference));
        (
            format!("{zoom_notice}{}", layout.text),
            layout.omitted_bytes > 0 || layout.omitted_lines > 0,
        )
    } else {
        snapshot
            .refs
            .retain(|reference, _| rendered.printed_refs.contains(reference));
        // AX and actionable reads share the renderer that withholds protected
        // field values. Its output budget can cut an otherwise complete tree.
        (
            rendered.text,
            rendered.cut_bytes > 0 || rendered.cut_lines > 0,
        )
    };
    let approval_markers = records
        .iter()
        .zip(&record_frames)
        .filter_map(|(record, frame)| {
            hidden
                .get(frame.as_str())
                .and_then(Option::as_deref)
                .filter(|marker| *marker == record.name)
        });
    text_truncated |=
        frame_privacy::disclose_missing_markers(&mut text, approval_markers, max_bytes);
    let truncated = ax_truncated || refs_truncated || text_truncated;
    context.target().retain(id.clone(), snapshot);
    let mut reply = json!({"browser":"user","outcome":"ok","tab":tab,"snapshot_id":id,"connection_epoch":context.connection,"interaction_epoch":document.interaction,"state_text":text,"input_dispatched":false,"truncated":truncated,"refs_truncated":refs_truncated});
    if filters.text.is_some() || !filters.roles.is_empty() {
        reply[crate::browser::filtered_wait::MATCH_FIELD] = json!(filter_matched);
    }
    // A committed document and an unchanged interaction epoch do not establish
    // that Chrome has finished loading its page or accessibility tree.
    reply["settled"] = json!(false);
    if omitted_frames != 0 {
        reply["omitted_frames"] = json!(omitted_frames);
    }
    reply["settlement_reason"] = json!("Page settlement is not observed on the person's browser.");
    if ax_truncated || refs_truncated {
        reply["remedy"] = json!(state_text::capture_cut_notice(&filters));
    } else if truncated {
        reply["remedy"] = json!(state_text::BYTE_CUT_NOTICE);
    } else if hidden.values().any(Option::is_some) {
        reply["remedy"] = json!(frame_privacy::APPROVAL_REMEDY);
    } else if args["mode"] != "dom_full"
        && records.iter().all(|record| record.role == "RootWebArea")
    {
        reply["remedy"] = json!(state_text::ROOT_ONLY_NOTICE);
    }
    if popup {
        reply["popup_activated_briefly"] = json!(true);
    }
    if let Some(person) =
        prompt_page.and_then(|page| prompts::observe(context, tab, document, page))
    {
        prompts::add(&mut reply, person);
    }
    Ok(reply)
}

async fn input_document(
    context: &Context<'_>,
    tab: &str,
    snapshot: &Snapshot,
    dispatched: bool,
) -> Result<Document, Value> {
    let observed = context
        .document(tab)
        .await
        .map_err(|reply| prior_input(reply, dispatched))?;
    observed
        .check_observer(Some(snapshot.observer_continuity))
        .map_err(|reply| prior_input(reply, dispatched))?;
    if observed.interaction != snapshot.interaction {
        return Err(epoch_moved(
            dispatched,
            observed.interaction_cause.as_deref(),
        ));
    }
    // A page may push or replace history in response to our focus/input. After
    // this call dispatches input, history alone cannot prove a person intervened.
    // Keep every other document fact and the interaction epoch strict; before
    // the first dispatch, history must still match the read.
    let mut expected = snapshot.document.clone();
    if dispatched {
        expected.entry_id = observed.committed.entry_id;
        expected.current_index = observed.committed.current_index;
        expected.history.clone_from(&observed.committed.history);
    }
    if observed.committed != expected {
        return Err(document_moved(
            dispatched,
            &snapshot.document,
            &observed.committed,
        ));
    }
    Ok(observed)
}

async fn verify_input(
    context: &Context<'_>,
    tab: &str,
    snapshot: &Snapshot,
    frame: &FrameDocument,
    identity: &BackendNodeIdentity,
    expected: (&mut NonTypeClassificationRecord, &input::Destinations),
    check: InputCheck,
) -> Result<(), Value> {
    let (expected, destinations) = expected;
    let dispatched = !matches!(check, InputCheck::PreDispatch);
    let observed = input_document(context, tab, snapshot, dispatched).await?;
    if let Some(reason) = observed.unreadable_frames.get(&frame.frame_id) {
        return Err(prior_input(reason.refusal(), dispatched));
    }
    if !observed
        .frames
        .iter()
        .any(|current| current.same_document(frame))
    {
        let mut reply = refusal("frame_changed");
        reply["input_dispatched"] = json!(dispatched);
        return Err(reply);
    }
    let plan = context
        .cdp_frame(tab, Some(snapshot.interaction), frame, flattened_document())
        .await
        .map_err(|mut reply| {
            if dispatched {
                reply["input_dispatched"] = json!(true);
            }
            reply
        })?;
    let (dom, record) = classify_frame_capture(
        plan.results.last(),
        identity,
        frame,
        snapshot.interaction,
        "verify_input.classify_flattened_document",
    )?;
    if context.key == Some(crate::browser::keys::Key::Enter)
        && record.implicit_submit != expected.implicit_submit
    {
        return Err(prior_input(refusal("classification_changed"), dispatched));
    }
    if context
        .key
        .is_some_and(|key| key.field_refusal(&record).is_some())
    {
        return Err(prior_input(
            type_field_refusal(&record).expect("sensitive field refusal"),
            dispatched,
        ));
    }
    if context.action == "click" {
        crate::browser::navigation::native_select::target_from_capture(dom, identity, &record)
            .map_err(|problem| {
                let mut reply = refusal("target_not_interactive");
                reply["detail"] = json!({"step":"verify_input.native_option","problem":problem});
                prior_input(reply, dispatched)
            })?;
    }
    if record != *expected
        && !(context.action == "type"
            && matches!(check, InputCheck::PostFocus)
            && typing::allows_focus_form_controls(dom, identity, expected, &record))
    {
        let mut reply = classification_changed(expected, &record, check);
        reply["input_dispatched"] = json!(dispatched);
        return Err(reply);
    }
    // Enter must still open the address that was read when the call began. For
    // a click, `verify_click_position` checks that.
    if context.key.is_some()
        && input::destinations(context, dom, &record, &frame.url) != *destinations
    {
        let mut reply = refusal("classification_changed");
        reply["remedy"] = json!("Enter would now open another address than before, so it wasn't pressed. Take a new snapshot before you choose what to open.");
        return Err(prior_input(reply, dispatched));
    }
    if context.action == "type" {
        if let Some(reply) = type_field_refusal(&record) {
            return Err(prior_input(reply, dispatched));
        }
        let target = crate::browser::navigation::type_target_from_capture(dom, identity, &record)
            .map_err(|cause| {
            classification_failure(
                "verify_input.type_target_from_capture",
                &frame.url,
                Some(true),
                &cause.to_string(),
            )
        })?;
        if !crate::browser_type::browser_type_dispatch_eligible(&target)
            || target.classification().credential
            || target.classification().financial
        {
            return Err(refusal("target_not_interactive"));
        }
    }
    input_document(context, tab, snapshot, dispatched).await?;
    // Only a successful check may advance the baseline. Later pre-insertion
    // checks still require exact equality with this post-focus record.
    if record != *expected {
        *expected = record;
    }
    Ok(())
}

fn quad_center(result: &Value, viewport: &Value) -> Result<(f64, f64), Value> {
    let rect = viewport_transform(viewport)?.input_rect();
    for quad in result["quads"]
        .as_array()
        .ok_or_else(|| refusal("no_geometry"))?
    {
        let Some(values) = quad.as_array().filter(|values| values.len() == 8) else {
            continue;
        };
        let numbers = values
            .iter()
            .map(Value::as_f64)
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| refusal("no_geometry"))?;
        let quad = crate::browser::geometry::Quad::new([
            (numbers[0], numbers[1]),
            (numbers[2], numbers[3]),
            (numbers[4], numbers[5]),
            (numbers[6], numbers[7]),
        ]);
        if quad.midpoint().is_err() {
            continue;
        }
        // Content quads and mouse input are viewport CSS pixels. A long link
        // can intersect the viewport while its full quad's center is offscreen.
        // Clip the polygon before selecting a point; never use deprecated
        // device-pixel layout metrics or add the document's scroll offset here.
        let mut polygon = vec![
            (numbers[0], numbers[1]),
            (numbers[2], numbers[3]),
            (numbers[4], numbers[5]),
            (numbers[6], numbers[7]),
        ];
        for (axis, edge, minimum) in [
            (0, rect.x_input_css, true),
            (0, rect.x_input_css + rect.width_input_css, false),
            (1, rect.y_input_css, true),
            (1, rect.y_input_css + rect.height_input_css, false),
        ] {
            let coordinate = |point: (f64, f64)| if axis == 0 { point.0 } else { point.1 };
            let inside = |point| {
                if minimum {
                    coordinate(point) >= edge
                } else {
                    coordinate(point) <= edge
                }
            };
            let mut clipped = Vec::new();
            if let Some(mut previous) = polygon.last().copied() {
                for point in polygon {
                    if inside(previous) != inside(point) {
                        let fraction = (edge - coordinate(previous))
                            / (coordinate(point) - coordinate(previous));
                        clipped.push((
                            previous.0 + fraction * (point.0 - previous.0),
                            previous.1 + fraction * (point.1 - previous.1),
                        ));
                    }
                    if inside(point) {
                        clipped.push(point);
                    }
                    previous = point;
                }
            }
            polygon = clipped;
        }
        if polygon.len() >= 3 {
            let count = polygon.len() as f64;
            let center = polygon.iter().fold((0.0, 0.0), |sum, point| {
                (sum.0 + point.0 / count, sum.1 + point.1 / count)
            });
            if crate::browser::geometry::require_point_in_viewport(center.0, center.1, rect).is_ok()
            {
                return Ok(center);
            }
        }
    }
    Err(refusal("no_geometry"))
}

fn declared_severity(args: &Value) -> Result<Severity, Value> {
    let value = &args["severity"];
    let severity = Severity::new(
        value["tier"]
            .as_u64()
            .ok_or_else(|| invalid("severity", "wrong_type"))? as u8,
        value["credential"]
            .as_bool()
            .ok_or_else(|| invalid("severity", "wrong_type"))?,
        value["financial"]
            .as_bool()
            .ok_or_else(|| invalid("severity", "wrong_type"))?,
    );
    severity
        .validate()
        .map_err(|_| invalid("severity", "out_of_range"))?;
    Ok(severity)
}

mod agent_enforcement;
mod argument_text;
mod chrome_errors;
use chrome_errors::{cdp_error_detail, command_error, CdpError};
mod document_peers;
use document_peers::PeerScope;
mod embedded_blocks;
mod ended_claims;
mod error_page;
mod extension_frame;
mod focus_hold;
pub(crate) use extension_frame::needed as leaves_extension_frame;
pub(crate) use focus_hold::needed as needs_focus_hold;
pub(crate) mod functions;
use revision::extension_revision_mismatch;
#[cfg(test)]
use revision::MINIMUM_EXTENSION_REVISION;
pub(crate) use revision::{
    EXTENSION_OUTDATED_REMEDY, EXTENSION_REVISION, FOCUS_HOLD_MIN_REVISION,
    LEAVE_FRAME_MIN_REVISION, NAVIGATION_GUARD_MIN_REVISION, RELEASE_TAB_MIN_REVISION,
};
mod release_tab;
pub(crate) use release_tab::STATUS_REMEDY as RELEASE_TAB_STATUS_REMEDY;
mod revision;
mod route_work;
mod session_claims;
use session_claims::SessionClaims;
mod frame_privacy;
mod input;
mod landing;
mod navigation_guard;
mod observer;
pub(crate) mod opened_tab;
mod prompts;
mod replacement;
mod screenshot;
mod scroll;
use scroll::{device_pixels_per_css_pixel, scroll};
mod settle;
mod tab_site;
mod typing;
mod unconfirmed_read;
mod unproven;
mod website_offer;

#[cfg(test)]
pub(crate) mod tests;

fn viewport_transform(viewport: &Value) -> Result<crate::coordinate::TransformInputs, Value> {
    let number = |field: &str| {
        viewport[field]
            .as_f64()
            .ok_or_else(|| refusal("viewport_not_ready"))
    };
    let transform = crate::coordinate::TransformInputs::from_values(
        number("offsetX")?,
        number("offsetY")?,
        number("clientWidth")?,
        number("clientHeight")?,
        1.0,
        number("scale")?,
    );
    transform
        .validate()
        .map_err(|_| refusal("viewport_not_ready"))?;
    Ok(transform)
}

fn check_screenshot_viewport(expected: &Value, live: &Value) -> Result<(), Value> {
    viewport_transform(live)?;
    let changes = [
        ("offsetX", "horizontal visual offset"),
        ("offsetY", "vertical visual offset"),
        ("pageX", "horizontal page offset"),
        ("pageY", "vertical page offset"),
        ("clientWidth", "width"),
        ("clientHeight", "height"),
        ("scale", "visual scale"),
        ("zoom", "page zoom"),
    ]
    .into_iter()
    .filter_map(|(key, label)| {
        let before = expected[key].as_f64();
        let after = live[key].as_f64();
        (before != after).then(|| {
            let value = |n: Option<f64>| n.map_or_else(|| "unavailable".into(), |n| n.to_string());
            format!("{label}: {} → {}", value(before), value(after))
        })
    })
    .collect::<Vec<_>>();
    if changes.is_empty() {
        return Ok(());
    }
    let mut reply = refusal("viewport_changed");
    reply["remedy"] = json!(format!(
        "The screenshot's top-level viewport changed ({}). Take a fresh screenshot.",
        changes.join("; ")
    ));
    Err(reply)
}

const CLICK_HIT_CLASSIFICATION_STEP: &str = "verify_click_position.classify_flattened_document";

async fn verify_click_position(
    context: &Context<'_>,
    tab: &str,
    snapshot: &Snapshot,
    frame: &FrameDocument,
    requested: &BackendNodeIdentity,
    expected: (&NonTypeClassificationRecord, Option<&str>),
    position: (f64, f64),
) -> Result<Value, Value> {
    let (expected, destination) = expected;
    let (x, y) = position;
    // User-agent shadow roots are excluded for the reason given at the own
    // browser's `document_hit_params`: an input button's centre would resolve
    // to its internal shadow root, which the flattened document never lists.
    let result = context
        .cdp_frame(
            tab,
            Some(snapshot.interaction),
            frame,
            vec![
                command("Page.getLayoutMetrics", json!({})),
                command(
                    "DOM.getNodeForLocation",
                    json!({"x":x,"y":y,"includeUserAgentShadowDOM":false}),
                ),
            ],
        )
        .await?;
    let viewport = &result.results[0]["cssVisualViewport"];
    if let Some(image) = &snapshot.image {
        // The image covers the top-level viewport; a child has its own bounds.
        if frame.parent_id.is_some() {
            let top = context
                .cdp(
                    tab,
                    Some(snapshot.interaction),
                    vec![command("Page.getLayoutMetrics", json!({}))],
                )
                .await?;
            check_screenshot_viewport(&image.viewport, &top.results[0]["cssVisualViewport"])?;
        } else {
            check_screenshot_viewport(&image.viewport, viewport)?;
        }
    }
    let transform = viewport_transform(viewport)?;
    let rect = transform.input_rect();
    if x < rect.x_input_css
        || y < rect.y_input_css
        || x >= rect.x_input_css + rect.width_input_css
        || y >= rect.y_input_css + rect.height_input_css
    {
        return Err(refusal("point_outside_viewport"));
    }
    let hit = &result.results[1];
    if hit["frameId"] != frame.frame_id {
        let mut reply = refusal("element_intercepted");
        reply["remedy"] = json!("An embedded frame lies over the element you chose. Take a new snapshot to see what it holds. Close it, or use scroll to move the element clear of it, then use the element's ref from a new snapshot.");
        return Err(reply);
    }
    let backend = hit["backendNodeId"]
        .as_u64()
        .ok_or_else(|| refusal("element_intercepted"))?;
    let identity = BackendNodeIdentity::new(tab, &frame.frame_id, backend)
        .map_err(|_| refusal("element_intercepted"))?;
    let dom = context
        .cdp_frame(tab, Some(snapshot.interaction), frame, flattened_document())
        .await?;
    let (capture, mut record) = classify_frame_capture(
        dom.results.last(),
        &identity,
        frame,
        snapshot.interaction,
        CLICK_HIT_CLASSIFICATION_STEP,
    )?;
    if record.activation_target_identity == expected.activation_target_identity {
        // A label or child can resolve to the admitted activation target. The
        // node itself needn't match, but every field describing its effect must.
        record.node_identity.clone_from(&expected.node_identity);
        if record != *expected {
            return Err(classification_changed(
                expected,
                &record,
                InputCheck::PreDispatch,
            ));
        }
        if crate::browser::navigation::click_destination(capture, &record, &frame.url).as_deref()
            != destination
        {
            let mut reply = refusal("classification_changed");
            reply["remedy"] = json!("The link at this position now leads somewhere else, so it wasn't clicked. Take a new snapshot before you choose what to click.");
            return Err(reply);
        }
        return Ok(json!({"backendNodeId":backend,"rowAncestors":[]}));
    }
    let hit = crate::browser::navigation::ClickHit::from_capture(
        capture,
        backend,
        requested.backend_node_id,
    );
    if let Some(path) = hit
        .as_ref()
        .and_then(|hit| hit.row_ancestors(capture, &identity, expected, &record))
    {
        Ok(json!({"backendNodeId":backend,"rowAncestors":path}))
    } else {
        let mut reply = refusal("element_intercepted");
        if let Some(hit) = hit {
            reply["remedy"] = json!(format!("{} is at the click position, over the element you chose. Close it with its own button or with press_key and key escape, or use scroll to move the element clear of it. Then use the element's ref from a new snapshot.", hit.description));
        }
        Err(reply)
    }
}

fn prior_input(mut reply: Value, dispatched: bool) -> Value {
    if dispatched {
        reply["input_dispatched"] = json!(true);
        navigation_guard::mark_effect(&mut reply, false);
    }
    reply
}

/// For a call that ended before the reply about its sent action arrived.
pub(crate) const UNKNOWN_DISPATCH_REMEDY: &str =
    "The action may already have taken effect, so don't repeat it. Take a snapshot to see what happened.";

fn dispatched_outcome(mut reply: Value) -> Value {
    let dispatched = reply.get("input_dispatched");
    // Null means the action was sent but its confirmation was lost.
    let unknown = dispatched == Some(&Value::Null);
    if reply["outcome"] == "refused" && (unknown || dispatched == Some(&json!(true))) {
        // A refusal promises that nothing ran. Once input was or may have been
        // sent, a later failure cannot make that promise or safely invite a retry.
        reply["outcome"] = json!("outcome_unknown");
        if reply["reason"] == "navigation_blocked" {
            return reply;
        }
        let warning = if unknown {
            UNKNOWN_DISPATCH_REMEDY
        } else {
            "The action reached the page and may have worked. Don't repeat it. Take a snapshot to see what happened before you go on."
        };
        let remedy = if reply["reason"] == "observer_unavailable" {
            format!("{warning} {}", reply["remedy"].as_str().unwrap_or_default())
        } else {
            warning.into()
        };
        reply["remedy"] = json!(remedy);
    }
    reply
}

fn runtime_plan(identity: &BackendNodeIdentity, declaration: &str) -> Vec<Value> {
    // A remote object is valid only while this debugger attachment lives.
    // Resolve and consume it in one plan instead of carrying its id past detach.
    vec![
        command(
            "Emulation.setFocusEmulationEnabled",
            json!({"enabled":true}),
        ),
        command("Runtime.enable", json!({})),
        command(
            "DOM.resolveNode",
            json!({"backendNodeId":identity.backend_node_id}),
        ),
        command(
            "Runtime.callFunctionOn",
            json!({"objectId":{"$result":2,"path":["object","objectId"]},"functionDeclaration":declaration,"returnByValue":true}),
        ),
    ]
}
