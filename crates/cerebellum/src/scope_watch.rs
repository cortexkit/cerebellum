//! Ending what a session scope allowed once the scope itself has ended.
//!
//! # Why
//!
//! A route opened under a session scope carries the daemon's stamp of that
//! scope, `(owner, ref, scope_epoch)`. A browser opened on such a route, and
//! the grants and questions its conversation holds, belong to that session.
//! When the session ends (its owner removes the scope, or starts a new session
//! under the same ref at a higher epoch) they must end with it.
//!
//! # The rule that matters most: act only on a definitive end
//!
//! Routes close for ordinary reasons too: a client reconnecting, a module or
//! daemon restart. The route GOODBYE a module receives carries no reason, and
//! right after a daemon restart every scope reads as "not live" until its owner
//! syncs again. Closing a browser on that guess would destroy an agent's work.
//! So a scoped route closing only starts a question to the daemon,
//! `scope.describe`, and the scope is treated as ended only when the answer is
//! definitive (see [`classify`]). Anything else (an owner that has not synced
//! since a daemon restart, an error, no answer, a daemon too old to have
//! `scope.describe`) leaves everything in place. The browser idle reaper is the
//! backstop for an owner that never comes back.
//!
//! # How the question is sent
//!
//! `scope.describe` is a module control request: a `REQUEST` frame on channel
//! 0 of this module's own daemon connection, written through the same frame
//! writer every reply uses. The daemon answers on channel 0 with a `RESPONSE`
//! (or an `ERROR`) carrying the same correlation id. Inbound responses on
//! channel 0 can only answer requests this module sent (the daemon's own
//! requests arrive as `REQUEST` frames), so [`ControlRequests`] matches an
//! answer to its question by correlation id alone. Each question is bounded by
//! [`SCOPE_DESCRIBE_TIMEOUT`], at most [`MAX_CONTROL_REQUESTS_IN_FLIGHT`] are
//! outstanding at once, and at most one per scope is asked at a time. None of
//! it runs on the frame loop: the loop only hands answers over.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde_json::Value;
use subc_protocol::scope::{ScopeStamp, ScopeStatus};
use subc_protocol::session::{ModuleControlRequestFromModule, ModuleControlResponseToModule};
use subc_protocol::{Frame, FrameType, Principal};
use tokio::sync::{mpsc, oneshot};

/// How long one `scope.describe` may wait for its answer. The daemon answers
/// it from memory under one read lock, so an answer later than this means the
/// connection or the daemon is in trouble; the question then counts as
/// unanswered, which is never read as an end.
pub const SCOPE_DESCRIBE_TIMEOUT: Duration = Duration::from_secs(5);

/// How often a scope that is still unresolved is asked about again, while a
/// browser it opened is still open and no route under it is bound.
///
/// With no route open nothing else would notice the scope ending, so without
/// this a revoked session's browser would run until the idle reaper, up to ten
/// minutes. Thirty seconds bounds that to about half a minute, and costs one
/// small in-memory lookup in the daemon per open browser per interval, which is
/// nothing next to the browser itself. It is also well past the few seconds an
/// owner takes to sync again after a daemon restart, so a browser waiting out a
/// restart is asked about a handful of times at most.
pub const SCOPE_RECHECK_INTERVAL: Duration = Duration::from_secs(30);

/// The most module control requests outstanding at once. A module that cannot
/// get an answer should not pile up questions without bound; one past this is
/// treated as unanswered.
pub const MAX_CONTROL_REQUESTS_IN_FLIGHT: usize = 64;

/// Module-originated channel-0 correlations are partitioned by request family.
/// Each discriminant starts a range and ends the preceding one.
#[repr(u64)]
#[derive(Clone, Copy)]
pub(crate) enum CorrelationRange {
    Scope = 1 << 40,
    Claim = 1 << 48,
    Launch = 1 << 52,
    Config = 1 << 56,
    Operator = 1 << 63,
}

impl CorrelationRange {
    const fn last(self) -> u64 {
        match self {
            Self::Scope => Self::Claim as u64 - 1,
            Self::Claim => Self::Launch as u64 - 1,
            Self::Launch => Self::Config as u64 - 1,
            Self::Config => Self::Operator as u64 - 1,
            Self::Operator => u64::MAX,
        }
    }

    pub(crate) fn contains(self, corr: u64) -> bool {
        (self as u64..=self.last()).contains(&corr)
    }
}

pub(crate) struct Correlations {
    // Store the last issued value so even the operator range can issue its
    // inclusive endpoint without needing an out-of-range exhaustion sentinel.
    last_allocated: AtomicU64,
    last: u64,
}

impl Correlations {
    pub(crate) const fn new(range: CorrelationRange) -> Self {
        Self {
            last_allocated: AtomicU64::new(range as u64 - 1),
            last: range.last(),
        }
    }

    pub(crate) fn allocate(&self) -> Option<u64> {
        self.last_allocated
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
                last.checked_add(1).filter(|next| *next <= self.last)
            })
            .ok()
            .map(|previous| previous + 1)
    }

    #[cfg(test)]
    pub(crate) fn seed_last_allocated(&mut self, last: u64) {
        *self.last_allocated.get_mut() = last;
    }
}

/// What the daemon sent back for one control request.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlAnswer {
    Response(Value),
    Error(Value),
}

/// This module's outstanding channel-0 requests to the daemon.
pub struct ControlRequests {
    correlations: Correlations,
    pending: Mutex<HashMap<u64, PendingControl>>,
    connection: std::sync::OnceLock<mpsc::WeakSender<Frame>>,
}

struct PendingControl {
    operation: String,
    answer: oneshot::Sender<ControlAnswer>,
}

struct ForgetControl<'a>(&'a ControlRequests, u64);
impl Drop for ForgetControl<'_> {
    fn drop(&mut self) {
        self.0
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.1);
    }
}

impl Default for ControlRequests {
    fn default() -> Self {
        Self::new(CorrelationRange::Scope)
    }
}

