//! Authenticated user-browser transport and non-replaying action lifecycle.
//!
//! Transport admission checks peer identity before reading the framed hello.
//! After admission, each relay contains a closed [`Message`]: `id`, `epoch`,
//! and a `body` tagged by `type`. The server sends Attach with a command, waits
//! for Attached, sends Dispatch exactly once, waits for Dispatched, then waits
//! for Completed/Refused. An extension must not execute input during Attach.
//! Dispatched and every terminal acknowledgement report `input_dispatched`.
//! Completed, Refused and Cancelled acknowledge debugger detachment as well.
//!
//! A large result uses ReplyStart (UTF-8 JSON byte count), ordered ReplyChunk
//! strings, then ReplyEnd. Each chunk and the whole transfer have independent
//! bounded deadlines. A result is not exposed until it is complete. No message
//! may exceed 1 MiB when serialized for Chrome. Commands above that limit are
//! refused locally rather than split or partially executed.
//!
//! Before the first Attach of a connection the server sends Contract, with id 0,
//! so that a newer extension keeps to the contract this service speaks.
//!
//! Cancel stops attachment, input and chunk production; the extension replies
//! Cancelled only after detaching. Goodbye also releases the named route's
//! claims, without closing tabs. Another action must never run beside a
//! possibly attached one, so nothing is attached until the acknowledgement
//! comes. The caller is answered before that if it takes longer (see
//! `late_proof`); if it doesn't come at all, the connection is closed. Socket
//! loss makes the extension detach and stop all work. Neither endpoint retries
//! commands, including after a new connection epoch.

use crate::user_browser::{
    leaves_extension_frame, needs_edit_text, needs_focus_hold, needs_press_guard,
    EDIT_TEXT_MIN_REVISION, EXTENSION_REVISION, FOCUS_HOLD_MIN_REVISION, LEAVE_FRAME_MIN_REVISION,
    NAVIGATION_GUARD_MIN_REVISION, RELEASE_TAB_MIN_REVISION,
};
use crate::CancelHandle;
use cerebellum_bridge_protocol::MAX_FRAME_BYTES;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

pub const QUEUE_DEADLINE: Duration = Duration::from_secs(30);
pub const HOST_HELLO_DEADLINE: Duration = Duration::from_secs(5);
pub const ATTACH_DEADLINE: Duration = Duration::from_secs(5);
pub const DISPATCH_DEADLINE: Duration = Duration::from_secs(5);
pub const REPLY_DEADLINE: Duration = Duration::from_secs(30);
pub const CHUNK_DEADLINE: Duration = Duration::from_secs(5);
/// How long a caller waits for the end of its failed or cancelled action.
pub const CANCEL_DEADLINE: Duration = Duration::from_secs(2);
pub const WRITE_DEADLINE: Duration = Duration::from_secs(5);
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
pub const MAX_CHUNK_BYTES: usize = 128 * 1024;

/// Process-lifetime history of the Chrome extension's native-host connection:
/// when it last connected and disconnected, and why it last ended. A drop of
/// this connection normally makes the extension release the tabs agents had
/// claimed and hand them back to the person, so health is where that drop can
/// be timed.
static USER_BROWSER_CONNECTION_GAUGES: ConnectionGauges = ConnectionGauges::new();

