//! A browser conversation owns one session, so its calls share one execution
//! lane. The lane includes authorization and consent: a successor must observe
//! the page left by its predecessor, not the page before a person approved it.
//!
//! A session whose operation outlived its call is in execution quarantine:
//! calls that would drive it are refused at once rather than queued behind
//! the worker that still holds the lane, except a close of that session,
//! which bypasses the lane to end it. A session whose page may still hold a
//! pressed key or button is in held-input quarantine: an input call first
//! retries the paired release, and is refused if that cannot be confirmed.

use std::cell::RefCell;
use std::future::Future;
use std::time::Duration;

use cerebellum_core::identity::{AcceptedBindFacts, RouteSurface};
use cerebellum_core::journal::message_position_from_request_member;
use serde_json::{json, Value};
use subc_protocol::Frame;

use crate::call_queue::{ConversationPosition, LaneGuard};
use crate::Planes;

// Preserve a full in-call consent park before giving a predecessor time to
// finish. Reserve 60s for browser work: the login bridge already allows a
// 30s queue + 30s reply wait; this also covers a capped 30s launch plus two
// 5s teardown windows. These are operation budgets, not an outer action timer:
// multi-step CDP actions can reuse their deadline for each step.
const QUEUE_WAIT_LIMIT: Duration = crate::computer_grants::CONSENT_PARK_LIMIT
    .saturating_add(crate::user_browser_bridge::QUEUE_DEADLINE)
    .saturating_add(crate::user_browser_bridge::REPLY_DEADLINE);

/// How often a queued call checks again whether its session has entered
/// execution quarantine; nothing announces that.
const QUARANTINE_POLL: Duration = Duration::from_millis(50);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum QueueRefusal {
    Cancelled,
    Draining,
    WaitExpired,
    /// The session this call would drive is quarantined. Nothing was
    /// dispatched for the call.
    TargetBusy {
        /// The browser capability whose result vocabulary the reply uses.
        capability: &'static str,
        /// What to do instead, where the browser isn't the Fonso browser: its
        /// remedies name actions that don't exist in the person's Chrome.
        remedy: Option<&'static str>,
        step: &'static str,
        /// `held_input_unconfirmed` for held-input quarantine; absent for
        /// execution quarantine.
        reason: Option<&'static str>,
        /// The stuck action, or the refused input call.
        call: String,
    },
    /// Fewer than the two permits a call needs (one work, one release) are
    /// free on the browser plane, possibly because stuck workers hold them.
    /// Nothing was dispatched for the call.
    CapacityExhausted {
        /// The browser capability whose result vocabulary the reply uses.
        capability: &'static str,
    },
}

impl QueueRefusal {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Draining => "module_draining",
            Self::WaitExpired => "queue_wait_expired",
            Self::TargetBusy { .. } => "target_busy",
            Self::CapacityExhausted { .. } => "blocking_capacity_exhausted",
        }
    }

    pub(crate) fn remedy(&self) -> &'static str {
        match self {
            Self::WaitExpired => "An earlier action in this conversation is still running, so this call wasn't started. Wait a few seconds, then call again.",
            Self::TargetBusy { remedy: Some(remedy), .. } => remedy,
            Self::TargetBusy { reason: Some(_), .. } => crate::browser_session::HELD_INPUT_REMEDY,
            Self::TargetBusy { reason: None, .. } => "An earlier action in this browser is still running, so this call wasn't started. Wait a few seconds, then call again. If it stays busy, call close and then launch.",
            Self::CapacityExhausted { .. } => "Too many browser calls are still running, so this one wasn't started. Wait a few seconds, then call again.",
            // docs/contracts/turn-stop-cancel-v1.md fixes these bytes.
            _ => "the queued browser call ended before authorization or execution",
        }
    }

    /// The capability and Response body of a refusal that is answered as a
    /// result of that capability rather than as a route error.
    pub(crate) fn response_body(&self) -> Option<(&'static str, Value)> {
        if let Self::CapacityExhausted { capability } = self {
            return Some((
                capability,
                json!({
                    "outcome": "blocking_capacity_exhausted",
                    "detail": {"dispatched": false, "step": "queue", "call": capability},
                    "remedy": self.remedy(),
                }),
            ));
        }
        let Self::TargetBusy {
            capability,
            step,
            reason,
            call,
            ..
        } = self
        else {
            return None;
        };
        let mut detail = json!({"dispatched": false, "step": step, "call": call});
        if let Some(reason) = reason {
            detail["reason"] = json!(reason);
            detail["held_state"] = json!("unknown");
        }
        Some((
            capability,
            json!({"outcome": "target_busy", "detail": detail, "remedy": self.remedy()}),
        ))
    }
}