impl ControlRequests {
    pub(crate) fn new(range: CorrelationRange) -> Self {
        Self {
            correlations: Correlations::new(range),
            pending: Mutex::new(HashMap::new()),
            connection: std::sync::OnceLock::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn seed_last_allocated(&mut self, last: u64) {
        self.correlations.seed_last_allocated(last);
    }

    /// Attach the module connection only after its daemon handshake succeeds.
    /// Isolated planes have no connection and cannot invent scope authority.
    pub fn connect(&self, writer: &mpsc::Sender<Frame>) -> bool {
        // Plane clones may outlive the connection. Retaining its writer here
        // would prevent the egress channel from ever closing during shutdown.
        self.connection.set(writer.downgrade()).is_ok()
    }

    pub(crate) async fn request_connected(
        &self,
        request: &impl serde::Serialize,
        deadline: Duration,
    ) -> Option<ControlAnswer> {
        let writer = self.connection.get()?.upgrade()?;
        self.request(&writer, request, deadline).await
    }

    /// Send `request` on channel 0 and wait up to `deadline` for its answer.
    /// `None` when it could not be sent, the correlation range is exhausted,
    /// too many are outstanding, or no answer came in time.
    pub async fn request(
        &self,
        writer: &mpsc::Sender<Frame>,
        request: &impl serde::Serialize,
        deadline: Duration,
    ) -> Option<ControlAnswer> {
        self.request_with_version(
            writer,
            request,
            Some(deadline),
            subc_protocol::PROTOCOL_VERSION,
        )
        .await
    }

    pub(crate) async fn request_with_version(
        &self,
        writer: &mpsc::Sender<Frame>,
        request: &impl serde::Serialize,
        deadline: Option<Duration>,
        ver: u8,
    ) -> Option<ControlAnswer> {
        let body = serde_json::to_vec(request).ok()?;
        let value: Value = serde_json::from_slice(&body).ok()?;
        let operation = value.get("op")?.as_str()?.to_owned();
        let corr = self.correlations.allocate()?;
        let (answered, answer) = oneshot::channel();
        {
            let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            if pending.len() >= MAX_CONTROL_REQUESTS_IN_FLIGHT {
                return None;
            }
            pending.insert(
                corr,
                PendingControl {
                    operation,
                    answer: answered,
                },
            );
        }
        let _forget = ForgetControl(self, corr);
        let frame = Frame::build_with_version(
            ver,
            FrameType::Request,
            crate::control_flags(),
            0,
            0,
            corr,
            body,
        )
        .ok()?;
        let wait = async {
            writer.send(frame).await.ok()?;
            answer.await.ok()
        };
        match deadline {
            Some(deadline) => tokio::time::timeout(deadline, wait).await.ok().flatten(),
            None => wait.await,
        }
    }

    /// Hand an answer that arrived on channel 0 to whoever asked. Returns
    /// whether anyone was waiting for it.
    pub fn deliver(&self, corr: u64, answer: ControlAnswer) -> bool {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if let ControlAnswer::Response(body) = &answer {
            if pending
                .get(&corr)
                .is_none_or(|waiting| body["op"] != waiting.operation)
            {
                return false;
            }
        }
        pending
            .remove(&corr)
            .is_some_and(|waiting| waiting.answer.send(answer).is_ok())
    }

    /// How many requests are waiting for an answer.
    pub fn outstanding(&self) -> usize {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// The part of a `scope.describe` answer the decision reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DescribeAnswer {
    pub status: ScopeStatus,
    pub scope_epoch: Option<u64>,
    pub owner_synced: bool,
    pub owner_configured: bool,
}

impl DescribeAnswer {
    /// Read a daemon answer. An error frame, or a body that is not a
    /// `scope.describe` answer, reads as no answer at all.
    pub fn from_control(answer: Option<ControlAnswer>) -> Option<Self> {
        let Some(ControlAnswer::Response(body)) = answer else {
            return None;
        };
        match serde_json::from_value::<ModuleControlResponseToModule>(body).ok()? {
            ModuleControlResponseToModule::ScopeDescribe {
                status,
                scope_epoch,
                owner_synced,
                owner_configured,
                ..
            } => Some(Self {
                status,
                scope_epoch,
                owner_synced,
                owner_configured,
            }),
            _ => None,
        }
    }
}

/// What a describe answer says about a session held at `recorded_epoch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeVerdict {
    /// The session has definitely ended.
    Ended,
    /// It may still be live, or the daemon cannot say yet. Nothing is ended.
    Unresolved,
}

/// Decide whether the session held at `recorded_epoch` has definitely ended.
///
/// Definitive, following the daemon's reader rules:
/// - `ended` at or after the recorded epoch;
/// - `live` at a higher epoch: a new session reused the ref, so the old one
///   ended;
/// - `not_live` with `owner_synced`: an owner's first sync after a daemon
///   restart is its full set, so a ref missing from it is gone;
/// - `not_live` with the owner not configured: it will never sync again.
///
/// Everything else is unresolved: `live` at the recorded epoch, `not_live`
/// from a configured owner that has not synced since a daemon restart, an
/// answer with no epoch where one is needed, an error, or no answer.
pub fn classify(answer: Option<&DescribeAnswer>, recorded_epoch: u64) -> ScopeVerdict {
    let Some(answer) = answer else {
        return ScopeVerdict::Unresolved;
    };
    let ended = match answer.status {
        ScopeStatus::Ended => answer
            .scope_epoch
            .is_some_and(|epoch| epoch >= recorded_epoch),
        ScopeStatus::Live => answer
            .scope_epoch
            .is_some_and(|epoch| epoch > recorded_epoch),
        ScopeStatus::NotLive => answer.owner_synced || !answer.owner_configured,
    };
    if ended {
        ScopeVerdict::Ended
    } else {
        ScopeVerdict::Unresolved
    }
}

/// One session scope, as a stamp names it.
#[derive(Debug, Clone, Eq)]
pub struct ScopeKey {
    pub owner: Principal,
    pub scope_ref: String,
    pub scope_epoch: u64,
}

impl PartialEq for ScopeKey {
    fn eq(&self, other: &Self) -> bool {
        self.projection() == other.projection()
    }
}

impl std::hash::Hash for ScopeKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.projection().hash(state);
    }
}

impl ScopeKey {
    /// An older epoch of the same scope names an ended session.
    #[cfg(any(windows, test, takeover_timed_approval_reviewed))]
    pub(crate) fn precedes(&self, current: &Self) -> bool {
        self.scope_epoch < current.scope_epoch
            && self.scope_ref == current.scope_ref
            && self.projection().0 == current.projection().0
    }