pub fn insert_health_metrics(metrics: &mut serde_json::Map<String, Value>) {
    USER_BROWSER_CONNECTION_GAUGES.insert_into(metrics);
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub channel: u16,
    pub epoch: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub id: u64,
    pub epoch: u64,
    pub body: MessageBody,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum MessageBody {
    Attach {
        route: Route,
        command: Value,
    },
    Attached {
        #[serde(skip_serializing_if = "Option::is_none")]
        extension_revision: Option<u64>,
    },
    Dispatch,
    Dispatched {
        input_dispatched: bool,
    },
    Completed {
        result: Value,
        input_dispatched: bool,
        detached: bool,
    },
    Refused {
        reason: String,
        input_dispatched: bool,
        detached: bool,
    },
    Cancel,
    Cancelled {
        input_dispatched: bool,
        detached: bool,
    },
    Goodbye {
        route: Route,
    },
    /// The contract this service speaks, sent once with id 0 before anything
    /// else. Chrome updates the extension by itself, so it can be newer than
    /// this service; it then keeps to this contract. An extension that doesn't
    /// know the message ignores it.
    Contract {
        revision: u64,
    },
    ReplyStart {
        bytes: usize,
        input_dispatched: bool,
    },
    ReplyChunk {
        sequence: u32,
        data: String,
    },
    ReplyEnd {
        input_dispatched: bool,
        detached: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionPhase {
    Queued,
    Attaching,
    Dispatched,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Terminal {
    Completed,
    Refused,
    Cancelled,
    OutcomeUnknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    NotConnected,
    ConnectionBusy,
    UnsignedPeer,
    WrongUser,
    ParentAttestationInvalid,
    ExtensionOriginMismatch,
    ProtocolMismatch,
    ProtocolError,
    QueueDeadline,
    AttachDeadline,
    DispatchDeadline,
    ReplyDeadline,
    ChunkDeadline,
    CancelDeadline,
    ConnectionLost,
    CommandTooLarge,
    CancelRequested,
    RouteGoodbye,
    ExtensionRefused,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ActionOutcome {
    pub id: u64,
    pub epoch: u64,
    pub phases: Vec<ActionPhase>,
    pub terminal: Terminal,
    pub reason: Option<Reason>,
    pub extension_reason: Option<String>,
    /// Outer `None` means no mismatch; inner `None` means an unversioned Attach acknowledgement.
    #[serde(skip)]
    pub(crate) attachment_revision_mismatch: Option<Option<u64>>,
    /// Null means dispatch was sent but the extension's input acknowledgement
    /// was lost. It must not be misreported as no input having occurred.
    pub input_dispatched: Option<bool>,
    pub result: Option<Value>,
    pub remedy: Option<&'static str>,
}

#[cfg(chrome_fixtures)]
impl ActionOutcome {
    pub fn attachment_revision_mismatch_for_test(&self) -> Option<Option<u64>> {
        self.attachment_revision_mismatch
    }
}

use cerebellum_core::refusal_text::NOT_CONNECTED_REMEDY;
const LISTENER_STARTING_REMEDY: &str =
    "The connection for the Alfonso extension isn't ready yet. Try again in a minute.";
const LISTENER_UNSUPPORTED_REMEDY: &str =
    "This version of Linux is too old for Browser and Computer Use to connect to the Alfonso extension in Chrome.";

enum ListenerState {
    Idle,
    Starting(tokio::time::Instant),
    Unsupported,
}

impl ActionOutcome {
    fn finish(&mut self, terminal: Terminal, reason: Option<Reason>) {
        self.terminal = terminal;
        self.reason = reason;
        self.remedy = match terminal {
            Terminal::OutcomeUnknown => Some("The command may already have taken effect, so don't repeat it. Take a snapshot of the tab to see what happened."),
            _ if reason == Some(Reason::NotConnected) => Some(NOT_CONNECTED_REMEDY),
            _ => None,
        };
    }
}

struct Connection {
    epoch: u64,
    outgoing: mpsc::Sender<Message>,
    goodbyes: outgoing::Goodbyes,
    closed: watch::Sender<bool>,
    /// The first reason passed to [`Connection::close`]: a reply could not be
    /// delivered, or the module shut down. Close only signals the socket
    /// tasks; they end the connection afterwards, so this reason wins over
    /// what they then see.
    ending: Option<DisconnectReason>,
}

impl Connection {
    fn close(&mut self, reason: DisconnectReason) {
        self.ending.get_or_insert(reason);
        self.closed.send_replace(true);
    }
}

/// The closed set of words health uses for why the latest user-browser
/// connection ended, indexed by [`DisconnectReason`]. Each word names only
/// what cerebellum itself observed:
///
/// - `peer_closed`: the native host closed the socket (end of file, including
///   a frame cut short by that close);
/// - `read_error`: reading from the socket failed for another reason;
/// - `protocol_error`: the host sent a frame that is not a valid relay message;
/// - `write_stalled`: a frame write passed its deadline;
/// - `write_error`: a frame write failed for another reason;
/// - `reply_undeliverable`: a reply from the host could not be handed to its
///   waiting action;
/// - `cancel_deadline`: cleanup of a failed or cancelled action got no usable
///   detach acknowledgement within [`DETACH_PROOF_DEADLINE`] (missing, or
///   contradicting input already reported as dispatched);
/// - `shutdown`: the module stopped the bridge;
/// - `peer_unverified`: the host's signing key was withdrawn while it was
///   connected, or the list of signing keys became unusable (Linux and Windows).
pub const DISCONNECT_REASONS: [&str; 9] = [
    "peer_closed",
    "read_error",
    "protocol_error",
    "write_stalled",
    "write_error",
    "reply_undeliverable",
    "cancel_deadline",
    "shutdown",
    "peer_unverified",
];

/// Why a user-browser connection ended; see [`DISCONNECT_REASONS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisconnectReason {
    PeerClosed,
    ReadError,
    ProtocolError,
    WriteStalled,
    WriteError,
    ReplyUndeliverable,
    CancelDeadline,
    Shutdown,
    #[cfg_attr(
        not(any(target_os = "linux", windows, test)),
        allow(dead_code, reason = "only peers with a listed signing key can lose it")
    )]
    PeerUnverified,
}

impl DisconnectReason {
    pub fn word(self) -> &'static str {
        DISCONNECT_REASONS[self as usize]
    }
}

/// The closed set of words health uses for why a Goodbye to the extension last
/// released a claim, indexed by [`ClaimRelease`]:
///
/// - `route_closed`: the claiming route closed, and no head session owned it;
/// - `session_ended`: the daemon said the claiming head's session had ended;
/// - `idle_takeover`: another agent claimed a tab whose owner had been idle.
pub const CLAIM_RELEASE_REASONS: [&str; 3] = ["route_closed", "session_ended", "idle_takeover"];

/// Why a route's claims end; see [`CLAIM_RELEASE_REASONS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaimRelease {
    RouteClosed,
    SessionEnded,
    IdleTakeover,
}

/// Process-lifetime connection history for the health reply: counts,
/// wall-clock times and reason words, never anything that identifies a
/// route, agent, tab or page. Everything is an atomic, so the health lane
/// reads it without touching the bridge or any lock a stuck connection holds.
pub struct ConnectionGauges {
    connections: AtomicU64,
    /// Unix milliseconds of the latest accepted connection; 0 means none.
    connected_at_ms: AtomicU64,
    disconnects: AtomicU64,
    /// Unix milliseconds of the latest end; 0 means none.
    disconnected_at_ms: AtomicU64,
    /// Index into [`DISCONNECT_REASONS`] plus one; 0 means none.
    last_reason: AtomicU8,
    /// Goodbyes to the extension that released at least one claim.
    claim_releases: AtomicU64,
    /// Unix milliseconds of the latest of those; 0 means none.
    claim_released_at_ms: AtomicU64,
    /// Index into [`CLAIM_RELEASE_REASONS`] plus one; 0 means none.
    last_claim_release: AtomicU8,
    #[cfg(any(target_os = "linux", windows, test, all(unix, chrome_fixtures)))]
    verification_timeouts: AtomicU64,
}