/// A call on the browser plane that runs blocking work for its conversation.
#[derive(Clone)]
struct SessionCall {
    route_key: String,
    capability: &'static str,
    /// Drives the conversation's own browser session, so execution
    /// quarantine of that session applies to it.
    drives_session: bool,
    /// Sends input to the page, so held-input quarantine applies to it.
    input: bool,
    /// For a close, the session it names.
    close_session: Option<String>,
}

/// Capabilities that drive the session's browser. Other calls that share
/// the lane (launch, grants, the person's own browser) are not refused for a
/// quarantined session.
const SESSION_CAPABILITIES: [&str; 13] = [
    crate::browser::NAVIGATE,
    crate::browser::SNAPSHOT,
    crate::browser::CLICK,
    crate::browser::TYPE,
    crate::browser::SCREENSHOT,
    crate::browser::SCROLL,
    crate::browser::CLICK_POINT,
    crate::browser::WAIT_FOR,
    crate::browser::fill::FILL_LOGIN,
    crate::browser_session::BROWSER_CLOSE,
    crate::management::PRESENT,
    crate::management::RESUME,
    crate::management::IMPORT_LOGIN,
];

/// Capabilities that run blocking browser work without driving the
/// session: a launch, and a login capture in a throwaway browser. Like the
/// session capabilities they take a permit pair at lane acquisition. Calls on
/// the person's own browser and grant management run no blocking browser
/// work and take none.
const LAUNCHING_CAPABILITIES: [&str; 2] = [
    crate::browser_session::BROWSER_LAUNCH,
    crate::management::CAPTURE_LOGIN,
];

/// The capability `name` names, and whether it drives the session.
fn plane_capability(name: &str) -> Option<(&'static str, bool)> {
    SESSION_CAPABILITIES
        .into_iter()
        .find(|capability| *capability == name)
        .map(|capability| (capability, true))
        .or_else(|| {
            LAUNCHING_CAPABILITIES
                .into_iter()
                .find(|capability| *capability == name)
                .map(|capability| (capability, false))
        })
}

