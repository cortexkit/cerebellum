//! A run borrows a live, provider-admitted head route, not its bind's session id.

use crate::cingulate_client::card::CardKind;
use crate::cingulate_client::desk::{program as card_program, CardRecords, Ending};
use crate::cingulate_client::route::BoxFuture;
use crate::journal::call_records::{CallRecords, ConsentEnding, ScopeIdentity};
use crate::request_cancellations::CallCancellation;
use crate::{AcceptedBindFacts, RouteBindings};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use subc_protocol::scope::{ParentState, ScopeKind, ScopeParent, ScopeStamp};
use subc_protocol::Principal;

type CallKey = (String, String);
struct InFlight {
    scope: Option<ScopeIdentity>,
    program: bool,
    cancel: CallCancellation,
    person_stop: Option<Arc<AtomicBool>>,
}

/// Live interruption is separate from durable call history. Exact carrier keys
/// prevent a withdrawal from discovering or cancelling another module's call.
#[derive(Clone, Default)]
pub(crate) struct RunCalls(Arc<Mutex<HashMap<CallKey, InFlight>>>);

pub(crate) struct RunCall {
    registry: RunCalls,
    key: CallKey,
    handle: crate::CancelHandle,
}

impl RunCalls {
    pub(crate) fn register(
        &self,
        facts: &AcceptedBindFacts,
        key: &str,
        cancel: Option<CallCancellation>,
    ) -> Option<RunCall> {
        let cancel = cancel?;
        let scope = facts.scope.as_ref().map(ScopeIdentity::from_stamp);
        let program = facts.codemode_head.is_some();
        if program && scope.is_none() {
            return None;
        }
        let key = (
            crate::journal::call_records::principal_label(facts.principal.as_ref()),
            key.to_owned(),
        );
        let mut calls = self.0.lock().unwrap();
        if calls.contains_key(&key) {
            return None;
        }
        let handle = cancel.handle.clone();
        let person_stop = card_program::PERSON_STOP.try_with(Arc::clone).ok();
        calls.insert(
            key.clone(),
            InFlight {
                scope,
                program,
                cancel,
                person_stop,
            },
        );
        Some(RunCall {
            registry: self.clone(),
            key,
            handle,
        })
    }

    pub(crate) fn cancellation(
        &self,
        carrier: &str,
        key: &str,
        scope: Option<&ScopeIdentity>,
        person_stopped: bool,
    ) -> Option<CallCancellation> {
        self.0
            .lock()
            .unwrap()
            .get(&(carrier.to_owned(), key.to_owned()))
            .filter(|call| (person_stopped || call.program) && call.scope.as_ref() == scope)
            .map(|call| {
                if let Some(person_stop) = call.person_stop.as_ref().filter(|_| person_stopped) {
                    person_stop.store(true, Ordering::Release);
                }
                call.cancel.clone()
            })
    }
}

impl Drop for RunCall {
    fn drop(&mut self) {
        let mut calls = self.registry.0.lock().unwrap();
        if calls
            .get(&self.key)
            .is_some_and(|call| call.cancel.handle.same_signal(&self.handle))
        {
            calls.remove(&self.key);
        }
    }
}

tokio::task_local! {
    pub(crate) static CALL_MODE: subc_protocol::call_mode::CallMode;
    pub(crate) static CALL_DETAIL: RefCell<Option<Value>>;
    pub(crate) static REQUEST_CANCEL: Option<CallCancellation>;
}

impl CardRecords for CallRecords {
    fn holds_consent(&self, id: &str) -> bool {
        CallRecords::holds_consent(self, id)
    }

    fn has_pending_consents(&self) -> bool {
        CallRecords::has_pending_consents(self)
    }

    fn finish_consent(&self, id: &str, ending: ConsentEnding) -> Result<(), String> {
        CallRecords::finish_consent(self, id, ending, crate::wall_clock_ms())
            .map_err(|error| error.to_string())
    }

    fn cancelled_by_frame(&self) -> bool {
        matches!(
            CALL_MODE.try_with(Clone::clone),
            Ok(subc_protocol::call_mode::CallMode::Classic)
        ) && crate::call_context::current_call_key().is_some()
            && REQUEST_CANCEL
                .try_with(|cancel| {
                    cancel
                        .as_ref()
                        .is_some_and(CallCancellation::cancelled_by_frame)
                })
                .unwrap_or(false)
    }