impl ConnectionGauges {
    pub(crate) const fn new() -> Self {
        Self {
            connections: AtomicU64::new(0),
            connected_at_ms: AtomicU64::new(0),
            disconnects: AtomicU64::new(0),
            disconnected_at_ms: AtomicU64::new(0),
            last_reason: AtomicU8::new(0),
            claim_releases: AtomicU64::new(0),
            claim_released_at_ms: AtomicU64::new(0),
            last_claim_release: AtomicU8::new(0),
            #[cfg(any(target_os = "linux", windows, test, all(unix, chrome_fixtures)))]
            verification_timeouts: AtomicU64::new(0),
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
    fn record_connected(&self) {
        self.connected_at_ms
            .store(wall_clock_ms(), Ordering::Relaxed);
        self.connections.fetch_add(1, Ordering::Relaxed);
    }

    fn record_disconnected(&self, reason: DisconnectReason) {
        self.last_reason.store(reason as u8 + 1, Ordering::Relaxed);
        self.disconnected_at_ms
            .store(wall_clock_ms(), Ordering::Relaxed);
        self.disconnects.fetch_add(1, Ordering::Relaxed);
    }

    fn record_claim_release(&self, why: ClaimRelease) {
        self.last_claim_release
            .store(why as u8 + 1, Ordering::Relaxed);
        self.claim_released_at_ms
            .store(wall_clock_ms(), Ordering::Relaxed);
        self.claim_releases.fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(any(target_os = "linux", windows, test, all(unix, chrome_fixtures)))]
    fn record_verification_timeout(&self) {
        self.verification_timeouts.fetch_add(1, Ordering::Relaxed);
    }

    /// Add `userBrowserConnections`, `userBrowserConnectedAtMs`,
    /// `userBrowserDisconnects`, `userBrowserDisconnectedAtMs` and
    /// `userBrowserLastDisconnectReason` to a health metrics object. The two
    /// times and the reason are `null` until the first connection or end.
    /// `userBrowserClaimReleases`, `userBrowserClaimReleasedAtMs` and
    /// `userBrowserLastClaimReleaseReason` do the same for the Goodbyes that
    /// released a claim. The end of a connection also ends every claim, and
    /// counts only as a disconnect.
    /// On Linux and Windows, `userBrowserVerificationTimeouts` counts expired
    /// verification deadlines, not teardown or current stalls. The permit
    /// gauges count checks through result handoff or cleanup, not OS threads.
    pub(crate) fn insert_into(&self, metrics: &mut serde_json::Map<String, Value>) {
        let time = |at: &AtomicU64| match at.load(Ordering::Relaxed) {
            0 => Value::Null,
            ms => Value::from(ms),
        };
        let word = |last: &AtomicU8, words: &[&str]| match last.load(Ordering::Relaxed) {
            0 => Value::Null,
            index => words
                .get(usize::from(index) - 1)
                .map_or(Value::Null, |word| Value::from(*word)),
        };
        metrics.insert(
            "userBrowserConnections".into(),
            Value::from(self.connections.load(Ordering::Relaxed)),
        );
        metrics.insert(
            "userBrowserConnectedAtMs".into(),
            time(&self.connected_at_ms),
        );
        metrics.insert(
            "userBrowserDisconnects".into(),
            Value::from(self.disconnects.load(Ordering::Relaxed)),
        );
        metrics.insert(
            "userBrowserDisconnectedAtMs".into(),
            time(&self.disconnected_at_ms),
        );
        metrics.insert(
            "userBrowserLastDisconnectReason".into(),
            word(&self.last_reason, &DISCONNECT_REASONS),
        );
        metrics.insert(
            "userBrowserClaimReleases".into(),
            Value::from(self.claim_releases.load(Ordering::Relaxed)),
        );
        metrics.insert(
            "userBrowserClaimReleasedAtMs".into(),
            time(&self.claim_released_at_ms),
        );
        metrics.insert(
            "userBrowserLastClaimReleaseReason".into(),
            word(&self.last_claim_release, &CLAIM_RELEASE_REASONS),
        );
        #[cfg(any(target_os = "linux", windows))]
        metrics.insert(
            "userBrowserVerificationTimeouts".into(),
            Value::from(self.verification_timeouts.load(Ordering::Relaxed)),
        );
        #[cfg(any(target_os = "linux", windows))]
        admission::insert_pool_metrics(metrics);
    }
}

use cerebellum_core::runtime::clock::nonzero::wall_clock_ms;

/// An action that is waiting or running.
struct Call {
    route: Route,
    /// The caller's own signal, which also ends the caller's reply.
    cancel: CancelHandle,
    /// The action has failed here, so nothing of it may be sent any more. This
    /// isn't told to `cancel`: the caller still gets the action's own result.
    withdrawn: bool,
}

struct State {
    #[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
    next_epoch: u64,
    next_id: u64,
    stopped: bool,
    connection: Option<Connection>,
    replies: BTreeMap<u64, mpsc::Sender<MessageBody>>,
    calls: BTreeMap<u64, Call>,
    controls: BTreeMap<u64, CallControl>,
    /// Whether the socket writer wrote each action's Attach (`true`) or
    /// dropped it because the action had already ended (`false`),
    /// as it first judged that Attach.
    #[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
    attaches_written: BTreeMap<u64, bool>,
}

struct Inner {
    state: Mutex<State>,
    lane: tokio::sync::Mutex<()>,
    target: crate::user_browser::UserBrowser,
    gauges: &'static ConnectionGauges,
    listener_state: Mutex<ListenerState>,
    #[cfg(target_os = "macos")]
    registration_request: Mutex<std::sync::Weak<tokio::sync::Notify>>,
}

#[derive(Clone)]
pub struct UserBrowserBridge(Arc<Inner>);

#[derive(Default)]
pub struct DispatchFence(Mutex<DispatchHandoff>);

#[derive(Default, PartialEq)]
enum DispatchHandoff {
    #[default]
    Pending,
    Enqueued,
    ConfirmedNonEffect,
    Abandoned,
}

impl DispatchFence {
    /// The caller can be dropped while the bridge task is still alive. Close
    /// the handoff under the same lock used to enqueue Dispatch, so an attempt
    /// that never reached the writer cannot dispatch after its caller is gone.
    pub fn abandon(&self) -> bool {
        let mut handoff = self.0.lock().unwrap();
        if *handoff == DispatchHandoff::Enqueued {
            return true;
        }
        if *handoff == DispatchHandoff::Pending {
            *handoff = DispatchHandoff::Abandoned;
        }
        false
    }

    pub(crate) fn confirm_non_effect(&self) {
        *self.0.lock().unwrap() = DispatchHandoff::ConfirmedNonEffect;
    }

    fn dispatch(&self, send: impl FnOnce() -> Result<(), Reason>) -> Result<(), Reason> {
        let mut handoff = self.0.lock().unwrap();
        if *handoff != DispatchHandoff::Pending {
            return Err(Reason::CancelRequested);
        }
        send()?;
        *handoff = DispatchHandoff::Enqueued;
        Ok(())
    }
}

#[derive(Clone)]
struct CallControl {
    terminal: Option<Arc<dyn crate::user_browser::call::ChromeCall>>,
    deadline: Option<tokio::time::Instant>,
    execution: Option<Arc<crate::user_browser::UserExecution>>,
    _permits: Option<Arc<cerebellum_core::blocking_permits::CallPermits>>,
    activity: std::sync::Weak<cerebellum_browser::browser::activity::Call>,
    grants: Option<Arc<cerebellum_permissions::grant_enforcement::CallGrants>>,
    witness: cerebellum_core::dispatch_witness::DispatchWitness,
}

impl CallControl {
    fn current() -> Self {
        let terminal = crate::user_browser::call::CHROME_CALL
            .try_with(Arc::clone)
            .ok();
        let witness = cerebellum_browser::browser::activity::current_witness()
            .or_else(|| terminal.as_ref().map(|terminal| terminal.witness().clone()))
            .unwrap_or_else(cerebellum_core::dispatch_witness::DispatchWitness::outside_tool_calls);
        Self {
            terminal,
            activity: cerebellum_browser::browser::activity::current(),
            grants: cerebellum_permissions::grant_enforcement::current_grants(),
            witness,
            deadline: crate::user_browser::EXECUTION
                .try_with(|execution| execution.deadline())
                .ok()
                .or_else(|| {
                    cerebellum_core::call_context::CALL_DEADLINE
                        .try_with(|end| *end)
                        .ok()
                }),
            execution: crate::user_browser::EXECUTION.try_with(Arc::clone).ok(),
            _permits: crate::user_browser::EXECUTION_PERMITS
                .try_with(Arc::clone)
                .ok(),
        }
    }

    fn live(&self) -> bool {
        if self
            .deadline
            .is_some_and(|end| tokio::time::Instant::now() >= end)
        {
            if let Some(terminal) = &self.terminal {
                terminal.stop(cerebellum_core::call::TerminalCause::Deadline);
            }
            return false;
        }
        !self
            .terminal
            .as_ref()
            .is_some_and(|terminal| terminal.stopped())
            && !self
                .execution
                .as_ref()
                .is_some_and(|execution| execution.stopped())
    }
}

impl Default for UserBrowserBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl UserBrowserBridge {
    pub fn new() -> Self {
        Self::with_user_grants(Arc::new(
            cerebellum_permissions::browser_standing_grants::StandingBrowserGrants::in_memory(),
        ))
    }

    pub fn with_user_grants(
        grants: Arc<cerebellum_permissions::browser_standing_grants::StandingBrowserGrants>,
    ) -> Self {
        Self::with_gauges(grants, &USER_BROWSER_CONNECTION_GAUGES)
    }

    /// A bridge that records its connection history into `gauges` instead of
    /// the process-wide health gauges, so a test can read exact values while
    /// other tests connect their own bridges.
    #[cfg(all(test, unix))]
    pub(crate) fn with_gauges_for_test(gauges: &'static ConnectionGauges) -> Self {
        Self::with_gauges(
            Arc::new(
                cerebellum_permissions::browser_standing_grants::StandingBrowserGrants::in_memory(),
            ),
            gauges,
        )
    }

    fn with_gauges(
        grants: Arc<cerebellum_permissions::browser_standing_grants::StandingBrowserGrants>,
        gauges: &'static ConnectionGauges,
    ) -> Self {
        #[cfg(chrome_fixtures)]
        std::hint::black_box(crate::FIXTURES_MARKER);
        // Keep epochs exactly representable by JavaScript. A daemon restart and
        // each Chrome extension service-worker reconnect need distinct epochs
        // so neither can consume the previous connection's replies.
        let mut random = [0; 8];
        getrandom::getrandom(&mut random).expect("connection epoch entropy unavailable");
        #[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
        let epoch = (u64::from_le_bytes(random) & ((1 << 52) - 1)).max(1);
        Self(Arc::new(Inner {
            state: Mutex::new(State {
                #[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
                next_epoch: epoch,
                next_id: 1,
                stopped: false,
                connection: None,
                replies: BTreeMap::new(),
                calls: BTreeMap::new(),
                controls: BTreeMap::new(),
                #[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
                attaches_written: BTreeMap::new(),
            }),
            lane: tokio::sync::Mutex::new(()),
            target: crate::user_browser::UserBrowser::new(grants),
            gauges,
            listener_state: Mutex::new(ListenerState::Idle),
            #[cfg(target_os = "macos")]
            registration_request: Mutex::default(),
        }))
    }

    pub(crate) fn not_connected_remedy(&self) -> &'static str {
        #[cfg(target_os = "macos")]
        if let Some(request) = self.0.registration_request.lock().unwrap().upgrade() {
            request.notify_one();
        }
        match *self.0.listener_state.lock().unwrap() {
            ListenerState::Starting(_) => LISTENER_STARTING_REMEDY,
            ListenerState::Unsupported if cfg!(target_os = "linux") => LISTENER_UNSUPPORTED_REMEDY,
            _ => NOT_CONNECTED_REMEDY,
        }
    }

    pub fn listener_health_message(&self) -> Option<&'static str> {
        match *self.0.listener_state.lock().unwrap() {
            ListenerState::Starting(since) if since.elapsed() >= Duration::from_secs(3 * 60) => Some(
                "The connection for the Alfonso extension in Chrome hasn't started. Browser and Computer Use will keep trying.",
            ),
            _ => None,
        }
    }