    fn projection(&self) -> (String, &str, u64) {
        let owner = cerebellum_core::principal::read_legacy_scope_owner(&self.owner);
        (
            crate::journal::call_records::principal_label(Some(&owner)),
            &self.scope_ref,
            self.scope_epoch,
        )
    }

    pub fn from_stamp(stamp: &ScopeStamp) -> Self {
        Self {
            owner: stamp.owner.clone(),
            scope_ref: stamp.scope_ref.clone(),
            scope_epoch: stamp.scope_epoch,
        }
    }

    /// Whether `stamp` names this scope.
    pub fn names(&self, stamp: &ScopeStamp) -> bool {
        self == &Self::from_stamp(stamp)
    }

    /// Whether `other` names the same scope with the owner spelled the same
    /// way, unlike `==`, which reads the retired `prefrontal-core` spelling as
    /// `prefrontal` for lifecycle matching.
    pub(crate) fn is_exactly(&self, other: &Self) -> bool {
        self.owner == other.owner
            && self.scope_ref == other.scope_ref
            && self.scope_epoch == other.scope_epoch
    }
}

#[derive(Debug, Default)]
struct Watched {
    /// The conversation key of each route under this scope that has closed.
    conversations: BTreeSet<String>,
    /// Woken when another route under the scope closes while its watcher
    /// waits out an interval, so that close is asked about at once rather
    /// than at the next interval.
    closed_again: std::sync::Arc<tokio::sync::Notify>,
}

/// The highest epoch cerebellum has seen stamped for one `(owner, ref)`, and
/// the conversations routes stamped with it carried.
#[derive(Debug, Default)]
struct EpochSeen {
    epoch: u64,
    conversations: BTreeSet<String>,
    #[cfg(takeover_timed_approval_reviewed)]
    timed_ended_through: Option<u64>,
}

/// What this module has seen of one `(exact owner, ref)` for screenshot
/// resolves: the highest epoch bound and the latest epoch known to have ended.
#[derive(Debug, Default)]
struct CaptureSeen {
    epoch: u64,
    ended_through: Option<u64>,
}

/// The key of the screenshot fence: the owner exactly as the stamp spelled it,
/// and the ref. Unlike [`ScopeKey`]'s equality, the retired `prefrontal-core`
/// spelling is not read as `prefrontal` here, because releasing bytes is a
/// live authorization and must name the scope the daemon stamped.
fn capture_fence_key(owner: &Principal, scope_ref: &str) -> (String, String) {
    (
        crate::journal::call_records::principal_label(Some(owner)),
        scope_ref.to_owned(),
    )
}

/// Whether a `scope.describe` answer confirms that exactly `key` is live now.
///
/// The answer must be `live` at the key's epoch and carry the daemon's stamp
/// naming the same owner (same spelling), ref and epoch. A stamp whose
/// `expires_at_ms` has passed is refused even though the daemon still reads it
/// as live: daemons before 0.61.4 answer `live` for an expired scope until
/// their periodic sweep retires it.
pub(crate) fn confirms_live_capture(
    answer: Option<ControlAnswer>,
    key: &ScopeKey,
    now_ms: u64,
) -> bool {
    let Some(ControlAnswer::Response(body)) = answer else {
        return false;
    };
    let Ok(ModuleControlResponseToModule::ScopeDescribe {
        status: ScopeStatus::Live,
        scope_epoch: Some(epoch),
        scope: Some(stamp),
        ..
    }) = serde_json::from_value(body)
    else {
        return false;
    };
    epoch == key.scope_epoch
        && stamp.owner == key.owner
        && stamp.scope_ref == key.scope_ref
        && stamp.scope_epoch == key.scope_epoch
        && stamp.expires_at_ms.is_none_or(|expires| expires > now_ms)
}

/// What a stamped bind says about its session's epoch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindEpoch {
    /// The highest epoch seen for its `(owner, ref)`, or the first.
    Current,
    /// Higher than any seen before: every lower epoch of this `(owner, ref)`
    /// has ended, the same as a `live` answer at a higher epoch says. The
    /// conversations those epochs' routes carried are returned so what they
    /// were allowed can be ended before the new route is served.
    Advanced {
        ended_conversations: BTreeSet<String>,
    },
    /// Lower than an epoch already seen: an ended session. Refused.
    Stale { current: u64 },
}

/// The scopes whose routes closed and whose end has not been settled, and how
/// to ask the daemon about them.
pub struct ScopeRevocation {
    pub control: ControlRequests,
    watched: Mutex<HashMap<ScopeKey, Watched>>,
    /// Keyed by `(owner label, ref)`. Grants and questions are keyed by
    /// conversation, and an owner may reuse a ref for a new session whose
    /// route binds before anything noticed the old one ending. This is what
    /// lets the bind itself notice, so a new session never serves under what a
    /// person allowed the old one.
    epochs: Mutex<HashMap<(String, String), EpochSeen>>,
    /// The screenshot fence, keyed by [`capture_fence_key`]. It is separate
    /// from `epochs` because the two read owners differently: browser and
    /// grant lifecycle matches the retired `prefrontal-core` spelling to
    /// `prefrontal` so an old record still finds its session, while releasing
    /// screenshot bytes is a live authorization and uses the exact spelling.
    captures: Mutex<HashMap<(String, String), CaptureSeen>>,
    /// How long an unresolved scope waits before it is asked about again.
    /// [`SCOPE_RECHECK_INTERVAL`] in production; tests shorten it.
    pub recheck_interval: Duration,
    /// How long one describe may wait. [`SCOPE_DESCRIBE_TIMEOUT`] in
    /// production; tests shorten it.
    pub describe_timeout: Duration,
}

#[cfg(takeover_timed_approval_reviewed)]
pub(crate) fn end_timed_takeover(
    planes: &crate::Planes,
    key: &ScopeKey,
    answer: Option<&DescribeAnswer>,
) {
    // An Ended answer also retires the reported epoch, unlike a Live answer.
    let ended = ScopeKey {
        scope_epoch: answer
            .filter(|answer| answer.status == ScopeStatus::Ended)
            .and_then(|answer| answer.scope_epoch)
            .map_or(key.scope_epoch, |reported| reported.max(key.scope_epoch)),
        ..key.clone()
    };
    planes.scopes.note_timed_scope_end(&ended);
    planes
        .management
        .computer_grants()
        .revoke_timed_takeover_scopes(|scope| scope == &ended || scope.precedes(&ended));
}