    fn note_cancelled_wait(&self, id: &str) {
        let Some(key) = crate::call_context::current_call_key() else {
            return;
        };
        let Some(carrier) = cerebellum_core::reply_notes::RESULT_BIND
            .try_with(|bind| {
                bind.as_ref().map(|(_, bind)| {
                    crate::journal::call_records::principal_label(bind.principal.as_ref())
                })
            })
            .ok()
            .flatten()
        else {
            return;
        };
        self.note_cancelled_wait(&carrier, &key, id);
    }
}

impl card_program::ProgramWait for CallRecords {
    fn active(&self) -> bool {
        active()
    }

    fn accepts_held(&self) -> bool {
        accepts_held()
    }

    fn ends_on_card(&self) -> bool {
        ends_on_card()
    }

    fn prepare(self: Arc<Self>, id: &str, kind: CardKind) -> BoxFuture<'_, Result<(), Ending>> {
        Box::pin(prepare_consent(self, id, kind))
    }

    fn app(&self, bundle: &str) {
        app(bundle);
    }

    fn origin(&self, origin: &str) {
        note_origin(origin);
    }
}

pub(crate) fn with_program_wait<F: std::future::Future>(
    calls: Arc<CallRecords>,
    dispatch: F,
) -> impl std::future::Future<Output = F::Output> {
    card_program::PROGRAM_WAIT.scope(calls, dispatch)
}

pub(crate) fn with_card_records<F: std::future::Future>(
    calls: Arc<CallRecords>,
    dispatch: F,
) -> impl std::future::Future<Output = F::Output> {
    card_program::CALL_RECORDS.scope(calls, dispatch)
}

pub(crate) fn program() -> bool {
    CALL_MODE
        .try_with(|mode| *mode == subc_protocol::call_mode::CallMode::Codemode)
        .unwrap_or(false)
}

pub(crate) fn active() -> bool {
    CALL_DETAIL
        .try_with(|detail| detail.borrow().is_some())
        .unwrap_or(false)
}

fn app(bundle: &str) {
    let _ = CALL_DETAIL.try_with(|detail| {
        if let Some(detail) = detail.borrow_mut().as_mut() {
            detail["app"] = json!(bundle);
        }
    });
}

/// Name the site a held or refused codemode step is about, when the call's
/// arguments did not (a user-browser read names a tab, not a site).
pub(crate) fn origin(origin: &str) {
    if !card_program::note_program_origin(origin) {
        note_origin(origin);
    }
}

fn note_origin(origin: &str) {
    crate::tool_display::site(origin);
    let _ = CALL_DETAIL.try_with(|detail| {
        if let Some(detail) = detail.borrow_mut().as_mut() {
            detail["origin"] = json!(origin);
        }
    });
}

pub(crate) fn legacy_run(facts: &AcceptedBindFacts) -> bool {
    facts.codemode_head.is_none()
        && (facts.call_mode == subc_protocol::call_mode::CallMode::Codemode
            || facts
                .scope
                .as_ref()
                .is_some_and(|stamp| stamp.attributes.run_id.is_some()))
}

pub(crate) fn call_detail(
    frame: &subc_protocol::Frame,
    facts: &AcceptedBindFacts,
) -> Option<Value> {
    facts.codemode_head.as_ref()?;
    let request: Value = serde_json::from_slice(&frame.body).ok()?;
    // Ability consent saves permission only. Its pending reply is not a
    // suspended program step and cannot promise a late result.
    if request["name"] == crate::flat_tools::ABILITY_USE {
        return None;
    }
    let args = request.get("arguments").or_else(|| request.get("params"))?;
    let action = args["action"]
        .as_str()
        .or_else(|| request["method"].as_str())
        .or_else(|| {
            request["name"]
                .as_str()
                .and_then(|name| name.split_once('.').map(|(_, action)| action))
        })?;
    let mut detail = json!({"action":action});
    if let Some(origin) = args
        .get("origin")
        .or_else(|| args["origins"].get(0))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            args.get("url")
                .or_else(|| args.get("login_url"))?
                .as_str()
                .and_then(crate::classification::canonical_origin_from_url)
        })
    {
        detail["origin"] = json!(origin);
    }
    if let Some(app) = args
        .get("target")
        .or_else(|| args.get("app"))
        .or_else(|| args.get("bundle_identity"))
    {
        detail["app"] = app.clone();
    }
    Some(detail)
}