    pub fn target(&self) -> &crate::user_browser::UserBrowser {
        &self.0.target
    }

    #[cfg(any(test, chrome_fixtures))]
    pub fn connect_for_policy_test(&self) -> (u64, outgoing::Outgoing) {
        let (epoch, receiver, _) = self.connect().expect("isolated extension double connects");
        (epoch, receiver)
    }

    #[cfg(any(test, chrome_fixtures))]
    pub fn receive_for_policy_test(&self, message: Message) {
        self.receive(message);
    }

    #[cfg(any(test, chrome_fixtures))]
    pub fn disconnect_for_policy_test(&self, epoch: u64) {
        self.disconnect(epoch, DisconnectReason::PeerClosed);
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn connected_epoch(&self) -> Option<u64> {
        self.state()
            .connection
            .as_ref()
            .map(|connection| connection.epoch)
    }

    pub(crate) fn connection_is_live(&self, epoch: u64) -> bool {
        self.state().connection.as_ref().is_some_and(|connection| {
            connection.epoch == epoch
                && connection.ending.is_none()
                && !connection.outgoing.is_closed()
        })
    }

    /// Call only after acquiring the request's FIFO turn in `browser_queue` and
    /// verifying route ownership of the named tab and site consent for
    /// `browser:"user"`. This bridge checks transport provenance, not permission
    /// to execute browser actions.
    pub async fn invoke(
        &self,
        route: Route,
        command: Value,
        cancel: CancelHandle,
    ) -> ActionOutcome {
        self.invoke_on_connection(route, command, cancel, None)
            .await
    }

    pub(crate) async fn invoke_on_connection(
        &self,
        route: Route,
        command: Value,
        cancel: CancelHandle,
        expected_connection: Option<u64>,
    ) -> ActionOutcome {
        self.invoke_with_handoff(route, command, cancel, expected_connection, None)
            .await
    }

    #[cfg(chrome_fixtures)]
    pub fn connection_is_live_for_test(&self, epoch: u64) -> bool {
        self.connection_is_live(epoch)
    }

    #[cfg(chrome_fixtures)]
    pub async fn invoke_on_connection_for_test(
        &self,
        route: Route,
        command: Value,
        cancel: CancelHandle,
        expected_connection: Option<u64>,
    ) -> ActionOutcome {
        self.invoke_on_connection(route, command, cancel, expected_connection)
            .await
    }

    #[cfg(chrome_fixtures)]
    pub fn should_send_for_test(&self, message: &Message) -> bool {
        self.should_send(message)
    }

    pub(crate) async fn invoke_with_handoff(
        &self,
        route: Route,
        command: Value,
        cancel: CancelHandle,
        expected_connection: Option<u64>,
        handoff: Option<Arc<DispatchFence>>,
    ) -> ActionOutcome {
        let bridge = self.clone();
        let control = CallControl::current();
        let (answer, early) = late_proof::Answer::new();
        // Dropping the caller must still let the extension detach from Chrome.
        // Carry its dispatch gate and deadline into cleanup so it cannot start
        // fresh work after the reply, and retain its permits until cleanup ends.
        // Tokio does not inherit these task-local values across spawn.
        let task = tokio::spawn(async move {
            let action = bridge.invoke_inner(
                route,
                command,
                cancel.clone(),
                &control,
                expected_connection,
                handoff.as_deref(),
                &answer,
            );
            tokio::pin!(action);
            let outcome = if let Some(end) = control.deadline {
                tokio::select! {
                    biased;
                    outcome = &mut action => outcome,
                    _ = tokio::time::sleep_until(end) => {
                        // A caller that has its answer may have gone on or
                        // replied: its deadline is no longer this action's.
                        if !answer.given() {
                            if let Some(terminal) = &control.terminal {
                                terminal.stop(cerebellum_core::call::TerminalCause::Deadline);
                            }
                            cancel.cancel();
                        }
                        action.await
                    }
                }
            } else {
                action.await
            };
            if let Some(execution) = &control.execution {
                execution.finish(
                    answer.began(),
                    !matches!(
                        outcome.reason,
                        Some(Reason::CancelDeadline | Reason::ConnectionLost)
                    ),
                );
            }
            outcome
        });
        tokio::select! {
            biased;
            outcome = task => outcome.expect("bridge action task panicked"),
            Ok(outcome) = early => outcome,
        }
    }

    pub fn goodbye(&self, route: Route, why: ClaimRelease) {
        let released = self.0.target.end_route(route);
        let mut state = self.state();
        for call in state.calls.values() {
            if call.route == route {
                call.cancel.cancel();
            }
        }
        if let Some(connection) = state.connection.as_mut() {
            if connection.goodbyes.add(route) && released {
                self.0.gauges.record_claim_release(why);
            }
        }
    }

    pub fn shutdown(&self) {
        self.0.target.disconnect();
        let mut state = self.state();
        state.stopped = true;
        for call in state.calls.values() {
            call.cancel.cancel();
        }
        if let Some(connection) = state.connection.as_mut() {
            connection.close(DisconnectReason::Shutdown);
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
    fn connect(&self) -> Result<(u64, outgoing::Outgoing, watch::Receiver<bool>), Reason> {
        let mut state = self.state();
        if state.stopped {
            return Err(Reason::NotConnected);
        }
        if state.connection.is_some() {
            return Err(Reason::ConnectionBusy);
        }
        let epoch = state.next_epoch;
        state.next_epoch = state.next_epoch.checked_add(1).expect("epoch exhausted");
        let (outgoing, receiver) = mpsc::channel(16);
        let (closed, stop) = watch::channel(false);
        let goodbyes = outgoing::Goodbyes::default();
        let receiver = outgoing::Outgoing::new(self.clone(), epoch, receiver, goodbyes.added());
        state.connection = Some(Connection {
            epoch,
            outgoing,
            goodbyes,
            closed,
            ending: None,
        });
        self.0.gauges.record_connected();
        Ok((epoch, receiver, stop))
    }

    /// End the connection with this epoch, if it is still the current one.
    /// `reason` is what the caller saw; a reason recorded earlier by whoever
    /// first asked the connection to close takes precedence.
    fn disconnect(&self, epoch: u64, reason: DisconnectReason) {
        let mut state = self.state();
        if state.connection.as_ref().map(|c| c.epoch) == Some(epoch) {
            self.0.target.disconnect();
            if let Some(connection) = state.connection.take() {
                connection.closed.send_replace(true);
                self.0
                    .gauges
                    .record_disconnected(connection.ending.unwrap_or(reason));
            }
            state.replies.clear();
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
    fn receive(&self, message: Message) {
        let mut state = self.state();
        if state.connection.as_ref().map(|c| c.epoch) != Some(message.epoch) {
            return;
        }
        let undeliverable = state
            .replies
            .get(&message.id)
            .is_some_and(|sender| sender.try_send(message.body).is_err());
        if undeliverable {
            if let Some(connection) = state.connection.as_mut() {
                connection.close(DisconnectReason::ReplyUndeliverable);
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
    pub(super) fn should_send(&self, message: &Message) -> bool {
        let mut state = self.state();
        if state.stopped || state.connection.as_ref().map(|c| c.epoch) != Some(message.epoch) {
            return false;
        }
        match message.body {
            MessageBody::Attach { .. } | MessageBody::Dispatch => {
                let registered = state.calls.get(&message.id);
                let send = registered
                    .is_some_and(|call| !call.withdrawn && !call.cancel.is_cancelled())
                    && state
                        .controls
                        .get(&message.id)
                        .is_none_or(CallControl::live);
                if registered.is_some() && matches!(message.body, MessageBody::Attach { .. }) {
                    state.attaches_written.entry(message.id).or_insert(send);
                }
                send
            }
            // The writer judges an action's Attach before the Cancel queued
            // behind it. When it dropped that Attach, the extension has no
            // entry to cancel and would never answer, so the receipt the
            // cleanup waits for is given here instead of sending the Cancel.
            // An Attach that was written, or not yet judged, keeps the Cancel.
            MessageBody::Cancel if state.attaches_written.get(&message.id) == Some(&false) => {
                if let Some(sender) = state.replies.get(&message.id) {
                    let _ = sender.try_send(MessageBody::Cancelled {
                        input_dispatched: false,
                        detached: true,
                    });
                }
                false
            }
            _ => true,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn invoke_inner(
        &self,
        route: Route,
        command: Value,
        cancel: CancelHandle,
        control: &CallControl,
        expected_connection: Option<u64>,
        handoff: Option<&DispatchFence>,
        answer: &late_proof::Answer,
    ) -> ActionOutcome {
        let (id, epoch, outgoing, mut closed) = {
            let mut state = self.state();
            let id = state.next_id;
            state.next_id += 1;
            match &state.connection {
                Some(c) => (
                    id,
                    c.epoch,
                    Some(c.outgoing.clone()),
                    Some(c.closed.subscribe()),
                ),
                None => (id, 0, None, None),
            }
        };
        let mut outcome = ActionOutcome {
            id,
            epoch,
            phases: vec![ActionPhase::Queued],
            terminal: Terminal::Refused,
            reason: None,
            extension_reason: None,
            attachment_revision_mismatch: None,
            input_dispatched: Some(false),
            result: None,
            remedy: None,
        };
        if expected_connection.is_some_and(|expected| expected != epoch) {
            outcome.finish(Terminal::Refused, Some(Reason::ConnectionLost));
            return outcome;
        }
        let Some(outgoing) = outgoing else {
            outcome.finish(Terminal::Refused, Some(Reason::NotConnected));
            outcome.remedy = Some(self.not_connected_remedy());
            return outcome;
        };
        let closed = closed.as_mut().expect("connected action has close signal");
        self.state().calls.insert(
            id,
            Call {
                route,
                cancel: cancel.clone(),
                withdrawn: false,
            },
        );
        self.state().controls.insert(id, control.clone());
        let _registration = Registration {
            bridge: self.clone(),
            id,
        };
        let _turn = tokio::select! {
            biased;
            _ = cancel.cancelled() => { outcome.finish(Terminal::Cancelled, Some(Reason::CancelRequested)); return outcome; }
            _ = wait_closed(closed) => { outcome.finish(Terminal::Refused, Some(Reason::ConnectionLost)); return outcome; }
            _ = control.left_unproven() => { outcome.finish(Terminal::Refused, Some(Reason::CancelDeadline)); return outcome; }
            turn = tokio::time::timeout(QUEUE_DEADLINE, self.0.lane.lock()) => match turn {
                Ok(turn) => turn,
                Err(_) => { outcome.finish(Terminal::Refused, Some(Reason::QueueDeadline)); return outcome; }
            },
        };
        if self.connected_epoch() != Some(epoch) {
            outcome.finish(Terminal::Refused, Some(Reason::ConnectionLost));
            return outcome;
        }
        if !control.live() {
            outcome.finish(Terminal::Cancelled, Some(Reason::CancelRequested));
            return outcome;
        }
        answer.begin();
        if let Some(execution) = &control.execution {
            execution.begin(false);
        }
        let mut _release_permit = None;
        let held = command["commands"].as_array().is_some_and(|commands| {
            commands.iter().any(|command| {
                matches!(
                    command["params"]["type"].as_str(),
                    Some("mousePressed" | "keyDown" | "rawKeyDown")
                )
            })
        });
        let mutating = crate::user_browser::mutating_plan(&command);
        let minimum_revision = if needs_edit_text(&command) {
            Some(EDIT_TEXT_MIN_REVISION)
        } else if needs_press_guard(&command) {
            Some(crate::user_browser::PRESS_GUARD_MIN_REVISION)
        } else if command["action"] == "release_tab" {
            Some(RELEASE_TAB_MIN_REVISION)
        } else if needs_focus_hold(&command) {
            Some(FOCUS_HOLD_MIN_REVISION)
        } else if leaves_extension_frame(&command) {
            Some(LEAVE_FRAME_MIN_REVISION)
        } else if command.get("navigation_guard").is_some() {
            Some(NAVIGATION_GUARD_MIN_REVISION)
        } else {
            None
        };
        let attach = Message {
            id,
            epoch,
            body: MessageBody::Attach { route, command },
        };
        // Chrome limits the whole relay body, not the inner Attach message
        // or the length prefix added by the transport.
        if session::relay_frame(&attach)
            .and_then(|frame| serde_json::to_vec(&frame))
            .map_or(true, |body| body.len() > MAX_MESSAGE_BYTES)
        {
            outcome.finish(Terminal::Refused, Some(Reason::CommandTooLarge));
            return outcome;
        }
        let (sender, mut replies) = mpsc::channel(16);
        {
            let mut state = self.state();
            state.replies.insert(id, sender);
            if let Some(connection) = state.connection.as_mut().filter(|c| c.epoch == epoch) {
                connection.goodbyes.note_action(route);
            }
        }
        outcome.phases.push(ActionPhase::Attaching);
        let mut failure = send_message(&outgoing, attach, &cancel, closed).await.err();
        // An Attach refused here never reached the writer queue, so the
        // extension cannot have heard of this action.
        let attach_queued = failure.is_none();
        if failure.is_none() {
            failure = match next_reply(
                &mut replies,
                &cancel,
                closed,
                ATTACH_DEADLINE,
                Reason::AttachDeadline,
            )
            .await
            {
                Ok(MessageBody::Attached { extension_revision }) => {
                    // Legacy extensions may attach successfully but cannot run
                    // the plan. Cancel that attachment without dispatch.
                    if minimum_revision.is_some_and(|minimum| {
                        !extension_revision.is_some_and(|revision| {
                            (minimum..=EXTENSION_REVISION).contains(&revision)
                        })
                    }) {
                        outcome.attachment_revision_mismatch = Some(extension_revision);
                        Some(Reason::ExtensionRefused)
                    } else {
                        None
                    }
                }
                Ok(MessageBody::Refused {
                    reason,
                    input_dispatched: false,
                    detached: true,
                }) => {
                    outcome.extension_reason = Some(reason);
                    outcome.finish(Terminal::Refused, Some(Reason::ExtensionRefused));
                    return outcome;
                }
                Ok(_) => Some(Reason::ProtocolError),
                Err(reason) => Some(reason),
            };
        }
        if failure.is_none() {
            // Once Dispatch is handed to the writer, input may have occurred
            // even if the acknowledgement never comes back. Never resend it.
            let dispatch = Message {
                id,
                epoch,
                body: MessageBody::Dispatch,
            };
            let permit = reserve_message(&outgoing, &cancel, closed).await;
            let send = |permit: mpsc::Permit<'_, Message>| {
                if !control.live() {
                    return Err(Reason::CancelRequested);
                }
                let admission = if mutating {
                    if let Some(terminal) = &control.terminal {
                        terminal.set_step(cerebellum_core::call::CallStep::Dispatch);
                    }
                    Some(
                        cerebellum_browser::browser::activity::admit(
                            control
                                .terminal
                                .as_deref()
                                .map(|call| call as &dyn cerebellum_core::call::Call),
                            control.grants.as_deref(),
                            &control.witness,
                            || !cancel.is_cancelled(),
                        )
                        .map_err(|_| Reason::CancelRequested)?,
                    )
                } else {
                    // Focus alone only prepares the page. A stopped call sends no
                    // preparation, but it can still report that no input was sent.
                    if held
                        && !control.grants.as_deref().is_none_or(
                            cerebellum_permissions::grant_enforcement::CallGrants::is_live,
                        )
                    {
                        return Err(Reason::CancelRequested);
                    }
                    None
                };
                if let Some(execution) = &control.execution {
                    execution.begin(held);
                    if held {
                        if let (Some(terminal), Some(permits)) =
                            (&control.terminal, &control._permits)
                        {
                            _release_permit = execution.release_receipt(terminal.as_ref(), permits);
                        }
                    }
                }
                match admission {
                    Some(admission) => {
                        send_dispatch(permit, dispatch, admission, &control.activity)
                    }
                    None => permit.send(dispatch),
                }
                Ok(())
            };
            let sent = permit.and_then(|permit| {
                if let Some(handoff) = handoff {
                    handoff.dispatch(|| send(permit))
                } else {
                    send(permit)
                }
            });
            match sent {
                Ok(()) => {
                    outcome.phases.push(ActionPhase::Dispatched);
                    outcome.input_dispatched = None;
                    failure = match next_reply(
                        &mut replies,
                        &cancel,
                        closed,
                        DISPATCH_DEADLINE,
                        Reason::DispatchDeadline,
                    )
                    .await
                    {
                        Ok(MessageBody::Dispatched { input_dispatched }) => {
                            outcome.input_dispatched = Some(input_dispatched);
                            None
                        }
                        Ok(_) => Some(Reason::ProtocolError),
                        Err(reason) => Some(reason),
                    };
                }
                Err(reason) => failure = Some(reason),
            }
        }
        if failure.is_none() {
            failure = self
                .collect_reply(&mut outcome, &mut replies, &cancel, closed)
                .await
                .err();
            if failure.is_none() {
                return outcome;
            }
        }
        let reason = failure.expect("failed phase has a reason");
        if reason == Reason::ConnectionLost {
            if outcome.phases.contains(&ActionPhase::Dispatched)
                && outcome.input_dispatched != Some(true)
            {
                outcome.input_dispatched = None;
            }
            outcome.finish(
                if outcome.phases.contains(&ActionPhase::Dispatched) {
                    Terminal::OutcomeUnknown
                } else {
                    Terminal::Refused
                },
                Some(reason),
            );
            return outcome;
        }
        let terminal = if reason == Reason::CancelRequested {
            Terminal::Cancelled
        } else if outcome.phases.contains(&ActionPhase::Dispatched) {
            Terminal::OutcomeUnknown
        } else {
            Terminal::Refused
        };
        // Prevent an Attach or Dispatch still queued in the socket writer from
        // being sent after cancellation or timeout. On a revision refusal the
        // Attach already arrived and Dispatch was never queued.
        if outcome.attachment_revision_mismatch.is_none() {
            if let Some(call) = self.state().calls.get_mut(&id) {
                call.withdrawn = true;
            }
        }
        if !attach_queued {
            outcome.finish(terminal, Some(reason));
            return outcome;
        }
        // Cleanup is bounded separately, and deliberately ignores an already
        // cancelled request while waiting for the extension's detach receipt.
        let cancelled_at = tokio::time::Instant::now();
        let cleanup = async {
            outgoing
                .send(Message {
                    id,
                    epoch,
                    body: MessageBody::Cancel,
                })
                .await
                .map_err(|_| ())?;
            loop {
                match replies.recv().await {
                    Some(MessageBody::Cancelled {
                        input_dispatched,
                        detached: true,
                    }) => return Ok(input_dispatched),
                    // The extension may have finished the action before it
                    // saw the Cancel: it then ignores the Cancel, and the
                    // detached terminal it already sent is the proof that it
                    // let go. Its content is discarded; only its
                    // `input_dispatched` value is kept.
                    Some(
                        MessageBody::Completed {
                            input_dispatched,
                            detached: true,
                            ..
                        }
                        | MessageBody::Refused {
                            input_dispatched,
                            detached: true,
                            ..
                        }
                        | MessageBody::ReplyEnd {
                            input_dispatched,
                            detached: true,
                        },
                    ) => return Ok(input_dispatched),
                    Some(_) => {}
                    None => return Err(()),
                }
            }
        };
        tokio::pin!(cleanup);
        let mut proof = tokio::time::timeout_at(cancelled_at + CANCEL_DEADLINE, &mut cleanup).await;
        if proof.is_err() {
            // The caller is answered now. This task goes on waiting, with the
            // lane, the registration and the permits (see `late_proof`).
            let mut unproven = outcome.clone();
            unproven.finish_unproven(terminal);
            if let Some(execution) = &control.execution {
                execution.leave_unproven();
            }
            answer.give(unproven);
            proof = tokio::select! {
                biased;
                _ = wait_closed(closed) => Ok(Err(())),
                proof = tokio::time::timeout_at(
                    cancelled_at + DETACH_PROOF_DEADLINE,
                    &mut cleanup,
                ) => proof,
            };
        }
        match proof {
            Ok(Ok(input)) if outcome.input_dispatched != Some(true) || input => {
                outcome.input_dispatched = Some(input);
                outcome.finish(terminal, Some(reason));
            }
            _ => {
                self.disconnect(epoch, DisconnectReason::CancelDeadline);
                outcome.finish_unproven(terminal);
            }
        }
        outcome
    }

    async fn collect_reply(
        &self,
        outcome: &mut ActionOutcome,
        replies: &mut mpsc::Receiver<MessageBody>,
        cancel: &CancelHandle,
        closed: &mut watch::Receiver<bool>,
    ) -> Result<(), Reason> {
        let deadline = tokio::time::Instant::now() + REPLY_DEADLINE;
        let message = next_reply(
            replies,
            cancel,
            closed,
            REPLY_DEADLINE,
            Reason::ReplyDeadline,
        )
        .await?;
        match message {
            MessageBody::Completed {
                result,
                input_dispatched,
                detached: true,
            } => {
                confirm_input(outcome, input_dispatched)?;
                outcome.result = Some(result);
                outcome.finish(Terminal::Completed, None);
                Ok(())
            }
            MessageBody::Refused {
                reason,
                input_dispatched,
                detached: true,
            } => {
                confirm_input(outcome, input_dispatched)?;
                outcome.extension_reason = Some(reason);
                outcome.finish(Terminal::Refused, Some(Reason::ExtensionRefused));
                Ok(())
            }
            MessageBody::ReplyStart {
                bytes,
                input_dispatched,
            } if bytes <= MAX_FRAME_BYTES => {
                confirm_input(outcome, input_dispatched)?;
                let mut buffer = String::new();
                let mut sequence = 0;
                loop {
                    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                    let (wait, reason) = if remaining < CHUNK_DEADLINE {
                        (remaining, Reason::ReplyDeadline)
                    } else {
                        (CHUNK_DEADLINE, Reason::ChunkDeadline)
                    };
                    match next_reply(replies, cancel, closed, wait, reason).await? {
                        MessageBody::ReplyChunk {
                            sequence: received,
                            data,
                        } if received == sequence
                            && data.len() <= MAX_CHUNK_BYTES
                            && buffer.len() + data.len() <= bytes =>
                        {
                            if data.is_empty() {
                                return Err(Reason::ProtocolError);
                            }
                            buffer.push_str(&data);
                            sequence += 1;
                        }
                        MessageBody::ReplyEnd {
                            input_dispatched,
                            detached: true,
                        } if buffer.len() == bytes => {
                            confirm_input(outcome, input_dispatched)?;
                            outcome.result = Some(
                                serde_json::from_str(&buffer).map_err(|_| Reason::ProtocolError)?,
                            );
                            outcome.finish(Terminal::Completed, None);
                            return Ok(());
                        }
                        _ => return Err(Reason::ProtocolError),
                    }
                }
            }
            _ => Err(Reason::ProtocolError),
        }
    }
}

fn confirm_input(outcome: &mut ActionOutcome, input: bool) -> Result<(), Reason> {
    if outcome.input_dispatched == Some(true) && !input {
        return Err(Reason::ProtocolError);
    }
    outcome.input_dispatched = Some(input);
    Ok(())
}

struct Registration {
    bridge: UserBrowserBridge,
    id: u64,
}
impl Drop for Registration {
    fn drop(&mut self) {
        let mut state = self.bridge.state();
        state.calls.remove(&self.id);
        state.controls.remove(&self.id);
        state.replies.remove(&self.id);
        #[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
        state.attaches_written.remove(&self.id);
    }
}

async fn wait_closed(closed: &mut watch::Receiver<bool>) {
    let _ = closed.wait_for(|value| *value).await;
}

async fn send_message(
    outgoing: &mpsc::Sender<Message>,
    message: Message,
    cancel: &CancelHandle,
    closed: &mut watch::Receiver<bool>,
) -> Result<(), Reason> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Reason::CancelRequested),
        _ = wait_closed(closed) => Err(Reason::ConnectionLost),
        result = tokio::time::timeout(WRITE_DEADLINE, outgoing.send(message)) => match result {
            Ok(Ok(())) => Ok(()),
            _ => Err(Reason::ConnectionLost),
        },
    }
}

async fn reserve_message<'a>(
    outgoing: &'a mpsc::Sender<Message>,
    cancel: &CancelHandle,
    closed: &mut watch::Receiver<bool>,
) -> Result<mpsc::Permit<'a, Message>, Reason> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Reason::CancelRequested),
        _ = wait_closed(closed) => Err(Reason::ConnectionLost),
        result = tokio::time::timeout(WRITE_DEADLINE, outgoing.reserve()) => match result {
            Ok(Ok(permit)) => Ok(permit),
            _ => Err(Reason::ConnectionLost),
        },
    }
}

fn send_dispatch(
    permit: mpsc::Permit<'_, Message>,
    message: Message,
    _admission: cerebellum_computer::dispatch::MayAct,
    activity: &std::sync::Weak<cerebellum_browser::browser::activity::Call>,
) {
    cerebellum_browser::browser::activity::begin(activity);
    permit.send(message);
}

async fn next_reply(
    replies: &mut mpsc::Receiver<MessageBody>,
    cancel: &CancelHandle,
    closed: &mut watch::Receiver<bool>,
    duration: Duration,
    reason: Reason,
) -> Result<MessageBody, Reason> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Reason::CancelRequested),
        _ = wait_closed(closed) => Err(Reason::ConnectionLost),
        result = tokio::time::timeout(duration, replies.recv()) => match result {
            Ok(Some(message)) => Ok(message),
            Ok(None) => Err(Reason::ConnectionLost),
            Err(_) => Err(reason),
        },
    }
}

#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    windows,
    all(unix, any(test, chrome_fixtures))
))]
mod admission;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    windows,
    all(unix, any(test, chrome_fixtures))
))]
mod listener;
#[cfg(target_os = "macos")]
mod native_host_registration;
#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    windows,
    all(unix, any(test, chrome_fixtures))
))]
pub use listener::BridgeListener;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub use listener::ListenerTask;
mod late_proof;
pub use late_proof::DETACH_PROOF_DEADLINE;
mod outgoing;
#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    windows,
    all(unix, any(test, chrome_fixtures))
))]
mod session;
#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    all(unix, any(test, chrome_fixtures))
))]
pub(crate) mod socket;
#[cfg(windows)]
mod windows;
#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    windows,
    all(unix, any(test, chrome_fixtures))
))]
mod withdrawal;

#[cfg(windows)]
pub fn windows_build_admits() -> bool {
    windows::build_enabled()
}

#[cfg(test)]
mod tests;

#[cfg(any(test, all(unix, chrome_fixtures)))]
pub(crate) mod wire_fixture;