#[cfg(takeover_timed_approval_reviewed)]
pub(crate) fn revoke_timed_before_bind(planes: &crate::Planes, stamp: &ScopeStamp) {
    let current = ScopeKey::from_stamp(stamp);
    planes
        .management
        .computer_grants()
        .revoke_timed_takeover_scopes(|scope| scope.precedes(&current));
}

#[cfg(takeover_timed_approval_reviewed)]
pub(crate) fn has_live_timed_takeover(planes: &crate::Planes, key: &ScopeKey) -> bool {
    planes
        .management
        .computer_grants()
        .has_live_timed_takeover_scope(key, planes.lease_clock.as_ref())
}

impl Default for ScopeRevocation {
    fn default() -> Self {
        Self {
            control: ControlRequests::default(),
            watched: Mutex::new(HashMap::new()),
            epochs: Mutex::new(HashMap::new()),
            captures: Mutex::new(HashMap::new()),
            recheck_interval: SCOPE_RECHECK_INTERVAL,
            describe_timeout: SCOPE_DESCRIBE_TIMEOUT,
        }
    }
}

impl ScopeRevocation {
    /// Intervals shortened for tests that exercise the re-ask without waiting
    /// out the production ones.
    pub fn with_intervals(recheck_interval: Duration, describe_timeout: Duration) -> Self {
        Self {
            recheck_interval,
            describe_timeout,
            ..Self::default()
        }
    }

    fn watched(&self) -> std::sync::MutexGuard<'_, HashMap<ScopeKey, Watched>> {
        self.watched.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Note a bind stamped with `stamp` carrying `conversation_key`, and say
    /// whether its epoch is current, newer than any seen, or already ended.
    ///
    /// On an advance, any watcher of a lower epoch of the same `(owner, ref)`
    /// stops holding its conversations: they are returned here to be ended
    /// now, rather than after that watcher's next answer.
    /// A bind that doesn't admit session calls passes no `conversation_key`:
    /// its epoch still counts, but it names no conversation whose browser,
    /// grants or images could be revoked.
    pub fn note_bind(&self, stamp: &ScopeStamp, conversation_key: Option<&str>) -> BindEpoch {
        // Both registers learn the epoch here: the screenshot fence under the
        // exact owner spelling, the lifecycle register below under the legacy
        // projection.
        self.note_capture_epoch(stamp);
        let owner = ScopeKey::from_stamp(stamp).projection().0;
        let mut epochs = self.epochs.lock().unwrap_or_else(PoisonError::into_inner);
        let seen = epochs
            .entry((owner, stamp.scope_ref.clone()))
            .or_insert_with(|| EpochSeen {
                epoch: stamp.scope_epoch,
                ..EpochSeen::default()
            });
        if stamp.scope_epoch < seen.epoch {
            return BindEpoch::Stale {
                current: seen.epoch,
            };
        }
        let verdict = if stamp.scope_epoch > seen.epoch {
            let mut ended_conversations = std::mem::take(&mut seen.conversations);
            seen.epoch = stamp.scope_epoch;
            let mut watched = self.watched();
            let superseded: Vec<ScopeKey> = watched
                .keys()
                .filter(|key| {
                    cerebellum_core::principal::read_legacy_scope_owner(&key.owner)
                        == cerebellum_core::principal::read_legacy_scope_owner(&stamp.owner)
                        && key.scope_ref == stamp.scope_ref
                        && key.scope_epoch < stamp.scope_epoch
                })
                .cloned()
                .collect();
            for key in superseded {
                if let Some(old) = watched.remove(&key) {
                    ended_conversations.extend(old.conversations);
                }
            }
            BindEpoch::Advanced {
                ended_conversations,
            }
        } else {
            BindEpoch::Current
        };
        if let Some(conversation_key) = conversation_key {
            seen.conversations.insert(conversation_key.to_string());
        }
        verdict
    }