/// Whether a late answer follows this reply once the person has signed in. The
/// agent's own browser watches the login page and sends one. In the person's
/// Chrome nothing watches: `presented` there is the final answer, and the agent
/// reads or resumes when it likes. Marking it as held would park the program
/// until its limit for waiting on a person.
pub(crate) fn awaits_login(reply: &Value) -> bool {
    match reply["outcome"].as_str() {
        Some("login_pending") => true,
        Some("presented") => reply["browser"] != "user",
        _ => false,
    }
}

/// The route bind's consumer capabilities choose the held reader, not call_mode.
/// The validated envelope call_key addresses the promised durable late answer.
pub(crate) fn held(reply: &Value) -> Option<cortexkit_role_tool_provider::result::HeldReply> {
    use cortexkit_role_tool_provider::result::HeldReply;
    if !accepts_held() {
        return None;
    }
    let reason = match reply["outcome"].as_str()? {
        "consent_pending" => "consent",
        _ if awaits_login(reply) => "login_handoff",
        "capture_pending" => "login_capture",
        _ => return None,
    };
    let mut detail = CALL_DETAIL.with(|detail| detail.borrow().clone().unwrap());
    for key in ["ask_id", "kind", "origin", "app", "expires_in_ms"] {
        if let Some(value) = reply.get(key) {
            detail[key] = value.clone();
        }
    }
    Some(HeldReply::new(reason).with_detail(detail.as_object().unwrap().clone()))
}

pub(crate) fn accepts_held() -> bool {
    active()
        && crate::call_context::current_call_key().is_some()
        && cerebellum_core::reply_notes::RESULT_BIND
            .try_with(|binding| {
                binding.as_ref().is_some_and(|(tool, bind)| {
                    matches!(
                        tool.as_str(),
                        crate::flat_tools::BROWSER_USE | crate::flat_tools::COMPUTER_USE
                    ) && cortexkit_role_tool_provider::consumer_reads_held_reply_v1(
                        bind.consumer_capabilities(),
                    )
                })
            })
            .unwrap_or(false)
}

/// Whether a program's call ends with its pending reply: its caller cannot
/// suspend, so nothing resumes when the person answers and the card must be
/// detached at once, as for any other call that stops waiting.
pub(crate) fn ends_on_card() -> bool {
    active() && !accepts_held()
}

/// Whether a program's call is still suspended on this card. False outside a
/// tool call, where no call records are in scope.
pub(crate) use card_program::program_holds;

/// Give a suspended program the same next step whatever card it waits for.
/// The flows word their pending replies for a call that is over: the agent is
/// woken and calls again. A held call does neither, it goes on by itself.
pub(crate) fn word_held_consent(reply: &mut Value) {
    if reply["outcome"] == "consent_pending" && reply["remedy"].is_string() {
        reply["remedy"] = json!(crate::website_grants::website_offer::WEBSITE_PENDING_REMEDY);
    }
}

/// Called while the consent desk's session lock is held, including when joining
/// an existing card. A competing inbound drain cannot acknowledge the answer
/// before this call's durable obligation exists. Callers go through
/// `DeskSession::hold_for_program`, which also accounts for the card's detach.
async fn prepare_consent(
    calls: Arc<CallRecords>,
    ask_id: &str,
    kind: CardKind,
) -> Result<(), Ending> {
    if !accepts_held() {
        return Ok(());
    }
    CALL_DETAIL.with(|detail| detail.borrow_mut().as_mut().unwrap()["kind"] = json!(kind));
    // A management request can have program detail but does not install tool call records.
    card_program::CALL_RECORDS
        .try_with(|_| ())
        .map_err(|_| Ending::DeliveryFailed)?;
    let principal = cerebellum_core::reply_notes::RESULT_BIND.with(|binding| {
        crate::journal::call_records::principal_label(
            binding.as_ref().unwrap().1.principal.as_ref(),
        )
    });
    let key = crate::call_context::current_call_key().unwrap();
    let ask_id = ask_id.to_owned();
    let person_stop = card_program::PERSON_STOP.try_with(Arc::clone).ok();
    tokio::task::spawn_blocking(move || {
        let stopped = || {
            person_stop
                .as_ref()
                .is_some_and(|stop| stop.load(Ordering::Acquire))
        };
        if !stopped() {
            calls
                .hold_consent(&principal, &key, &ask_id, crate::wall_clock_ms())
                .map_err(|_| Ending::DeliveryFailed)?;
            if !stopped() {
                return Ok(());
            }
            let _ = calls.abandon_held_call(&principal, &key, crate::wall_clock_ms());
        }
        Err(Ending::NoCard(
            crate::cingulate_client::desk::NoCard::CallEnded,
        ))
    })
    .await
    .map_err(|_| Ending::DeliveryFailed)?
}