#[cfg(test)]
thread_local! { static TEXTS_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

/// The call texts that this queue read on this thread since the last call.
#[cfg(test)]
pub(crate) fn take_texts_read() -> usize {
    TEXTS_READ.with(std::cell::Cell::take)
}

fn read_text(frame: &Frame) -> Option<Value> {
    #[cfg(test)]
    TEXTS_READ.with(|read| read.set(read.get() + 1));
    serde_json::from_slice(&frame.body).ok()
}

/// What a call's text says about its place in the queue. The text can be long and
/// can't change, so it is read once, at the arrival. While the call waits, only the
/// state of the browsers is looked at.
#[derive(Clone)]
struct QueuedCall {
    session: Option<SessionCall>,
    user: Option<UserCall>,
}

/// A call on the person's own browser.
#[derive(Clone)]
struct UserCall {
    tab: Option<String>,
}

fn user_call(body: &Value) -> Option<UserCall> {
    let args = &body["arguments"];
    (body["name"] == crate::flat_tools::BROWSER_USE && args["browser"] == "user").then(|| {
        UserCall {
            tab: args["tab"].as_str().map(str::to_owned),
        }
    })
}

fn session_call(body: &Value, facts: &AcceptedBindFacts) -> Option<SessionCall> {
    let ((capability, drives_session), arguments) = match facts.surface {
        RouteSurface::Tools => {
            let name = body.get("name")?.as_str()?;
            let arguments = body.get("arguments").cloned().unwrap_or(Value::Null);
            if name == crate::flat_tools::BROWSER_USE {
                if arguments["browser"].as_str() == Some("user") {
                    return None;
                }
                let action = arguments.get("action")?.as_str()?;
                let capability = match action {
                    // In the Fonso's own browser this is a navigation.
                    "open_tab" => crate::browser::NAVIGATE,
                    "present" => crate::management::PRESENT,
                    "resume" => crate::management::RESUME,
                    "import_login" => crate::management::IMPORT_LOGIN,
                    "capture_login" => crate::management::CAPTURE_LOGIN,
                    _ => crate::flat_tools::browser_capability(action)?,
                };
                (plane_capability(capability)?, arguments)
            } else {
                (plane_capability(name)?, arguments)
            }
        }
        RouteSurface::Management => (
            plane_capability(body.get("method")?.as_str()?)?,
            body.get("params").cloned().unwrap_or(Value::Null),
        ),
        RouteSurface::Unsupported | RouteSurface::AgentData | RouteSurface::CatalogConsumer => {
            return None;
        }
    };
    Some(SessionCall {
        route_key: facts.identity.conversation_key.clone(),
        capability,
        drives_session,
        input: [
            crate::browser::CLICK,
            crate::browser::TYPE,
            crate::browser::CLICK_POINT,
            crate::browser::SCROLL,
        ]
        .contains(&capability),
        close_session: (capability == crate::browser_session::BROWSER_CLOSE)
            .then(|| arguments["browser_session_id"].as_str().map(str::to_owned))
            .flatten(),
    })
}

/// What execution quarantine means for one call.
enum Quarantined {
    /// A close of the quarantined session runs now, outside the lane that
    /// the stuck worker still holds.
    Bypass,
    Refuse(QueueRefusal),
}

fn user_quarantine(
    call: &UserCall,
    (channel, epoch): (u16, u32),
    planes: &Planes,
) -> Option<Quarantined> {
    if let Some(connection) = planes.user_browser.connected_epoch() {
        planes.user_browser.target().synchronize(connection);
    }
    // A run's user-browser work is recorded under its head's route, so its
    // quarantine is read there too. A run whose head is gone is refused when
    // it is served, with that refusal.
    let route = crate::codemode::user_browser_route(planes, channel, epoch).ok()?;
    planes
        .user_browser
        .target()
        .quarantine(route, call.tab.as_deref())
        .map(Quarantined::Refuse)
}

fn execution_quarantine(call: &SessionCall, planes: &Planes) -> Option<Quarantined> {
    if !call.drives_session {
        return None;
    }
    let quarantine = planes.sessions.execution_quarantine(&call.route_key)?;
    Some(
        if call.close_session.as_deref() == Some(quarantine.browser_session_id.as_str()) {
            Quarantined::Bypass
        } else {
            Quarantined::Refuse(QueueRefusal::TargetBusy {
                capability: call.capability,
                remedy: None,
                step: "queue",
                reason: None,
                call: quarantine.call,
            })
        },
    )
}

/// The state that can stop a call, looked at when it enters and while it waits.
fn quarantine(call: &QueuedCall, route: (u16, u32), planes: &Planes) -> Option<Quarantined> {
    let user = call.user.as_ref();
    user.and_then(|call| user_quarantine(call, route, planes))
        .or_else(|| {
            let session = call.session.as_ref();
            session.and_then(|call| execution_quarantine(call, planes))
        })
}

pub(crate) struct Arrival {
    position: RefCell<Option<ConversationPosition>>,
    call: QueuedCall,
    may_cold_navigate: bool,
}

tokio::task_local! {
    static ARRIVAL: Option<Arrival>;
}

pub(crate) async fn scope<T>(arrival: Option<Arrival>, future: impl Future<Output = T>) -> T {
    ARRIVAL.scope(arrival, future).await
}

pub(crate) fn may_cold_navigate() -> bool {
    ARRIVAL
        .try_with(|arrival| {
            arrival
                .as_ref()
                .is_some_and(|arrival| arrival.may_cold_navigate)
        })
        .unwrap_or(false)
}

/// Reserve in the frame reader without waiting or checking site authority.
/// Status only reads session state and deliberately bypasses the lane, and so
/// does a close of a session in execution quarantine: the stuck worker keeps
/// the lane until it ends, and that close is what ends it.
pub(crate) fn arrive(frame: &Frame, planes: &Planes) -> Option<Arrival> {
    let facts = planes
        .routes
        .get(frame.header.channel, frame.header.epoch)?;
    let body = read_text(frame)?;
    #[cfg(windows)]
    if planes.enforce_windows_browser_refusals() {
        match facts.surface {
            RouteSurface::Tools => {
                let name = body.get("name")?.as_str()?;
                if (!planes.browser_dispatch_admitted()
                    && (name == crate::flat_tools::BROWSER_USE || name.starts_with("browser.")))
                    || crate::windows_withheld::tool_refusal(name, &body["arguments"]).is_some()
                {
                    // Queue checks for the person's browser consult its bridge.
                    // Unavailable calls must never reach those checks.
                    return None;
                }
            }
            RouteSurface::Management => {
                if crate::windows_withheld::management_refusal(body.get("method")?.as_str()?)
                    .is_some()
                {
                    return None;
                }
            }
            RouteSurface::Unsupported | RouteSurface::AgentData | RouteSurface::CatalogConsumer => {
            }
        }
    }
    let queued = match facts.surface {
        RouteSurface::Tools => {
            let name = body.get("name")?.as_str()?;
            if name == crate::flat_tools::BROWSER_USE {
                body["arguments"]["browser"].as_str() == Some("user")
                    || body.get("arguments")?.get("action")?.as_str()? != "status"
            } else {
                name.starts_with("browser.") && name != crate::browser_session::BROWSER_STATUS
            }
        }
        RouteSurface::Management => {
            let method = body.get("method")?.as_str()?;
            method.starts_with("browser.") && method != crate::browser_session::BROWSER_STATUS
        }
        RouteSurface::Unsupported | RouteSurface::AgentData | RouteSurface::CatalogConsumer => {
            false
        }
    };
    if !queued {
        return None;
    }
    let call = QueuedCall {
        session: session_call(&body, &facts),
        user: user_call(&body),
    };
    let bypass = call.session.as_ref().is_some_and(|call| {
        matches!(
            execution_quarantine(call, planes),
            Some(Quarantined::Bypass)
        )
    });
    (!bypass).then(|| {
        // A session that disappears while the request waits must not turn it
        // into a cold start. A resumed call keeps the original observation.
        let may_cold_navigate = facts.surface == RouteSurface::Tools
            && body["name"] == crate::flat_tools::BROWSER_USE
            && matches!(
                body["arguments"]["action"].as_str(),
                Some("navigate" | "open_tab")
            )
            && body["arguments"]["browser"] != "user"
            && crate::browser_held::initial_cold_navigation().unwrap_or_else(|| {
                !planes
                    .sessions
                    .has_open_session(&facts.identity.conversation_key)
            });
        let position = planes.browser_queue.arrive(
            facts.identity.conversation_key,
            message_position_from_request_member(body.get("origin")),
        );
        Arrival {
            position: RefCell::new(Some(position)),
            call,
            may_cold_navigate,
        }
    })
}

/// Only spawned call tasks await tickets. Dropping the acquire future on cancel
/// removes a queued position without authorizing or running the browser action.
/// Report interruption as a route error: browser actions have different frozen
/// result vocabularies, and not all of them have a cancelled result outcome.
/// A quarantine refusal is not reported as a route error: every browser
/// capability's result vocabulary includes `target_busy`, so the caller gets
/// it as that capability's result (see `QueueRefusal::response_body`).
pub(crate) async fn enter(
    frame: &Frame,
    planes: &Planes,
) -> Result<Option<BrowserLane>, QueueRefusal> {
    let Some((ticket, mut queued)) = ARRIVAL
        .try_with(|arrival| {
            let arrival = arrival.as_ref()?;
            let ticket = arrival.position.borrow_mut().take()?;
            Some((ticket, arrival.call.clone()))
        })
        .ok()
        .flatten()
    else {
        return Ok(None);
    };
    let route = (frame.header.channel, frame.header.epoch);
    // The route can have ended since the arrival. Its call drives no session then.
    if planes.routes.get(route.0, route.1).is_none() {
        queued.session = None;
    }
    let call = queued.session.clone();
    match quarantine(&queued, route, planes) {
        Some(Quarantined::Refuse(refusal)) => return Err(refusal),
        Some(Quarantined::Bypass) => return Ok(None),
        None => {}
    }
    let cancel = planes
        .cancellations
        .get((frame.header.channel, frame.header.epoch, frame.header.corr))
        .expect("frame reader registered cancellation");
    let check: QuarantineCheck = {
        let planes = planes.clone();
        Box::new(move || quarantine(&queued, route, &planes))
    };
    let Some(guard) = acquire(ticket, cancel, planes.drain_signal.subscribe(), Some(check)).await?
    else {
        return Ok(None);
    };
    // Taken at lane acquisition, after the queue wait, so a call waiting in
    // the queue holds none. No permit is taken later in the call, so this is
    // the only place capacity can refuse it, always before dispatch.
    let permits = match &call {
        Some(call) => Some(planes.sessions.try_call_permits().ok_or(
            QueueRefusal::CapacityExhausted {
                capability: call.capability,
            },
        )?),
        None => None,
    };
    let lane = BrowserLane {
        _guard: guard,
        _permits: permits,
    };
    if let Some(call) = call.filter(|call| call.input) {
        if !release_held_input(&call, planes).await {
            return Err(QueueRefusal::TargetBusy {
                capability: call.capability,
                remedy: None,
                step: "preflight",
                reason: Some(crate::browser_session::HELD_INPUT_UNCONFIRMED),
                call: call.capability.to_string(),
            });
        }
    }
    Ok(Some(lane))
}

/// What a browser call holds once it reaches its execution lane: the lane,
/// and, for a call that runs blocking browser work, its work and release
/// permits. Both are kept until the task serving the call ends. A call
/// answered by its deadline, a cancel or a drain while its blocking worker
/// still runs keeps them until that worker ends, because its serving task is
/// kept alive until then.
pub(crate) struct BrowserLane {
    _guard: LaneGuard,
    _permits: Option<crate::blocking_permits::CallPermits>,
}

/// With the lane held, so no earlier call of this conversation is running,
/// retry the paired release of any press the page may still hold. Returns
/// whether no press is left held. The release runs on the blocking pool for at
/// most the release budget; one that overruns it is left to finish as a
/// detached worker and the press stays quarantined.
async fn release_held_input(call: &SessionCall, planes: &Planes) -> bool {
    if !planes.sessions.held_input_unconfirmed(&call.route_key) {
        return true;
    }
    let sessions = planes.sessions.clone();
    let route_key = call.route_key.clone();
    let mut release = tokio::task::spawn_blocking(move || {
        sessions.retry_held_release(&route_key, crate::budgets::CDP_RELEASE_MS)
    });
    match tokio::time::timeout(
        Duration::from_millis(crate::budgets::RELEASE_BUDGET_MS),
        &mut release,
    )
    .await
    {
        Ok(released) => released.unwrap_or(false),
        Err(_) => {
            let detached = planes.health.enter_detached_worker();
            tokio::spawn(async move {
                let _detached = detached;
                let _ = release.await;
            });
            false
        }
    }
}

type QuarantineCheck = Box<dyn FnMut() -> Option<Quarantined> + Send>;

async fn acquire(
    ticket: ConversationPosition,
    cancel: crate::CancelHandle,
    mut drain: tokio::sync::watch::Receiver<bool>,
    quarantine: Option<QuarantineCheck>,
) -> Result<Option<LaneGuard>, QueueRefusal> {
    let _queue_wait = crate::tool_display::QueueWait::start();
    let deadline = ticket.wait_deadline(QUEUE_WAIT_LIMIT);
    let quarantined = async {
        let Some(mut check) = quarantine else {
            return std::future::pending().await;
        };
        loop {
            tokio::time::sleep(QUARANTINE_POLL).await;
            if let Some(quarantined) = check() {
                return quarantined;
            }
        }
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(QueueRefusal::Cancelled),
        _ = drain.wait_for(|draining| *draining) => Err(QueueRefusal::Draining),
        _ = tokio::time::sleep_until(deadline) => Err(QueueRefusal::WaitExpired),
        (guard, _) = ticket.acquire() => Ok(Some(guard)),
        quarantined = quarantined => match quarantined {
            Quarantined::Bypass => Ok(None),
            Quarantined::Refuse(refusal) => Err(refusal),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::call_queue::ConversationQueue;

    #[tokio::test]
    async fn ability_methods_never_reserve_or_wait_for_a_browser_ticket() {
        let planes = crate::tests::management_bound_planes(1, 1);
        let request = |method: &str| {
            Frame::build(
                subc_protocol::FrameType::Request,
                subc_protocol::Flags::new(false, subc_protocol::Priority::Interactive, false),
                1,
                1,
                1,
                serde_json::to_vec(&serde_json::json!({"method": method, "params": {}})).unwrap(),
            )
            .unwrap()
        };
        // Hold the same conversation's browser lane throughout every ability
        // request. The browser control proves the route can reserve tickets.
        let browser = arrive(&request("browser.open_grant"), &planes).unwrap();
        let (_holder, _) = browser.position.into_inner().unwrap().acquire().await;
        for method in [
            "ability.describe",
            "ability.call",
            "ability.scope_choices",
            "ability.setup",
            "ability.future",
        ] {
            let frame = request(method);
            let arrival = arrive(&frame, &planes);
            assert!(arrival.is_none(), "{method} reserved a browser ticket");
            let entered = scope(arrival, enter(&frame, &planes)).await.unwrap();
            assert!(entered.is_none(), "{method} acquired a browser lane");
        }
    }

    /// A queue refusal is certified against the refused capability's own
    /// result schema: the fill's, or the advertised browser vocabulary's.
    fn validate(
        capability: &str,
        body: &Value,
    ) -> Result<(), cerebellum_computer::platform::vocabulary::CapabilityResultValidationError>
    {
        if capability == crate::browser::fill::FILL_LOGIN {
            crate::browser::fill::validate_fill_login_result(body)
        } else {
            crate::browser::validate_browser_result(capability, body)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn stuck_browser_holder_expires_queued_call_without_dispatch() {
        assert_eq!(QUEUE_WAIT_LIMIT, Duration::from_secs(180));
        let queue = ConversationQueue::default();
        let (holder, _) = queue.arrive("conversation".into(), None).acquire().await;
        let ticket = queue.arrive("conversation".into(), None);
        let scheduling_delay = Duration::from_secs(10);
        tokio::time::advance(scheduling_delay).await;
        let (drain_tx, drain) = tokio::sync::watch::channel(false);
        let queued = tokio::spawn(acquire(ticket, crate::CancelHandle::pending(), drain, None));
        tokio::task::yield_now().await;
        tokio::time::advance(QUEUE_WAIT_LIMIT - scheduling_delay - Duration::from_millis(1)).await;
        assert!(!queued.is_finished());
        tokio::time::advance(Duration::from_millis(1)).await;
        tokio::task::yield_now().await;
        assert!(queued.is_finished(), "queue deadline did not end the call");
        let refusal = queued.await.unwrap().err().unwrap();
        assert_eq!(refusal, QueueRefusal::WaitExpired);
        assert_eq!(refusal.code(), "queue_wait_expired");
        assert!(refusal.remedy().contains("this call wasn't started"));
        assert!(refusal.remedy().contains("call again"));
        drop(holder);
        assert!(queue.is_empty(), "expired ticket must release its position");
        drop(drain_tx);
    }

    #[tokio::test(start_paused = true)]
    async fn browser_queue_preserves_a_normal_consent_park() {
        let queue = ConversationQueue::default();
        let (holder, _) = queue.arrive("conversation".into(), None).acquire().await;
        let ticket = queue.arrive("conversation".into(), None);
        let (drain_tx, drain) = tokio::sync::watch::channel(false);
        let queued = tokio::spawn(acquire(ticket, crate::CancelHandle::pending(), drain, None));
        tokio::task::yield_now().await;
        tokio::time::advance(crate::computer_grants::CONSENT_PARK_LIMIT).await;
        assert!(
            !queued.is_finished(),
            "normal consent must not expire the successor"
        );
        drop(holder);
        drop(
            queued
                .await
                .unwrap()
                .unwrap()
                .expect("the lane is acquired"),
        );
        assert!(queue.is_empty());
        drop(drain_tx);
    }

    #[test]
    fn quarantine_refusals_are_results_of_the_refused_capability() {
        for capability in [
            crate::browser::NAVIGATE,
            crate::browser::SNAPSHOT,
            crate::browser::CLICK,
            crate::browser::TYPE,
            crate::browser::SCREENSHOT,
            crate::browser::CLICK_POINT,
            crate::browser::fill::FILL_LOGIN,
            crate::browser_session::BROWSER_CLOSE,
        ] {
            assert_eq!(plane_capability(capability), Some((capability, true)));
            for reason in [None, Some(crate::browser_session::HELD_INPUT_UNCONFIRMED)] {
                let refusal = QueueRefusal::TargetBusy {
                    capability,
                    remedy: None,
                    step: "queue",
                    reason,
                    call: "Input.dispatchMouseEvent".into(),
                };
                assert_eq!(refusal.code(), "target_busy");
                let (named, body) = refusal.response_body().unwrap();
                assert_eq!(named, capability);
                validate(capability, &body)
                    .unwrap_or_else(|error| panic!("{capability}: {error} in {body}"));
                assert_eq!(body["outcome"], "target_busy");
                assert_eq!(body["detail"]["dispatched"], false);
                assert_eq!(body["detail"]["call"], "Input.dispatchMouseEvent");
                match reason {
                    Some(reason) => {
                        assert_eq!(body["detail"]["reason"], reason);
                        assert_eq!(body["detail"]["held_state"], "unknown");
                        assert_eq!(body["remedy"], crate::browser_session::HELD_INPUT_REMEDY);
                    }
                    None => assert!(body["detail"].get("reason").is_none(), "{body}"),
                }
            }
        }
        assert!(QueueRefusal::WaitExpired.response_body().is_none());
        assert_eq!(
            plane_capability(crate::browser_session::BROWSER_LAUNCH),
            Some((crate::browser_session::BROWSER_LAUNCH, false)),
            "a launch takes permits but is not refused for a quarantined session"
        );
    }

    #[test]
    fn capacity_refusals_are_results_of_every_capability_that_takes_permits() {
        for capability in SESSION_CAPABILITIES
            .into_iter()
            .chain(LAUNCHING_CAPABILITIES)
        {
            let refusal = QueueRefusal::CapacityExhausted { capability };
            assert_eq!(refusal.code(), "blocking_capacity_exhausted");
            let (named, body) = refusal.response_body().unwrap();
            assert_eq!(named, capability);
            assert_eq!(
                body["detail"],
                json!({"dispatched": false, "step": "queue", "call": capability})
            );
            assert!(body["remedy"]
                .as_str()
                .unwrap()
                .contains("this one wasn't started"));
            validate(capability, &body)
                .unwrap_or_else(|error| panic!("{capability}: {error} in {body}"));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_queued_call_is_refused_or_bypasses_once_its_session_is_quarantined() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        for bypass in [false, true] {
            let queue = ConversationQueue::default();
            let (holder, _) = queue.arrive("conversation".into(), None).acquire().await;
            let ticket = queue.arrive("conversation".into(), None);
            let quarantined = Arc::new(AtomicBool::new(false));
            let seen = Arc::clone(&quarantined);
            let check: QuarantineCheck = Box::new(move || {
                seen.load(Ordering::SeqCst).then(|| {
                    if bypass {
                        Quarantined::Bypass
                    } else {
                        Quarantined::Refuse(QueueRefusal::TargetBusy {
                            capability: crate::browser::NAVIGATE,
                            remedy: None,
                            step: "queue",
                            reason: None,
                            call: "Page.navigate".into(),
                        })
                    }
                })
            });
            let (drain_tx, drain) = tokio::sync::watch::channel(false);
            let queued = tokio::spawn(acquire(
                ticket,
                crate::CancelHandle::pending(),
                drain,
                Some(check),
            ));
            tokio::time::sleep(QUARANTINE_POLL * 3).await;
            assert!(!queued.is_finished(), "a call behind ordinary work waits");
            quarantined.store(true, Ordering::SeqCst);
            tokio::time::sleep(QUARANTINE_POLL * 2).await;
            assert!(queued.is_finished(), "the quarantine was not noticed");
            match queued.await.unwrap() {
                Ok(None) => assert!(bypass),
                Err(refusal) => {
                    assert!(!bypass);
                    assert_eq!(refusal.code(), "target_busy");
                }
                Ok(Some(_)) => panic!("the lane held by the stuck worker was acquired"),
            }
            drop(holder);
            assert!(queue.is_empty(), "the refused call kept its position");
            drop(drain_tx);
        }
    }
}