    /// Whether a newer epoch of `stamp`'s `(owner, ref)` has been seen, which
    /// means `stamp`'s session has ended. A route still bound under it (its
    /// close not yet delivered) must serve nothing more.
    pub fn is_superseded(&self, stamp: &ScopeStamp) -> bool {
        let owner = ScopeKey::from_stamp(stamp).projection().0;
        self.epochs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(owner, stamp.scope_ref.clone()))
            .is_some_and(|seen| seen.epoch > stamp.scope_epoch)
    }

    #[cfg(takeover_timed_approval_reviewed)]
    pub(crate) fn note_timed_scope_end(&self, key: &ScopeKey) {
        let (owner, scope_ref, epoch) = key.projection();
        let mut epochs = self.epochs.lock().unwrap_or_else(PoisonError::into_inner);
        let seen = epochs.entry((owner, scope_ref.to_owned())).or_default();
        seen.timed_ended_through = seen.timed_ended_through.max(Some(epoch));
    }

    /// A call that began before the bind or describe answer must not recreate
    /// a timed approval after that answer has invalidated its worker session.
    #[cfg(takeover_timed_approval_reviewed)]
    pub(crate) fn timed_scope_ended(&self, key: &ScopeKey) -> bool {
        let (owner, scope_ref, epoch) = key.projection();
        self.epochs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(owner, scope_ref.to_owned()))
            .is_some_and(|seen| seen.epoch > epoch || seen.timed_ended_through >= Some(epoch))
    }

    /// Note that a route under `key`, carrying `conversation_key`, closed.
    /// Returns true when nobody is watching the scope yet, so the caller
    /// starts the one watcher it gets.
    pub fn note_closed(&self, key: &ScopeKey, conversation_key: &str) -> bool {
        let mut watched = self.watched();
        let starting = !watched.contains_key(key);
        let entry = watched.entry(key.clone()).or_default();
        entry.conversations.insert(conversation_key.to_string());
        if !starting {
            entry.closed_again.notify_one();
        }
        starting
    }

    /// Retained consent cards need a scope watcher without claiming that a
    /// browser conversation was open in this process. Share any existing watch.
    pub(crate) fn note_retained(&self, key: &ScopeKey) -> bool {
        let mut watched = self.watched();
        if let std::collections::hash_map::Entry::Vacant(entry) = watched.entry(key.clone()) {
            entry.insert(Watched::default());
            true
        } else {
            false
        }
    }

    /// What wakes `key`'s watcher when another route under it closes.
    pub fn closed_again(&self, key: &ScopeKey) -> std::sync::Arc<tokio::sync::Notify> {
        self.watched()
            .entry(key.clone())
            .or_default()
            .closed_again
            .clone()
    }

    /// The conversations noted for `key` so far.
    pub fn conversations(&self, key: &ScopeKey) -> BTreeSet<String> {
        self.watched()
            .get(key)
            .map(|watched| watched.conversations.clone())
            .unwrap_or_default()
    }

    /// Stop watching `key`, returning the conversations it had noted.
    pub fn finish(&self, key: &ScopeKey) -> BTreeSet<String> {
        self.watched()
            .remove(key)
            .map(|watched| watched.conversations)
            .unwrap_or_default()
    }

    /// Record in the screenshot fence that `stamp`'s epoch has been bound, so
    /// a screenshot of any lower epoch of the same exact `(owner, ref)` no
    /// longer resolves. Run binds call this alone: they borrow their head's
    /// conversation, so the lifecycle register must not end anything for them.
    pub(crate) fn note_capture_epoch(&self, stamp: &ScopeStamp) {
        let mut captures = self.captures.lock().unwrap_or_else(PoisonError::into_inner);
        let seen = captures
            .entry(capture_fence_key(&stamp.owner, &stamp.scope_ref))
            .or_default();
        seen.epoch = seen.epoch.max(stamp.scope_epoch);
    }

    /// Record a definitive end of exactly `key` (its owner as spelled) in the
    /// screenshot fence, without clearing conversation keys: a new bind may
    /// still need them to revoke older browser sessions and grants.
    pub(crate) fn record_capture_end(&self, key: &ScopeKey) {
        let mut captures = self.captures.lock().unwrap_or_else(PoisonError::into_inner);
        let seen = captures
            .entry(capture_fence_key(&key.owner, &key.scope_ref))
            .or_default();
        seen.ended_through = seen.ended_through.max(Some(key.scope_epoch));
    }

    /// Record a definitive end a watcher read. A watcher asks the daemon under
    /// the current owner spelling (see [`scope_describe_request`]), so the end
    /// is recorded for that owner, which is the scope the answer is about.
    ///
    /// The epoch the daemon reported counts too, not only the watched one: an
    /// `ended` answer at a higher epoch ends every epoch up to it, and a
    /// `live` answer at a higher epoch ends every epoch below it. Either can
    /// name a newer session whose screenshot a resolve is still checking.
    pub(crate) fn record_watched_end(&self, key: &ScopeKey, answer: Option<&DescribeAnswer>) {
        let owner = cerebellum_core::principal::read_legacy_scope_owner(&key.owner);
        let mut captures = self.captures.lock().unwrap_or_else(PoisonError::into_inner);
        let seen = captures
            .entry(capture_fence_key(&owner, &key.scope_ref))
            .or_default();
        seen.ended_through = seen.ended_through.max(Some(key.scope_epoch));
        let reported =
            answer.and_then(|answer| answer.scope_epoch.map(|epoch| (answer.status, epoch)));
        match reported {
            Some((ScopeStatus::Ended, epoch)) => {
                seen.ended_through = seen.ended_through.max(Some(epoch));
            }
            Some((ScopeStatus::Live, epoch)) => seen.epoch = seen.epoch.max(epoch),
            _ => {}
        }
    }

    /// After ordinary browser and grant revocation, release this epoch's keys.
    pub(crate) fn forget_ended(&self, key: &ScopeKey) {
        let (owner, scope_ref, epoch) = key.projection();
        if let Some(seen) = self
            .epochs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(&(owner, scope_ref.to_owned()))
            .filter(|seen| seen.epoch == epoch)
        {
            seen.conversations.clear();
        }
    }

    /// Order the final capture read against a local end or rollover. Finding
    /// no recorded end here doesn't prove the capture is live; only the
    /// daemon's Live answer does.
    pub(crate) fn with_current_capture_epochs<'a, T>(
        &self,
        keys: impl IntoIterator<Item = &'a ScopeKey>,
        read: impl FnOnce() -> T,
    ) -> Option<T> {
        let captures = self.captures.lock().unwrap_or_else(PoisonError::into_inner);
        if keys.into_iter().any(|key| {
            captures
                .get(&capture_fence_key(&key.owner, &key.scope_ref))
                .is_some_and(|seen| {
                    seen.epoch > key.scope_epoch || seen.ended_through >= Some(key.scope_epoch)
                })
        }) {
            return None;
        }
        Some(read())
    }

    /// Require a fresh positive answer. A route may be left behind when a scope
    /// closes, so neither the route table nor a previous Live answer suffices.
    pub(crate) async fn describe_live_capture(
        &self,
        key: &ScopeKey,
        deadline: Option<tokio::time::Instant>,
    ) -> bool {
        if self.with_current_capture_epochs([key], || ()).is_none() {
            return false;
        }
        let budget = deadline.map_or(self.describe_timeout, |end| {
            self.describe_timeout
                .min(end.saturating_duration_since(tokio::time::Instant::now()))
        });
        if budget.is_zero() {
            return false;
        }
        // Ask about the owner exactly as the capture's stamp spelled it.
        let request = ModuleControlRequestFromModule::ScopeDescribe {
            owner: key.owner.clone(),
            scope_ref: key.scope_ref.clone(),
        };
        let reply = self.control.request_connected(&request, budget).await;
        let answer = DescribeAnswer::from_control(reply.clone());
        if classify(answer.as_ref(), key.scope_epoch) == ScopeVerdict::Ended {
            self.record_capture_end(key);
        }
        confirms_live_capture(reply, key, crate::wall_clock_ms())
    }

    /// All admitted conversation keys recorded for this exact epoch.
    pub(crate) fn epoch_conversations(&self, key: &ScopeKey) -> BTreeSet<String> {
        let (owner, scope_ref, epoch) = key.projection();
        self.epochs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(owner, scope_ref.to_owned()))
            .filter(|seen| seen.epoch == epoch)
            .map(|seen| seen.conversations.clone())
            .unwrap_or_default()
    }

    /// Whether anything watches `key`.
    pub fn is_watching(&self, key: &ScopeKey) -> bool {
        self.watched().contains_key(key)
    }

    /// Resolve a retained scope against the owner's current daemon registration.
    pub async fn describe(
        &self,
        writer: &mpsc::Sender<Frame>,
        key: &ScopeKey,
    ) -> Option<DescribeAnswer> {
        let request = scope_describe_request(key);
        DescribeAnswer::from_control(
            self.control
                .request(writer, &request, self.describe_timeout)
                .await,
        )
    }
}