/// Older carriers cannot suspend on a domain pending reply. Preserve their
/// terminal refusal until the route declares the held-reply reader.
pub(crate) fn unsupported(reply: Value) -> Value {
    let login = awaits_login(&reply);
    let pending = login
        || reply["outcome"]
            .as_str()
            .is_some_and(|outcome| outcome.ends_with("_pending"));
    if !active() || !pending {
        return reply;
    }
    let mut detail =
        CALL_DETAIL.with(|detail| detail.borrow().clone().expect("active codemode call"));
    detail["step"] = json!(match reply["outcome"].as_str() {
        _ if login => "login_handoff",
        Some("capture_pending") => "login_capture",
        _ => "consent",
    });
    if let Some(origin) = reply.get("origin").or_else(|| reply["origins"].get(0)) {
        detail["origin"] = origin.clone();
    }
    if let Some(ask) = reply.get("ask_id") {
        detail["ask_id"] = ask.clone();
    }
    json!({"outcome":"held_unsupported", "detail":detail,
        "remedy":"This step needs the person, and this program can't wait for them. Make this call directly, outside the program."})
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ParentRefusal {
    NotLinked,
    NoLiveHead,
    AgentMismatch,
    /// The head is live, but none of its routes serves tools, so there is no
    /// route its user-browser claims and snapshots could be kept under.
    NoHeadToolsRoute,
}

impl ParentRefusal {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::NotLinked => "run_parent_not_linked",
            Self::NoLiveHead | Self::NoHeadToolsRoute => "run_parent_unavailable",
            Self::AgentMismatch => "run_agent_mismatch",
        }
    }

    pub(crate) fn message(&self) -> &'static str {
        match self {
            Self::NotLinked => "the run requires a linked parent head scope",
            Self::NoLiveHead => {
                "the parent has no live admitted cerebellum head route at that epoch"
            }
            Self::AgentMismatch => "the run agent differs from the admitted head route's agent",
            Self::NoHeadToolsRoute => {
                "the agent has no open tool route to keep its work in the person's Chrome under"
            }
        }
    }
}

/// The admitted head a run borrows, re-resolved for this request. `Ok(None)`
/// for a route that is not a run. Every request on a run route goes through
/// this check.
pub(crate) fn live_head(
    planes: &crate::Planes,
    facts: &AcceptedBindFacts,
) -> Result<Option<AcceptedBindFacts>, ParentRefusal> {
    if facts.codemode_head.is_none() {
        return Ok(None);
    }
    let head = planes.routes.run_head_in_conversation(
        facts.scope.as_ref().expect("admitted run stamp"),
        Some(&facts.identity.conversation_key),
    )?;
    if head
        .scope
        .as_ref()
        .is_some_and(|stamp| planes.scopes.is_superseded(stamp))
    {
        return Err(ParentRefusal::NoLiveHead);
    }
    Ok(Some(head))
}

/// The route whose claims, snapshots, element refs and quarantine a request on
/// (`channel`, `epoch`) uses in the person's own Chrome. A head's direct calls
/// (relay or runner) and its codemode runs all use one route key, kept for the
/// head's scope, so they see the same handed-over tabs. The
/// person lends tabs to the agent, so this custody survives a chat epoch
/// change, unlike the agent's own browser session. Other scopes keep their
/// inbound route key; conversation identity alone confers no tab access.
pub(crate) fn user_browser_route(
    planes: &crate::Planes,
    channel: u16,
    epoch: u32,
) -> Result<crate::user_browser_bridge::Route, ParentRefusal> {
    let own = crate::user_browser_bridge::Route { channel, epoch };
    let Some(facts) = planes.routes.get(channel, epoch) else {
        return Ok(own);
    };
    let head = live_head(planes, &facts)?;
    let run = head.is_some();
    let heads = if run {
        planes
            .routes
            .head_routes(facts.scope.as_ref().expect("admitted run stamp"))?
    } else {
        let Some(scope) = admitted_head_scope(&facts) else {
            return Ok(own);
        };
        if planes.scopes.is_superseded(scope) {
            return Ok(own);
        }
        planes.routes.routes_under_head(&ScopeParent::new(
            scope.owner.clone(),
            scope.scope_ref.clone(),
            scope.scope_epoch,
        ))
    };
    match head_tools_route(&heads) {
        Some(route) => {
            let scope =
                admitted_head_scope(head.as_ref().unwrap_or(&facts)).expect("admitted head scope");
            Ok(planes.user_browser.target().session_route(scope, route))
        }
        None if run => Err(ParentRefusal::NoHeadToolsRoute),
        None => Ok(own),
    }
}

/// Keep direct head calls and linked runs behind the same admission checks.
pub(crate) fn admitted_head_scope(facts: &AcceptedBindFacts) -> Option<&ScopeStamp> {
    facts.scope.as_ref().filter(|stamp| {
        stamp.kind == ScopeKind::Head
            && stamp.owner_authorized
            && cerebellum_core::principal::is_prefrontal(&stamp.owner)
            && stamp.attributes.run_id.is_none()
            && stamp.attributes.flow_id.is_none()
            && (cerebellum_core::principal::admits_session_calls(&facts.principal)
                || facts.is_runner_head_route())
            && facts.agent_project_id_attested
            && facts.session_kind_attested
            && stamp.attributes.agent_id.as_deref()
                == Some(facts.identity.agent_project_id.as_str())
    })
}

/// One bound route of a run's head.
struct HeadRoute {
    route: crate::user_browser_bridge::Route,
    /// When the route's bind was accepted; lower is older.
    bound: u64,
    facts: AcceptedBindFacts,
}

/// Choose the initial bridge alias for a head that has not used this browser yet.
///
/// Only a tools-surface route can be that route, since management routes never
/// serve `browser_use`. Among tools routes the oldest-bound one is chosen.
/// Once retained by the session, that alias survives route closure and a newer
/// scope epoch for the same session. Its channel and epoch identify bridge
/// custody, not a live transport.
/// Channel numbers say nothing about which route was bound first.
fn head_tools_route(heads: &[HeadRoute]) -> Option<crate::user_browser_bridge::Route> {
    heads
        .iter()
        .filter(|head| head.facts.surface == crate::RouteSurface::Tools)
        .min_by_key(|head| head.bound)
        .map(|head| head.route)
}

impl RouteBindings {
    pub(crate) fn has_user_browser_session(&self, owner: &str, scope_ref: &str) -> bool {
        self.inner
            .read()
            .expect("route bindings lock poisoned")
            .values()
            .any(|facts| {
                admitted_head_scope(facts.head_context()).is_some_and(|scope| {
                    serde_json::from_str::<Principal>(owner).is_ok_and(|owner| {
                        scope.owner == cerebellum_core::principal::read_legacy_scope_owner(&owner)
                    }) && scope.scope_ref == scope_ref
                })
            })
    }
    pub(crate) fn run_head(&self, run: &ScopeStamp) -> Result<AcceptedBindFacts, ParentRefusal> {
        self.run_head_in_conversation(run, None)
    }

    fn run_head_in_conversation(
        &self,
        run: &ScopeStamp,
        conversation_key: Option<&str>,
    ) -> Result<AcceptedBindFacts, ParentRefusal> {
        let heads = self.head_routes(run)?;
        // A relay and a runner can be open under the same head but use
        // different conversation keys. A live run must not change its key.
        let head = heads
            .into_iter()
            .map(|head| head.facts)
            .find(|head| conversation_key.is_none_or(|key| key == head.identity.conversation_key))
            .ok_or(ParentRefusal::NoLiveHead)?;
        if run.attributes.agent_id.as_deref() != Some(head.identity.agent_project_id.as_str()) {
            return Err(ParentRefusal::AgentMismatch);
        }
        Ok(head)
    }