fn scope_describe_request(key: &ScopeKey) -> ModuleControlRequestFromModule {
    ModuleControlRequestFromModule::ScopeDescribe {
        owner: cerebellum_core::principal::read_legacy_scope_owner(&key.owner),
        scope_ref: key.scope_ref.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn correlation_boundary_preserves_all_first_values() {
        for (range, first) in [
            (CorrelationRange::Scope, 1 << 40),
            (CorrelationRange::Claim, 1 << 48),
            (CorrelationRange::Launch, 1 << 52),
            (CorrelationRange::Config, 1 << 56),
            (CorrelationRange::Operator, 1 << 63),
        ] {
            let correlations = Correlations::new(range);
            assert_eq!(correlations.allocate(), Some(first));
            assert_eq!(correlations.allocate(), Some(first + 1));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn scope_correlation_boundary_refuses_without_sending() {
        let last = (1 << 48) - 1;
        let mut requests = ControlRequests::default();
        requests.seed_last_allocated(last - 1);
        let (writer, mut outgoing) = mpsc::channel(4);
        let request = serde_json::json!({"op":"scope.describe"});

        assert_eq!(
            requests
                .request(&writer, &request, SCOPE_DESCRIBE_TIMEOUT)
                .await,
            None
        );
        assert_eq!(outgoing.try_recv().unwrap().header.corr, last);
        for _ in 0..2 {
            assert_eq!(
                requests
                    .request(&writer, &request, SCOPE_DESCRIBE_TIMEOUT)
                    .await,
                None
            );
            assert!(matches!(
                outgoing.try_recv(),
                Err(mpsc::error::TryRecvError::Empty)
            ));
        }
        assert_eq!(requests.outstanding(), 0);
    }

    #[test]
    fn prefrontal_rename_scope_keys_share_state() {
        use std::hash::{Hash, Hasher};
        for (before, after) in [
            ("prefrontal-core", "prefrontal"),
            ("prefrontal", "prefrontal-core"),
        ] {
            let mut stamp = crate::computer_grants::tests::stamp("rename-scope");
            stamp.owner = Principal::Reserved {
                module_id: before.into(),
            };
            let old = ScopeKey::from_stamp(&stamp);
            let scopes = ScopeRevocation::default();
            assert_eq!(
                scopes.note_bind(&stamp, Some("conversation")),
                BindEpoch::Current
            );
            assert!(scopes.note_closed(&old, "conversation"));
            stamp.owner = Principal::Reserved {
                module_id: after.into(),
            };
            let new = ScopeKey::from_stamp(&stamp);
            assert_eq!(
                old.owner,
                Principal::Reserved {
                    module_id: before.into()
                }
            );
            assert_eq!(
                new.owner,
                Principal::Reserved {
                    module_id: after.into()
                }
            );
            assert_eq!(old, new);
            assert!(old.names(&stamp));
            let hash = |key: &ScopeKey| {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                key.hash(&mut hasher);
                hasher.finish()
            };
            assert_eq!(hash(&old), hash(&new));
            assert!(!scopes.note_closed(&new, "second"));
            assert_eq!(scopes.conversations(&new).len(), 2);
            stamp.scope_ref.push_str("-different");
            assert_ne!(old, ScopeKey::from_stamp(&stamp));
            stamp.scope_ref = old.scope_ref.clone();
            stamp.scope_epoch += 1;
            assert_ne!(old, ScopeKey::from_stamp(&stamp));
            assert!(matches!(
                scopes.note_bind(&stamp, Some("new")),
                BindEpoch::Advanced { .. }
            ));
            assert!(scopes.is_superseded(&subc_protocol::scope::ScopeStamp::new(
                old.owner.clone(),
                old.scope_ref.clone(),
                old.scope_epoch,
                subc_protocol::scope::ScopeKind::Head,
            )));
            stamp.scope_epoch = old.scope_epoch;
            stamp.owner = Principal::Reserved {
                module_id: "prefrontal-corex".into(),
            };
            assert_ne!(old, ScopeKey::from_stamp(&stamp));
        }
    }

    /// A definitive end drops the conversations its epoch noted, so many
    /// sequential sessions on distinct refs hold no conversation strings once
    /// they end. The epoch stays: a late bind of a lower epoch still refuses.
    #[test]
    fn an_ended_scope_forgets_its_conversations_but_still_refuses_stale_binds() {
        let scopes = ScopeRevocation::default();
        let mut stamp = crate::computer_grants::tests::stamp("ended-scope");
        stamp.scope_epoch = 2;
        assert_eq!(scopes.note_bind(&stamp, Some("first")), BindEpoch::Current);
        assert_eq!(scopes.note_bind(&stamp, Some("second")), BindEpoch::Current);
        let older = ScopeKey {
            scope_epoch: 1,
            ..ScopeKey::from_stamp(&stamp)
        };
        scopes.record_capture_end(&older);
        let current = ScopeKey::from_stamp(&stamp);
        assert_eq!(
            scopes.epoch_conversations(&current).len(),
            2,
            "an older epoch's end leaves the current epoch's conversations"
        );
        scopes.record_capture_end(&current);
        assert_eq!(
            scopes.epoch_conversations(&current),
            BTreeSet::from(["first".into(), "second".into()])
        );
        assert!(scopes
            .with_current_capture_epochs([&current], || ())
            .is_none());
        scopes.forget_ended(&current);
        assert!(scopes.epoch_conversations(&current).is_empty());
        let mut late = stamp.clone();
        late.scope_epoch = 1;
        assert_eq!(
            scopes.note_bind(&late, Some("late")),
            BindEpoch::Stale { current: 2 }
        );
        stamp.scope_epoch = 3;
        assert_eq!(
            scopes.note_bind(&stamp, Some("next")),
            BindEpoch::Advanced {
                ended_conversations: BTreeSet::new()
            }
        );
    }

    #[test]
    fn image_end_does_not_consume_keys_needed_by_concurrent_rollover() {
        let scopes = ScopeRevocation::default();
        let mut stamp = crate::computer_grants::tests::stamp("ended-scope");
        assert_eq!(
            scopes.note_bind(&stamp, Some("old-chat")),
            BindEpoch::Current
        );
        let ended = ScopeKey::from_stamp(&stamp);
        scopes.record_capture_end(&ended);
        stamp.scope_epoch += 1;
        assert_eq!(
            scopes.note_bind(&stamp, Some("new-chat")),
            BindEpoch::Advanced {
                ended_conversations: BTreeSet::from(["old-chat".into()]),
            }
        );
        scopes.forget_ended(&ended);
        assert_eq!(
            scopes.epoch_conversations(&ScopeKey::from_stamp(&stamp)),
            BTreeSet::from(["new-chat".into()])
        );
    }

    #[test]
    fn retained_consent_and_closed_routes_share_one_watch_without_inventing_a_conversation() {
        let scopes = ScopeRevocation::default();
        let key = ScopeKey::from_stamp(&crate::computer_grants::tests::stamp("scope"));
        assert!(scopes.note_retained(&key));
        assert!(!scopes.note_retained(&key));
        assert!(scopes.conversations(&key).is_empty());
        assert!(!scopes.note_closed(&key, "real-conversation"));
        assert_eq!(
            scopes.finish(&key),
            BTreeSet::from(["real-conversation".into()])
        );
        assert!(scopes.note_closed(&key, "another-conversation"));
        assert!(!scopes.note_retained(&key));
        assert_eq!(
            scopes.finish(&key),
            BTreeSet::from(["another-conversation".into()])
        );
    }

    fn reserved(module_id: &str) -> Principal {
        Principal::Reserved {
            module_id: module_id.into(),
        }
    }

    fn capture_key(owner: &str, scope_ref: &str, scope_epoch: u64) -> ScopeKey {
        ScopeKey {
            owner: reserved(owner),
            scope_ref: scope_ref.into(),
            scope_epoch,
        }
    }

    fn live_with(scope_epoch: u64, scope: Option<ScopeStamp>) -> Option<ControlAnswer> {
        Some(ControlAnswer::Response(serde_json::json!({
            "op":"scope.describe", "status":"live", "scope_epoch":scope_epoch,
            "daemon_incarnation":"test", "owner_synced":true, "owner_configured":true,
            "scope":scope,
        })))
    }

    #[test]
    fn a_capture_is_confirmed_only_by_its_exact_unexpired_live_stamp() {
        use subc_protocol::scope::ScopeKind;
        let stamp = |owner: &str, scope_ref: &str, epoch: u64, expires: Option<u64>| {
            let mut stamp = ScopeStamp::new(reserved(owner), scope_ref, epoch, ScopeKind::Head);
            stamp.expires_at_ms = expires;
            stamp
        };
        let now = 1_000;
        let key = capture_key("prefrontal", "head", 7);
        let ended = Some(ControlAnswer::Response(serde_json::json!({
            "op":"scope.describe", "status":"ended", "scope_epoch":7,
            "daemon_incarnation":"test", "owner_synced":true, "owner_configured":true,
        })));
        let cases = [
            (
                live_with(7, Some(stamp("prefrontal", "head", 7, None))),
                true,
            ),
            (
                live_with(7, Some(stamp("prefrontal", "head", 7, Some(now + 1)))),
                true,
            ),
            // Expired by the stamp's own deadline, though still read as live.
            (
                live_with(7, Some(stamp("prefrontal", "head", 7, Some(now)))),
                false,
            ),
            (
                live_with(7, Some(stamp("prefrontal", "head", 7, Some(now - 1)))),
                false,
            ),
            (live_with(7, None), false),
            (
                live_with(7, Some(stamp("prefrontal-core", "head", 7, None))),
                false,
            ),
            (
                live_with(7, Some(stamp("prefrontal", "other", 7, None))),
                false,
            ),
            (
                live_with(7, Some(stamp("prefrontal", "head", 8, None))),
                false,
            ),
            (
                live_with(8, Some(stamp("prefrontal", "head", 7, None))),
                false,
            ),
            (ended, false),
            (
                Some(ControlAnswer::Error(serde_json::json!({"code":"x"}))),
                false,
            ),
            (None, false),
        ];
        for (answer, confirmed) in cases {
            assert_eq!(
                confirms_live_capture(answer.clone(), &key, now),
                confirmed,
                "{answer:?}"
            );
        }
        // A capture stamped with the retired spelling is confirmed only by a
        // stamp spelled the same way.
        assert!(confirms_live_capture(
            live_with(7, Some(stamp("prefrontal-core", "head", 7, None))),
            &capture_key("prefrontal-core", "head", 7),
            now
        ));
    }

    #[test]
    fn the_capture_fence_reads_owners_as_spelled() {
        use subc_protocol::scope::ScopeKind;
        let scopes = ScopeRevocation::default();
        let current = capture_key("prefrontal", "head", 1);
        let legacy = capture_key("prefrontal-core", "head", 1);
        scopes.note_capture_epoch(&ScopeStamp::new(
            reserved("prefrontal"),
            "head",
            2,
            ScopeKind::Head,
        ));
        assert!(scopes
            .with_current_capture_epochs([&current], || ())
            .is_none());
        assert!(scopes
            .with_current_capture_epochs([&legacy], || ())
            .is_some());
        scopes.record_capture_end(&legacy);
        assert!(scopes
            .with_current_capture_epochs([&legacy], || ())
            .is_none());
        // A watcher asked under the current spelling, so its end is recorded
        // for that owner only.
        scopes.record_watched_end(&capture_key("prefrontal-core", "next", 3), None);
        assert!(scopes
            .with_current_capture_epochs([&capture_key("prefrontal", "next", 3)], || ())
            .is_none());
        assert!(scopes
            .with_current_capture_epochs([&capture_key("prefrontal-core", "next", 3)], || ())
            .is_some());
    }

    #[tokio::test]
    async fn a_capture_is_described_under_its_owner_as_spelled() {
        use subc_protocol::scope::ScopeKind;
        let scopes = ScopeRevocation::default();
        let (writer, mut sent) = mpsc::channel::<Frame>(4);
        assert!(scopes.control.connect(&writer));
        let key = capture_key("prefrontal-core", "head", 7);
        let respond = async {
            let frame = sent.recv().await.unwrap();
            let body: Value = serde_json::from_slice(&frame.body).unwrap();
            assert_eq!(body["owner"]["module_id"], "prefrontal-core");
            let Some(ControlAnswer::Response(answer)) = live_with(
                7,
                Some(ScopeStamp::new(
                    reserved("prefrontal"),
                    "head",
                    7,
                    ScopeKind::Head,
                )),
            ) else {
                unreachable!()
            };
            assert!(scopes
                .control
                .deliver(frame.header.corr, ControlAnswer::Response(answer)));
        };
        let (live, ()) = tokio::join!(scopes.describe_live_capture(&key, None), respond);
        assert!(
            !live,
            "the current owner's live row confirmed a legacy capture"
        );
    }

    fn answer(
        status: ScopeStatus,
        scope_epoch: Option<u64>,
        owner_synced: bool,
        owner_configured: bool,
    ) -> DescribeAnswer {
        DescribeAnswer {
            status,
            scope_epoch,
            owner_synced,
            owner_configured,
        }
    }

    #[tokio::test]
    async fn a_retained_scope_is_described_once_under_the_current_owner() {
        for stored in ["prefrontal-core", "prefrontal"] {
            let scopes = ScopeRevocation::default();
            let key = ScopeKey {
                owner: Principal::Reserved {
                    module_id: stored.into(),
                },
                scope_ref: "head".into(),
                scope_epoch: 7,
            };
            let (writer, mut sent) = mpsc::channel::<Frame>(4);
            let respond = async {
                let frame = sent.recv().await.unwrap();
                let body: Value = serde_json::from_slice(&frame.body).unwrap();
                assert_eq!(body["ref"], "head");
                assert_eq!(body["owner"]["module_id"], "prefrontal");
                assert!(scopes.control.deliver(
                    frame.header.corr,
                    ControlAnswer::Response(serde_json::json!({
                        "op":"scope.describe", "status":"ended", "scope_epoch":7,
                        "daemon_incarnation":"test", "owner_synced":true, "owner_configured":true,
                    }))
                ));
            };
            let (result, ()) = tokio::join!(scopes.describe(&writer, &key), respond);
            assert_eq!(classify(result.as_ref(), 7), ScopeVerdict::Ended);
            assert!(sent.try_recv().is_err());
        }
    }

    #[test]
    fn only_the_daemons_definitive_answers_end_a_scope() {
        use ScopeStatus::{Ended, Live, NotLive};
        const END: ScopeVerdict = ScopeVerdict::Ended;
        const HOLD: ScopeVerdict = ScopeVerdict::Unresolved;
        let cases = [
            (Some(answer(Ended, Some(3), true, true)), END),
            (Some(answer(Ended, Some(4), true, true)), END),
            (Some(answer(Ended, Some(2), true, true)), HOLD),
            (Some(answer(Ended, None, true, true)), HOLD),
            (Some(answer(Live, Some(4), true, true)), END),
            (Some(answer(Live, Some(3), true, true)), HOLD),
            (Some(answer(Live, Some(2), true, true)), HOLD),
            (Some(answer(NotLive, None, true, true)), END),
            (Some(answer(NotLive, None, false, false)), END),
            // A configured owner that has not synced since a daemon restart.
            (Some(answer(NotLive, None, false, true)), HOLD),
            (None, HOLD),
        ];
        for (answer, expected) in cases {
            assert_eq!(classify(answer.as_ref(), 3), expected, "{answer:?}");
        }
    }

    #[test]
    fn an_error_or_a_foreign_body_reads_as_no_answer() {
        assert_eq!(
            DescribeAnswer::from_control(Some(ControlAnswer::Error(
                serde_json::json!({"code": "unknown_control_op", "message": "no"})
            ))),
            None
        );
        assert_eq!(
            DescribeAnswer::from_control(Some(ControlAnswer::Response(
                serde_json::json!({"op": "catalog.update"})
            ))),
            None
        );
        assert_eq!(DescribeAnswer::from_control(None), None);
    }

    #[tokio::test]
    async fn an_answer_is_matched_to_its_question_by_correlation_and_a_late_one_is_dropped() {
        let requests = std::sync::Arc::new(ControlRequests::default());
        let (writer, mut sent) = mpsc::channel(4);
        let asking = {
            let requests = std::sync::Arc::clone(&requests);
            tokio::spawn(async move {
                requests
                    .request(
                        &writer,
                        &ModuleControlRequestFromModule::ScopeDescribe {
                            owner: Principal::Reserved {
                                module_id: "prefrontal".into(),
                            },
                            scope_ref: "s-1".into(),
                        },
                        Duration::from_secs(5),
                    )
                    .await
            })
        };
        let question = sent.recv().await.unwrap();
        assert_eq!(question.header.ty, FrameType::Request);
        assert_eq!(question.header.channel, 0);
        let body: Value = serde_json::from_slice(&question.body).unwrap();
        assert_eq!(body["op"], "scope.describe");
        assert_eq!(body["ref"], "s-1");
        assert!(!requests.deliver(
            question.header.corr + 1,
            ControlAnswer::Response(Value::Null)
        ));
        assert!(requests.deliver(
            question.header.corr,
            ControlAnswer::Response(serde_json::json!({"op":"scope.describe", "answered": true}))
        ));
        assert_eq!(
            asking.await.unwrap(),
            Some(ControlAnswer::Response(
                serde_json::json!({"op":"scope.describe", "answered": true})
            ))
        );
        assert!(!requests.deliver(question.header.corr, ControlAnswer::Response(Value::Null)));
        assert_eq!(requests.outstanding(), 0);
    }

    #[tokio::test]
    async fn an_unanswered_question_ends_at_its_deadline_and_is_forgotten() {
        let requests = ControlRequests::default();
        let (writer, _sent) = mpsc::channel(4);
        let answer = requests
            .request(
                &writer,
                &ModuleControlRequestFromModule::LiveRoots {},
                Duration::from_millis(20),
            )
            .await;
        assert_eq!(answer, None);
        assert_eq!(requests.outstanding(), 0);
    }
}