    /// Every bound route of the run's linked, admitted head, of any surface,
    /// sorted by (channel, epoch).
    fn head_routes(&self, run: &ScopeStamp) -> Result<Vec<HeadRoute>, ParentRefusal> {
        if run.parent_state != Some(ParentState::Linked) {
            return Err(ParentRefusal::NotLinked);
        }
        let parent = run.parent.as_ref().ok_or(ParentRefusal::NoLiveHead)?;
        Ok(self.routes_under_head(parent))
    }

    fn routes_under_head(&self, parent: &ScopeParent) -> Vec<HeadRoute> {
        let routes = self.inner.read().expect("route bindings lock poisoned");
        let mut heads = routes
            .iter()
            .filter(|(_, facts)| {
                admitted_head_scope(facts).is_some_and(|stamp| {
                    stamp.owner == parent.owner
                        && stamp.scope_ref == parent.scope_ref
                        && stamp.scope_epoch == parent.scope_epoch
                })
            })
            .map(|(&(channel, epoch), facts)| HeadRoute {
                route: crate::user_browser_bridge::Route { channel, epoch },
                bound: self.bind_sequence(channel, epoch).unwrap_or(u64::MAX),
                facts: facts.clone(),
            })
            .collect::<Vec<_>>();
        // A head may have several routes. Choose consistently at run bind,
        // not whichever hash entry happens first.
        heads.sort_by_key(|head| head.route);
        heads
    }
}

#[cfg(test)]
mod prefrontal_alias_tests;

#[cfg(test)]
mod runner_tests {
    use super::*;
    use subc_protocol::scope::ScopeAttributes;
    use subc_protocol::{BindIdentity, RouteTarget};

    #[test]
    fn run_borrows_a_runner_head_and_survives_one_route_closing() {
        let owner = Principal::Reserved {
            module_id: "prefrontal".into(),
        };
        let agent = ScopeAttributes::new()
            .with_agent_id(Some("agent".into()))
            .with_delegates(true);
        let stamp = ScopeStamp::new(owner.clone(), "chat", 7, ScopeKind::Head)
            .with_owner_authorized(true)
            .with_attributes(agent.clone());
        let head = AcceptedBindFacts::from_bind(
            &BindIdentity::new("test", "chat"),
            Some(Principal::Reserved {
                module_id: "thalamus-harness".into(),
            }),
            None,
            None,
            &RouteTarget::ToolProvider {
                module_id: "cerebellum".into(),
            },
        )
        .with_scope(Some(stamp.clone()));
        let routes = RouteBindings::default();
        routes.insert(10, 1, head.clone());
        routes.insert(9, 1, head.clone());
        let mut run = ScopeStamp::new(owner.clone(), "run", 1, ScopeKind::Ephemeral)
            .with_attributes(agent.with_run_id(Some("run".into())))
            .with_parent(Some(ScopeParent::new(owner, "chat", 7)))
            .with_parent_state(Some(ParentState::Linked));
        assert_eq!(routes.run_head(&run), Ok(head.clone()));
        let relay = AcceptedBindFacts::from_bind(
            &BindIdentity::new("test", "relay-chat"),
            Some(stamp.owner.clone()),
            None,
            None,
            &RouteTarget::ToolProvider {
                module_id: "cerebellum".into(),
            },
        )
        .with_scope(Some(stamp));
        routes.insert(8, 1, relay.clone());
        assert_eq!(routes.run_head(&run), Ok(relay));
        let admitted_conversation = Some(head.identity.conversation_key.as_str());
        assert_eq!(
            routes.run_head_in_conversation(&run, admitted_conversation),
            Ok(head.clone())
        );
        routes.remove(9, 1);
        assert_eq!(
            routes.run_head_in_conversation(&run, admitted_conversation),
            Ok(head.clone())
        );
        routes.remove(8, 1);
        run.attributes.agent_id = Some("other-agent".into());
        assert_eq!(routes.run_head(&run), Err(ParentRefusal::AgentMismatch));
        run.attributes.agent_id = Some("agent".into());
        run.parent.as_mut().unwrap().scope_epoch += 1;
        assert_eq!(routes.run_head(&run), Err(ParentRefusal::NoLiveHead));
        run.parent.as_mut().unwrap().scope_epoch -= 1;
        run.parent_state = None;
        assert_eq!(routes.run_head(&run), Err(ParentRefusal::NotLinked));
        run.parent_state = Some(ParentState::Linked);
        routes.remove(10, 1);
        assert_eq!(routes.run_head(&run), Err(ParentRefusal::NoLiveHead));
    }
}
