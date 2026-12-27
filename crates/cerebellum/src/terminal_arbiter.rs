//! Single terminal ownership and bounded cleanup for route requests.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use subc_protocol::{Frame, FrameType};
use tokio::sync::mpsc;

use crate::egress::{request_id, terminal_frame};
use crate::{
    budgets, call_context, control_flags, flat_tools, send, settle_call_record, wall_clock_ms,
    ModuleError, PendingSettlement, Planes, RequestCancellationGuard,
};

mod computer_stop;
use computer_stop::{computer_stop_capability, finish_computer_stop_reply, pre_dispatch_stop_body};
#[cfg(test)]
mod computer_stop_tests;

#[cfg(test)]
pub(crate) use cerebellum_computer::fronting_clock::now as fronting_now;

#[cfg(not(test))]
pub(crate) fn fronting_now() -> std::time::Instant {
    std::time::Instant::now()
}

struct UnsettledReleases {
    /// Wall-clock milliseconds when each release began holding the lock
    /// past the reply.
    active_since_ms: Vec<u64>,
    total: u64,
}

static UNSETTLED_RELEASE_LOCKS: Mutex<UnsettledReleases> = Mutex::new(UnsettledReleases {
    active_since_ms: Vec::new(),
    total: 0,
});
static RESTORE_FORGONE: AtomicU64 = AtomicU64::new(0);

/// Active locks, wall-clock milliseconds since the oldest began waiting
/// past the reply, and the total number of replies sent before release.
pub(crate) fn unsettled_release_fronting_locks() -> (usize, Option<u64>, u64) {
    let held = UNSETTLED_RELEASE_LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (
        held.active_since_ms.len(),
        held.active_since_ms.iter().min().copied(),
        held.total,
    )
}

fn unsettled_release_lock_ended(since_ms: u64) {
    let mut held = UNSETTLED_RELEASE_LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(index) = held.active_since_ms.iter().position(|at| *at == since_ms) {
        held.active_since_ms.swap_remove(index);
    }
}

/// Counts restore obligations closed as forgone and late watches that could not start or unwound.
pub(crate) fn restore_forgone() -> u64 {
    RESTORE_FORGONE.load(Ordering::Relaxed)
}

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MutationDenied {
    OrdinaryGrant,
    Invocation,
    Desk,
    Stopped,
}

/// A checked attempt belongs to one arbiter and may take the mark only once.
/// The caller can discard it if a blocking check outlasts its cleanup cutoff.
#[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
pub(crate) struct CheckedMutation(Arc<TerminalArbiter>, Result<(), MutationDenied>);

#[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
impl CheckedMutation {
    pub(crate) fn begin_mutation_checked(
        self,
        cutoff: tokio::time::Instant,
    ) -> Result<(), MutationDenied> {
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

    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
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

#[derive(Clone, Copy)]
pub enum CallStep {
    Admission,
    Queue,
    Consent,
    Preflight,
    Dispatch,
    Release,
}

impl CallStep {
    fn name(self) -> &'static str {
        match self {
            Self::Admission => "admission",
            Self::Queue => "queue",
            Self::Consent => "consent",
            Self::Preflight => "preflight",
            Self::Dispatch => "dispatch",
            Self::Release => "release",
        }
    }
}

#[derive(Clone, Copy)]
pub enum TerminalCause {
    Deadline,
    Cancelled,
    RouteClosed,
    Draining,
}

impl TerminalCause {
    fn name(self) -> &'static str {
        match self {
            Self::Deadline => "action_deadline_exceeded",
            Self::Cancelled => "cancelled",
            Self::RouteClosed => "route_closed",
            Self::Draining => "module_draining",
        }
    }
}

#[derive(Clone, Copy)]
pub enum HeldState {
    NoneHeld,
    Released,
    Unknown,
}

impl HeldState {
    fn name(self) -> &'static str {
        match self {
            Self::NoneHeld => "none_held",
            Self::Released => "released",
            Self::Unknown => "unknown",
        }
    }
}

type ReleaseJob = std::pin::Pin<Box<dyn std::future::Future<Output = HeldState> + Send>>;

/// What a call's restore obligation needs from the platform to put the
/// previous application back: the frontmost read, the front request and a
/// clock to wait on, plus the session observer's hardware input timestamps
/// for the restore decision. It is built when the obligation is registered,
/// and is `Send`, so terminal cleanup can run it on a blocking thread when
/// the worker that fronted is stuck or gone.
///
/// Its clock must be the one the worker reads the front instant from, since
/// the decision compares the two.
pub trait RestoreHost: Send {
    #[cfg(target_os = "linux")]
    fn restore_x11(
        &mut self,
        _confirmed: bool,
        _permit: &mut dyn FnMut() -> bool,
    ) -> Option<cerebellum_computer::platform::linux::input::bracket::X11RestoreDecision> {
        None
    }

    #[cfg(target_os = "linux")]
    fn watch_late_x11(
        &mut self,
        _bound: Duration,
        _stopped: &dyn Fn() -> bool,
    ) -> Option<cerebellum_computer::platform::linux::input::bracket::LateRestore> {
        None
    }

    /// Milliseconds on the host's clock.
    fn now_ms(&mut self) -> u64;
    /// Wait before checking the front again.
    fn pause_ms(&mut self, milliseconds: u64);
    /// The frontmost application's pid, or `None` when it cannot be read.
    fn frontmost_pid(&mut self) -> Option<u32>;
    /// Ask the application `pid` runs to become frontmost. `false` when the
    /// request itself was refused.
    fn request_front(&mut self, pid: u32) -> bool;
    fn request_front_while(
        &mut self,
        pid: u32,
        check: &mut dyn crate::computer::platform::RestoreWriteCheck,
    ) -> bool {
        check.permit() && self.request_front(pid)
    }
    /// A second way to ask for `pid`, the application a restore puts back,
    /// to come to the front, for when [`Self::request_front`] has not taken
    /// effect. `false` when the host has none or the request was refused.
    fn request_front_fallback(&mut self, _pid: u32) -> bool {
        false
    }
    fn request_front_fallback_while(
        &mut self,
        pid: u32,
        check: &mut dyn crate::computer::platform::RestoreWriteCheck,
    ) -> bool {
        check.permit() && self.request_front_fallback(pid)
    }
    /// The process-wide session observer's hardware input timestamps, on
    /// this host's clock. `None` when unavailable, which the decision reads
    /// as no input seen.
    fn hardware_input_snapshot(
        &mut self,
    ) -> Option<crate::computer::dispatch::HardwareInputSnapshot>;
}

/// The process-wide fronting lock, as a held guard. Dropping it releases the
/// lock, which happens exactly once: when the restore decision completes, or
/// when the obligation is refused at registration.
pub type FrontingLockGuard = Box<dyn Send + 'static>;

/// The `fronting.mode` a reply reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontingMode {
    Foreground,
    Background,
}

impl FrontingMode {
    fn name(self) -> &'static str {
        match self {
            Self::Foreground => "foreground",
            Self::Background => "background",
        }
    }
}

/// The `fronting.purpose` of a temporary front, which is the only kind of
/// front that owes a restore.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontingPurpose {
    /// An action that only works with its application in front.
    NeedsFront,
    /// A `bring_to_front` image read.
    BringToFront,
}

impl FrontingPurpose {
    fn name(self) -> &'static str {
        match self {
            Self::NeedsFront => "needs_front",
            Self::BringToFront => "bring_to_front",
        }
    }
}

/// A promise to put the previous application back after a temporary front,
/// handed to the call's [`TerminalArbiter`] before the first front request so
/// that terminal cleanup can keep it if the worker does not.
pub struct RestoreObligation {
    /// The application that was frontmost before, read with the fronting
    /// lock held.
    pub previous_pid: u32,
    /// The application about to be fronted.
    pub target_pid: u32,
    /// The target's display name, used in a failed restore's remedy when
    /// the target is the application left in front.
    pub target_name: String,
    pub mode: FrontingMode,
    pub purpose: FrontingPurpose,
    /// Held until the restore decision completes.
    pub lock: FrontingLockGuard,
    pub host: Box<dyn RestoreHost>,
    /// The bracket's gate, which holds the front attempt and the front's
    /// bound. `None` for a front with no bracket gate: the cell then keeps
    /// its own, with no bound.
    pub gate: Option<Arc<crate::computer::dispatch::CutoffGate>>,
}

/// Registration was refused because the call's terminal reply is already
/// chosen. The obligation was dropped, which released its fronting lock;
/// the worker must not front.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestoreRegistrationRefused;

impl RestoreRegistrationRefused {
    /// The fronting stop the worker reports, which replies `cancelled`.
    pub fn stop(self) -> crate::computer::dispatch::FrontingStop {
        crate::computer::dispatch::FrontingStop::TerminalAlreadyChosen
    }
}

/// The result of a restore obligation's one restore decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestoreDecided {
    pub restore: crate::computer::dispatch::RestoreStatus,
    /// Hardware input arrived after the front.
    pub person_input_during_fronting: bool,
    pub input_coverage_unavailable: bool,
    /// How long the restore took, timed by the side that ran the decision,
    /// not by a side that only awaited it; `None` when no restore was timed.
    pub restore_ms: Option<u64>,
    /// A front request was made. `false` when cleanup took the obligation
    /// before the worker fronted, so the worker never did.
    pub front_requested: bool,
}

/// How long, in real milliseconds, terminal cleanup waits for the decision
/// of a worker that ended without a reply before abandoning it unrestored.
/// The owner's sequence is itself bounded by the front wait and the restore
/// wait; this only keeps a missing decision from holding the fronting lock
/// forever.
const OWNER_GONE_AFTER_MS: u64 =
    2 * (crate::computer::dispatch::FRONT_WAIT_MS + crate::computer::dispatch::RESTORE_WAIT_MS);

/// A registered restore obligation, shared by the worker whose bracket
/// fronts and the call's terminal cleanup. The worker's bracket thread is its
/// one owner: it makes the one restore decision ([`RestoreCell::decide`])
/// once its front is over and any held input released. Terminal cleanup
/// does not make that decision: it stops a front not yet requested, or waits,
/// bounded, for the owner ([`RestoreCell::await_owner`]). The late handoff
/// owns any subsequent focus work. The front attempt and its bound live in the
/// obligation's [`crate::computer::dispatch::CutoffGate`]. The fronting lock
/// is released when the decision completes, unless a picture read or the
/// late watch still needs it.
pub struct RestoreCell {
    previous_pid: u32,
    target_pid: u32,
    target_name: String,
    mode: FrontingMode,
    purpose: FrontingPurpose,
    inner: std::sync::Mutex<RestoreCellInner>,
    changed: std::sync::Condvar,
    /// The front attempt and the front's bound; shared with the bracket
    /// when the front runs in one.
    gate: Arc<crate::computer::dispatch::CutoffGate>,
    pending_watch: late_fronting::PendingRegistration,
    #[cfg(all(feature = "desk-probe", target_os = "macos"))]
    probe_timing: probe_timing::ProbeTiming,
}

struct RestoreCellInner {
    /// The first restore request missed its deadline, so the late watch is
    /// owed the obligation.
    handoff_owed: bool,
    /// The late watch took the host and fronting lock, even if it has since finished.
    watch_holds: bool,
    late_start: Option<Box<dyn FnOnce() + Send>>,
    /// The restore host, which carries the previous application's identity
    /// as it was bound before the front. It moves, never copied, from the
    /// owner's decision to the late watch.
    host: Option<Box<dyn RestoreHost>>,
    lock: Option<FrontingLockGuard>,
    /// The owner took the host and can still write focus. Abandonment must
    /// not release the fronting lock until that decision finishes. The
    /// marker records when it began for module health.
    deciding: Option<DecidingRestore>,
    decided: Option<RestoreDecided>,
    front_confirmed: bool,
    pending_since: Option<u64>,
    /// The decision already put back the landing that `pending_since` is
    /// watched for, so the late watch starts with the previous application
    /// restored and only a further landing needs it.
    pending_restored: bool,
    #[cfg(target_os = "linux")]
    x11_remedy: Option<String>,
    #[cfg(target_os = "linux")]
    x11_return_sent: bool,
    #[cfg(target_os = "linux")]
    x11_late_pending: bool,
    /// Picture reads still running while the target may be in front. The
    /// fronting lock is kept until the last one returns, even when the
    /// decision completed first, so no other front starts under a capture.
    reads_in_flight: usize,
    /// The call's reply went out while the owner still waited for a key
    /// release to settle (see [`RestoreCell::reply_sent_before_release`]):
    /// the wall-clock milliseconds since which the fronting lock has been
    /// held for it. Cleared by the owner's decision.
    release_wait: Option<u64>,
}

impl RestoreCell {
    fn new(
        obligation: RestoreObligation,
        domain: usize,
        namespace: usize,
        request: crate::egress::RequestId,
    ) -> Self {
        Self {
            previous_pid: obligation.previous_pid,
            target_pid: obligation.target_pid,
            target_name: obligation.target_name,
            mode: obligation.mode,
            purpose: obligation.purpose,
            inner: std::sync::Mutex::new(RestoreCellInner {
                handoff_owed: false,
                watch_holds: false,
                late_start: None,
                host: Some(obligation.host),
                lock: Some(obligation.lock),
                deciding: None,
                decided: None,
                front_confirmed: false,
                pending_since: None,
                pending_restored: false,
                #[cfg(target_os = "linux")]
                x11_remedy: None,
                #[cfg(target_os = "linux")]
                x11_return_sent: false,
                #[cfg(target_os = "linux")]
                x11_late_pending: false,
                reads_in_flight: 0,
                release_wait: None,
            }),
            changed: std::sync::Condvar::new(),
            gate: obligation
                .gate
                .unwrap_or_else(|| Arc::new(crate::computer::dispatch::CutoffGate::new())),
            pending_watch: late_fronting::register_pending(
                domain,
                obligation.target_pid,
                obligation.previous_pid,
                namespace,
                request,
            ),
            #[cfg(all(feature = "desk-probe", target_os = "macos"))]
            probe_timing: probe_timing::ProbeTiming::new(obligation.target_pid),
        }
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, RestoreCellInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn target_pid(&self) -> u32 {
        self.target_pid
    }

    /// The worker is about to request the front at `front_instant_ms`, on
    /// the restore host's clock. `false` when cleanup already stopped the
    /// front or its bound left no time: the worker must not front.
    pub fn begin_front_attempt(&self, front_instant_ms: u64) -> bool {
        let began = self.gate.begin_front_attempt(front_instant_ms);
        #[cfg(all(feature = "desk-probe", target_os = "macos"))]
        if began {
            self.probe_timing.begin();
        }
        began
    }

    /// The front request and its wait returned.
    pub fn front_attempt_returned(&self) {
        self.gate.front_attempt_returned();
    }

    pub fn front_confirmed(&self) {
        let mut inner = self.inner();
        inner.front_confirmed = true;
        #[cfg(all(feature = "desk-probe", target_os = "macos"))]
        self.probe_timing.confirmed_front();
        drop(inner);
    }

    pub fn was_front_confirmed(&self) -> bool {
        self.inner().front_confirmed
    }

    /// The decision, once it has completed.
    pub fn decided(&self) -> Option<RestoreDecided> {
        self.inner().decided
    }

    /// Whether this obligation was registered for a target that was already
    /// frontmost: nothing was switched, so nothing is owed back.
    pub(crate) fn switched_nothing(&self) -> bool {
        self.previous_pid == self.target_pid
    }

    /// Proof for optional picture text. If cleanup is using the cell, skip
    /// the supplement rather than wait for a decision or a lock.
    ///
    /// The decision must show that nobody else's application is still held
    /// behind the target: either the previous application was put back, or
    /// the target was already frontmost, so no switch happened and nothing
    /// needed restoring. A `NotNeeded` decision after a real switch (for
    /// example, cleanup taking the obligation before the front) does not
    /// qualify.
    #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
    pub(crate) fn picture_restore_is_quiescent(&self) -> bool {
        use cerebellum_computer::dispatch::RestoreStatus;
        self.quiescent_after(|restore| match restore {
            RestoreStatus::Restored => true,
            RestoreStatus::NotNeeded => self.switched_nothing(),
            RestoreStatus::Failed { .. } | RestoreStatus::SkippedPerson { .. } => false,
        })
    }

    /// Whether the previous application was put back without the person's
    /// input and nothing of this obligation is still to come: no late watch
    /// or restore, no picture read, and the fronting lock released. Only then
    /// may the same call bring the application forward again.
    pub(crate) fn restored_with_nothing_pending(&self) -> bool {
        self.quiescent_after(|restore| {
            restore == cerebellum_computer::dispatch::RestoreStatus::Restored
        })
    }

    fn quiescent_after(
        &self,
        settled: impl Fn(cerebellum_computer::dispatch::RestoreStatus) -> bool,
    ) -> bool {
        self.inner.try_lock().is_ok_and(|inner| {
            inner.decided.is_some_and(|decision| {
                settled(decision.restore) && !decision.person_input_during_fronting
            }) && inner.deciding.is_none()
                && inner.pending_since.is_none()
                && !inner.handoff_owed
                && !inner.watch_holds
                && inner.late_start.is_none()
                && inner.lock.is_none()
                && inner.reads_in_flight == 0
        })
    }

    #[cfg(test)]
    pub(crate) fn with_each_picture_restore_blocker(&self, mut check: impl FnMut(&'static str)) {
        assert!(self.picture_restore_is_quiescent());
        macro_rules! while_set {
            ($field:ident, $blocked:expr, $before:expr) => {{
                self.inner().$field = $blocked;
                check(stringify!($field));
                self.inner().$field = $before;
            }};
        }
        let decision = self.decided();
        while_set!(decided, None, decision);
        while_set!(deciding, Some(DecidingRestore::begin()), None);
        while_set!(pending_since, Some(1), None);
        while_set!(handoff_owed, true, false);
        while_set!(watch_holds, true, false);
        while_set!(
            late_start,
            Some(Box::new(|| panic!("started a deferred restore"))),
            None
        );
        while_set!(lock, Some(Box::new(())), None);
        while_set!(reads_in_flight, 1, 0);
        assert!(self.picture_restore_is_quiescent());
    }

    #[cfg(windows)]
    pub(crate) fn settled_windows_restore(&self) -> bool {
        let inner = self.inner();
        inner.pending_since.is_none()
            && inner.reads_in_flight == 0
            && inner.decided.is_some_and(|result| {
                result.restore == cerebellum_computer::dispatch::RestoreStatus::Restored
            })
    }

    /// Whether the front is ending: nothing new may start. The restore
    /// reserve started, the owner began its restore, or the call's terminal
    /// cleanup stopped the front.
    pub fn cleanup_taken(&self) -> bool {
        self.gate.closed()
    }

    /// A picture read is starting while the target may be in front. The
    /// fronting lock is kept until the returned hold is dropped, whenever
    /// the decision completes, but for at most `lifetime`: a read still
    /// running then (a synchronous step that never returns) is counted out
    /// as a read whose capture timed out, the lock is released as for one,
    /// and module health reports it (`pictureReadsPastLifetime`). Whatever
    /// that read later acquires is refused by its fence, whose deadline has
    /// long passed.
    pub fn hold_lock_for_read(self: &Arc<Self>, lifetime: Duration) -> Option<ReadLockHold> {
        self.hold_read_with_watchdog(lifetime, |watch| {
            std::thread::Builder::new()
                .name("picture-read-lifetime".into())
                .spawn(crate::thread_entry::protect(watch))
                .is_ok()
        })
    }

    fn hold_read_with_watchdog(
        self: &Arc<Self>,
        lifetime: Duration,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> bool,
    ) -> Option<ReadLockHold> {
        {
            let mut inner = self.inner();
            if self.gate.closed() || inner.lock.is_none() {
                return None;
            }
            inner.reads_in_flight += 1;
        }
        let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (returned, wait) = std::sync::mpsc::channel::<()>();
        let cell = Arc::clone(self);
        let expiry_ended = Arc::clone(&ended);
        let expires_at = std::time::Instant::now() + lifetime;
        if !spawn(Box::new(move || {
            if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                wait.recv_timeout(expires_at.saturating_duration_since(std::time::Instant::now()))
            {
                // Counted as stalled before claiming the read, so a hold
                // dropped at this moment never takes the count below zero.
                STALLED_PICTURE_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if expiry_ended.swap(true, std::sync::atomic::Ordering::AcqRel) {
                    STALLED_PICTURE_READS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                } else {
                    STALLED_PICTURE_READS_TOTAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    cell.read_outlived_lifetime();
                }
            }
        })) {
            // Refuse before entering native capture if we cannot bound its hold.
            self.read_ended();
            return None;
        }
        Some(ReadLockHold {
            cell: Arc::clone(self),
            ended,
            _returned: returned,
        })
    }

    /// One picture read no longer holds the fronting lock: release it when
    /// none does, the decision has completed, and nothing else keeps it.
    fn read_ended(&self) {
        self.read_released(false);
    }

    /// A picture read outlived its lifetime. Its owner is inside a native
    /// call it cannot leave, so the fronting lock is released without
    /// waiting for the owner's decision: other fronts must not wait on a
    /// stalled capture for ever. The owner still decides once it returns.
    fn read_outlived_lifetime(&self) {
        self.read_released(true);
    }

    fn read_released(&self, outlived: bool) {
        let mut inner = self.inner();
        inner.reads_in_flight = inner.reads_in_flight.saturating_sub(1);
        let lock = if inner.reads_in_flight == 0
            && (outlived || inner.decided.is_some())
            && inner.pending_since.is_none()
        {
            inner.lock.take()
        } else {
            None
        };
        let late_start = if inner.reads_in_flight == 0 && inner.decided.is_some() {
            inner.late_start.take()
        } else {
            None
        };
        drop(inner);
        drop(lock);
        if let Some(start) = late_start {
            start();
        }
    }

    /// Whether a late watch is owed for an activation this cell did not see
    /// through.
    #[cfg(test)]
    pub(crate) fn late_watch_pending(&self) -> bool {
        self.inner().pending_since.is_some()
    }

    /// Make the one restore decision. Only the owner calls this, on the
    /// bracket's thread, once its front is over and any input it pressed has
    /// been released. Blocking: it reads the front, may request the previous
    /// application and waits for it. A second call returns the first
    /// decision.
    ///
    /// An app-use front keeps its bound here: an unconfirmed activation is
    /// watched for only until the restore reserve starts. The deadline is
    /// checked before reading focus and at the first restore write. A refused
    /// request is reported failed and leaves the obligation to the late watch,
    /// with the host that carries the previous application's identity as it was
    /// bound before the front.
    pub fn decide(&self) -> RestoreDecided {
        self.decide_entered(fronting_now())
    }

    pub(crate) fn decide_entered(&self, entered: std::time::Instant) -> RestoreDecided {
        // A key still down at the deadline is the named exception: the
        // restore follows its confirmed release without a deadline.
        self.decide_bounded(!self.gate.held_past_deadline(), entered)
    }

    /// [`Self::decide`]; `timed` false runs it with no write deadline, for
    /// the restore that follows a release confirmed only after the deadline.
    fn decide_bounded(&self, timed: bool, entered: std::time::Instant) -> RestoreDecided {
        use crate::computer::dispatch::FrontAttemptState;
        if let Some(decided) = self.decided() {
            return decided;
        }
        self.gate.end_front();
        let front_instant_ms = match self.gate.attempt_state() {
            FrontAttemptState::NotStarted => {
                return self.complete(self.inner(), Self::not_needed());
            }
            FrontAttemptState::Dispatching { front_instant_ms }
            | FrontAttemptState::Dispatched { front_instant_ms } => front_instant_ms,
        };
        let (_claim, confirmed, mut host) = match self.take_host_to_decide() {
            Ok(claim) => claim,
            Err(decided) => return decided,
        };
        let started = fronting_now();
        let deadline = self.gate.deadline();
        let native_overrun = self.gate.native_overrun();
        #[cfg(target_os = "linux")]
        if let Some(outcome) = host.restore_x11(confirmed, &mut || {
            deadline.is_none_or(|end| fronting_now() < end)
        }) {
            return self.complete_x11(outcome, Some(host));
        }
        if !timed && deadline.is_some() {
            restore_preparation::record_held_release(native_overrun.is_some());
        }
        let write_deadline = deadline.filter(|_| timed).map(|deadline| {
            restore_preparation::WriteDeadline::new(
                deadline,
                self.gate.restore_reserve_start(),
                started,
                native_overrun,
            )
            .with_tail_from(entered)
        });
        let mut adapter = RestoreDecisionHost {
            host: host.as_mut(),
            _target: self.target_pid,
            write_deadline,
            late_permit: None,
            #[cfg(all(feature = "desk-probe", target_os = "macos"))]
            probe_timing: &self.probe_timing,
        };
        let outcome = crate::computer::dispatch::restore_after_front_attempt(
            &mut adapter,
            self.previous_pid,
            self.target_pid,
            front_instant_ms,
            crate::computer::dispatch::RESTORE_WAIT_MS,
            confirmed,
        );
        // The owner's own restores train the reserve, a refused request too:
        // each sample runs to the native write it reached.
        let expired = adapter.write_deadline.as_ref().is_some_and(|guard| {
            guard.record_sample();
            guard.expired
        });
        self.finish_decision(outcome, expired, confirmed, front_instant_ms, host)
    }

    /// The owner's decision for a bracket that deferred its restore because
    /// a key may have been held, once settling that release ended at
    /// `settled_at`, `confirmed` when every key is known to be up.
    ///
    /// An unconfirmed release restores nothing: the previous application
    /// would receive the held key. A release confirmed before the deadline is
    /// followed at once by the restore under that deadline. One confirmed
    /// only after it is the named exception to the bound: the restore follows
    /// it without a deadline. When the call's reply already went out before
    /// it settled, that restore is one attempt that puts the previous
    /// application back only while the target is in front and nothing since
    /// the front shows the person using it.
    pub(crate) fn decide_after_release(
        &self,
        confirmed: bool,
        settled_at: std::time::Instant,
        entered: std::time::Instant,
    ) -> RestoreDecided {
        if let Some(decided) = self.decided() {
            return decided;
        }
        if !confirmed {
            return self.forgo();
        }
        self.gate.all_released();
        if self
            .gate
            .deadline()
            .is_none_or(|deadline| settled_at < deadline)
        {
            return self.decide_bounded(true, entered);
        }
        if self.inner().release_wait.is_some() {
            return self.restore_after_late_release();
        }
        self.decide_bounded(false, entered)
    }

    /// Terminal cleanup's part in the obligation; it never restores. A front
    /// not yet requested is stopped, and the decision is that nothing needs
    /// restoring. Otherwise nothing new may start, and this waits until
    /// `give_up` at most for the owner's decision: `None` when the owner has
    /// not decided by then. Blocking.
    pub fn await_owner(&self, give_up: std::time::Instant) -> Option<RestoreDecided> {
        if self.gate.stop_front() {
            return Some(self.complete(self.inner(), Self::not_needed()));
        }
        let (inner, _) = self
            .changed
            .wait_timeout_while(
                self.inner(),
                give_up.saturating_duration_since(std::time::Instant::now()),
                |inner| inner.decided.is_none(),
            )
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.decided
    }

    /// The call's reply goes out while the owner still waits for a key
    /// release to settle. The reply reports the restore failed; the owner
    /// keeps the host and the fronting lock, and decides once the release
    /// settles. Until then module health counts the lock as held for an
    /// unsettled release, with no time bound.
    pub(crate) fn reply_sent_before_release(&self) {
        let mut inner = self.inner();
        if inner.decided.is_some() || inner.release_wait.is_some() {
            return;
        }
        let since_ms = wall_clock_ms();
        let mut held = UNSETTLED_RELEASE_LOCKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        held.active_since_ms.push(since_ms);
        held.total = held.total.saturating_add(1);
        inner.release_wait = Some(since_ms);
    }

    /// Retire a front after its worker sends no reply, unless the owner is
    /// already deciding. Nothing is restored on abandonment, the fronting
    /// lock is released, and a front that may have happened is reported failed.
    pub(crate) fn abandon_undecided(&self) {
        let inner = self.inner();
        if inner.decided.is_none() && inner.deciding.is_none() {
            self.forgo_locked(inner);
        }
    }

    fn take_host_to_decide(&self) -> Result<ClaimedRestore<'_>, RestoreDecided> {
        let mut inner = self.inner();
        if let Some(decided) = inner.decided {
            return Err(decided);
        }
        let Some(host) = inner.host.take() else {
            // Only the owner calls this. A retry during its unwind cannot
            // restore without the host and must settle the cell for waiters.
            return Err(self.forgo_locked(inner));
        };
        inner.deciding = Some(DecidingRestore::begin());
        Ok((ForgoClaimOnUnwind(self), inner.front_confirmed, host))
    }

    /// Record a decision the owner made: a first request refused at the
    /// deadline reads as failed, and an activation the action never confirmed,
    /// or a refused request, leaves the host to the late watch.
    fn finish_decision(
        &self,
        mut outcome: crate::computer::dispatch::RestoreOutcome,
        expired: bool,
        confirmed: bool,
        front_instant_ms: u64,
        host: Box<dyn RestoreHost>,
    ) -> RestoreDecided {
        if expired {
            outcome.restore = self.failed().restore;
            outcome.restore_ms = None;
        }
        // An activation the action never confirmed is always left to the
        // late watch, even one restored here: the same activation can land
        // again after this decision.
        if (expired || !confirmed)
            && !matches!(
                outcome.restore,
                crate::computer::dispatch::RestoreStatus::NotNeeded
            )
        {
            let mut inner = self.inner();
            inner.pending_since = Some(front_instant_ms);
            inner.handoff_owed |= expired;
            inner.pending_restored = matches!(
                outcome.restore,
                crate::computer::dispatch::RestoreStatus::Restored
            );
            inner.host = Some(host);
        }
        self.complete(
            self.inner(),
            RestoreDecided {
                restore: outcome.restore,
                person_input_during_fronting: outcome.person_input_during_fronting,
                input_coverage_unavailable: outcome.input_coverage_unavailable,
                restore_ms: outcome.restore_ms,
                front_requested: true,
            },
        )
    }

    /// A decision that found nothing fronted.
    fn not_needed() -> RestoreDecided {
        RestoreDecided {
            restore: crate::computer::dispatch::RestoreStatus::NotNeeded,
            person_input_during_fronting: false,
            input_coverage_unavailable: false,
            restore_ms: None,
            front_requested: false,
        }
    }

    /// A native refusal with the original window still foreground leaves
    /// nothing in flight for the owner or a late watcher to put back.
    pub(crate) fn front_attempt_denied(&self) -> RestoreDecided {
        self.gate.end_front();
        let mut inner = self.inner();
        inner.host.take();
        self.complete(inner, Self::not_needed())
    }

    /// The owner's decision without any restore, because a key or button may
    /// still be held and restoring would deliver it to the previous
    /// application. A front that may have happened is reported failed,
    /// naming the target left in front; one that never happened is
    /// `not_needed`.
    pub(crate) fn forgo(&self) -> RestoreDecided {
        self.forgo_locked(self.inner())
    }

    fn forgo_locked(
        &self,
        mut inner: std::sync::MutexGuard<'_, RestoreCellInner>,
    ) -> RestoreDecided {
        use crate::computer::dispatch::FrontAttemptState;
        if let Some(decided) = inner.decided {
            return decided;
        }
        self.gate.end_front();
        let decided = match self.gate.attempt_state() {
            FrontAttemptState::NotStarted => Self::not_needed(),
            FrontAttemptState::Dispatching { .. } | FrontAttemptState::Dispatched { .. } => {
                RESTORE_FORGONE.fetch_add(1, Ordering::Relaxed);
                self.failed()
            }
        };
        inner.host.take();
        self.complete(inner, decided)
    }

    /// The restore after a release that settled confirmed only after the
    /// call's reply: one attempt, only while the target is in front and
    /// nothing since the front says the person is using it, since the
    /// release may have settled long after the reply.
    fn restore_after_late_release(&self) -> RestoreDecided {
        use crate::computer::dispatch::FrontAttemptState;
        self.gate.end_front();
        let since = match self.gate.attempt_state() {
            FrontAttemptState::NotStarted => {
                return self.complete(self.inner(), Self::not_needed());
            }
            FrontAttemptState::Dispatching { front_instant_ms }
            | FrontAttemptState::Dispatched { front_instant_ms } => front_instant_ms,
        };
        let (_claim, _, mut host) = match self.take_host_to_decide() {
            Ok(claim) => claim,
            Err(decided) => return decided,
        };
        #[cfg(target_os = "linux")]
        if let Some(outcome) = host.restore_x11(false, &mut || false) {
            // A release settling after the reply never reopens the X11
            // restore write window.
            return self.complete_x11(outcome, None);
        }
        let restored = {
            let mut adapter = RestoreDecisionHost {
                host: host.as_mut(),
                _target: self.target_pid,
                write_deadline: None,
                late_permit: None,
                #[cfg(all(feature = "desk-probe", target_os = "macos"))]
                probe_timing: &self.probe_timing,
            };
            crate::computer::dispatch::watch_late_activation(
                &mut adapter,
                self.previous_pid,
                self.target_pid,
                since,
                u64::MAX,
                crate::computer::dispatch::LateWatch::FirstAttempt,
                &|| false,
            )
            .0
        };
        self.complete(
            self.inner(),
            RestoreDecided {
                restore: restored,
                ..self.failed()
            },
        )
    }

    #[cfg(target_os = "linux")]
    fn complete_x11(
        &self,
        decision: cerebellum_computer::platform::linux::input::bracket::X11RestoreDecision,
        mut host: Option<Box<dyn RestoreHost>>,
    ) -> RestoreDecided {
        let mut inner = self.inner();
        inner.x11_remedy = decision.remedy;
        inner.x11_return_sent = decision.return_sent;
        if decision.late && host.is_some() {
            // The X11 host keeps its own request instant for the watch bound.
            inner.pending_since = Some(0);
            inner.x11_late_pending = true;
            inner.host = host.take();
        }
        let outcome = decision.outcome;
        self.complete(
            inner,
            RestoreDecided {
                restore: outcome.restore,
                person_input_during_fronting: outcome.person_input_during_fronting,
                input_coverage_unavailable: outcome.input_coverage_unavailable,
                restore_ms: outcome.restore_ms,
                front_requested: true,
            },
        )
    }

    /// A restore reported failed with the target named as left in front.
    fn failed(&self) -> RestoreDecided {
        RestoreDecided {
            restore: crate::computer::dispatch::RestoreStatus::Failed {
                left_in_front: Some(self.target_pid),
            },
            person_input_during_fronting: false,
            input_coverage_unavailable: false,
            restore_ms: None,
            front_requested: true,
        }
    }

    /// Release the fronting lock unless a picture read or the late watch
    /// still needs it, then record the decision and wake any waiter, so a
    /// waiter that sees the decision never sees the lock still held. Only
    /// the first decision counts.
    fn complete(
        &self,
        mut inner: std::sync::MutexGuard<'_, RestoreCellInner>,
        decided: RestoreDecided,
    ) -> RestoreDecided {
        if let Some(first) = inner.decided {
            return first;
        }
        if let Some(since_ms) = inner.release_wait.take() {
            unsettled_release_lock_ended(since_ms);
        }
        let late_start = if inner.reads_in_flight == 0 {
            inner.late_start.take()
        } else {
            None
        };
        if inner.pending_since.is_none() && inner.reads_in_flight == 0 {
            // Dropping the guard only releases the lock; it calls nothing
            // that takes this cell's mutex.
            drop(inner.lock.take());
        }
        inner.deciding = None;
        inner.decided = Some(decided);
        drop(inner);
        self.changed.notify_all();
        if let Some(start) = late_start {
            start();
        }
        decided
    }

    /// Write the decision into a terminal reply body: `fronting.restore`, and
    /// for a failed restore the outcome `restore_failed`, which outranks every
    /// other outcome, with a remedy naming the application left in front.
    /// The body's `detail` and `effect_status` are kept.
    fn disclose(&self, body: &mut Value, decided: RestoreDecided) {
        use crate::computer::dispatch::RestoreStatus;
        let Some(object) = body.as_object_mut() else {
            return;
        };
        let fronting = object.entry("fronting").or_insert_with(|| {
            let mut fronting = json!({
                "mode": self.mode.name(),
                "fronted": self.was_front_confirmed(),
                "purpose": self.purpose.name(),
            });
            if !decided.front_requested {
                // Cleanup took the obligation before the front was
                // dispatched, which the stop table names `cancelled`.
                fronting["not_fronted_reason"] = json!("cancelled");
            }
            fronting
        });
        let Some(fronting) = fronting.as_object_mut() else {
            return;
        };
        let restore = match decided.restore {
            RestoreStatus::NotNeeded => "not_needed",
            RestoreStatus::Restored => "restored",
            RestoreStatus::SkippedPerson { .. } => "skipped_person",
            RestoreStatus::Failed { .. } => "failed",
        };
        fronting.insert("restore".into(), json!(restore));
        if decided.person_input_during_fronting {
            fronting.insert("person_input_during_fronting".into(), json!(true));
        }
        if let RestoreStatus::Failed { left_in_front } = decided.restore {
            object.insert("outcome".into(), json!("restore_failed"));
            let inner = self.inner();
            let late_cleanup = inner.handoff_owed
                || inner.watch_holds
                || inner.pending_since.is_some()
                || (self.gate.deadline().is_some()
                    && inner.late_start.is_some()
                    && inner.decided.is_none());
            let remedy = if left_in_front == Some(self.target_pid) {
                format!(
                    "{} was left in front; switch back to the application you were using",
                    self.target_name
                )
            } else {
                "the application that was in front before could not be put back; switch back to the application you were using".to_owned()
            };
            let late_remedy = crate::computer::dispatch::LATE_RESTORE_REMEDY;
            #[cfg(target_os = "linux")]
            let (late_cleanup, remedy) = if inner.x11_late_pending || inner.x11_remedy.is_some() {
                // Keep the window names even when lost input coverage makes
                // the general late-watch advice inappropriate.
                (
                    inner.x11_late_pending && (inner.front_confirmed || inner.x11_return_sent),
                    inner.x11_remedy.as_deref().map_or(remedy, str::to_owned),
                )
            } else {
                (late_cleanup, remedy)
            };
            let remedy = if late_cleanup && !decided.input_coverage_unavailable {
                late_remedy.to_owned()
            } else {
                remedy
            };
            drop(inner);
            // A shortcut that already sent keys keeps saying which.
            let sent = object
                .get("remedy")
                .and_then(Value::as_str)
                .and_then(crate::computer_capability::keystrokes::keys_sent_in)
                .map(str::to_owned);
            let remedy = match sent {
                Some(sent) => format!("{sent} {remedy}"),
                None => remedy,
            };
            object.insert("remedy".into(), json!(remedy));
        } else if let RestoreStatus::SkippedPerson { now_front } = decided.restore {
            let explanation = if decided.input_coverage_unavailable {
                Some(format!(
                    "Cerebellum couldn't watch for person input throughout the attempt to bring {} forward, so it left focus alone. Check hardwareInputObserver in module health before bringing an app forward again.",
                    self.target_name
                ))
            } else if decided.person_input_during_fronting {
                let focus = if now_front == Some(self.target_pid) {
                    format!("{} was left in front", self.target_name)
                } else {
                    "focus was left alone".to_owned()
                };
                // Hardware input arrived during fronting; who made it, and
                // whether it moved focus, is not known.
                Some(format!("Mouse or keyboard input arrived during fronting, so {focus}. Don't bring apps forward again until the person is idle."))
            } else {
                None
            };
            if let Some(mut explanation) = explanation {
                if let Some(prior) = object.get("remedy").and_then(Value::as_str) {
                    explanation.push(' ');
                    explanation.push_str(prior);
                }
                object.insert("remedy".into(), json!(explanation));
            }
        }
    }
}

/// Keeps the fronting lock while a picture read runs; see
/// [`RestoreCell::hold_lock_for_read`]. Dropping it releases the lock when
/// the decision has completed and no late watch has taken it over, unless
/// the read's lifetime already counted it out.
pub struct ReadLockHold {
    cell: Arc<RestoreCell>,
    /// The read was counted out, by returning or by outliving its lifetime.
    ended: Arc<std::sync::atomic::AtomicBool>,
    /// Dropped with the hold, which wakes the lifetime watchdog.
    _returned: std::sync::mpsc::Sender<()>,
}

impl Drop for ReadLockHold {
    fn drop(&mut self) {
        if self.ended.swap(true, std::sync::atomic::Ordering::AcqRel) {
            // Counted out at its lifetime; it has returned at last.
            STALLED_PICTURE_READS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        } else {
            self.cell.read_ended();
        }
    }
}

/// Picture reads counted out at their lifetime that have not returned yet.
static STALLED_PICTURE_READS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
/// Picture reads counted out at their lifetime since the module started.
static STALLED_PICTURE_READS_TOTAL: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Picture reads that outlived their lifetime: how many have still not
/// returned, and how many there have been since the module started.
pub(crate) fn stalled_picture_reads() -> (usize, u64) {
    (
        STALLED_PICTURE_READS.load(std::sync::atomic::Ordering::Relaxed),
        STALLED_PICTURE_READS_TOTAL.load(std::sync::atomic::Ordering::Relaxed),
    )
}

/// Presents a [`RestoreHost`] as the bracket host the shared restore
/// decision runs against. The decision reads the front and the hardware input
/// timestamps, may request the previous application, and waits; it creates
/// no input tap and posts no input, so those methods are never reached.
struct RestoreDecisionHost<'a> {
    host: &'a mut dyn RestoreHost,
    _target: u32,
    /// The owner's first restore request's deadline, when it has one. The
    /// late watch has none.
    write_deadline: Option<restore_preparation::WriteDeadline>,
    late_permit: Option<&'a dyn Fn() -> bool>,
    #[cfg(all(feature = "desk-probe", target_os = "macos"))]
    probe_timing: &'a probe_timing::ProbeTiming,
}

impl crate::computer::dispatch::FrontingBracketHost for RestoreDecisionHost<'_> {
    type Tap = ();

    fn restore_wait_left_ms(&mut self) -> Option<u64> {
        self.write_deadline
            .as_ref()
            .and_then(restore_preparation::WriteDeadline::wait_left)
            .map(|left| u64::try_from(left.as_millis()).unwrap_or(u64::MAX))
    }

    fn restore_deadline_missed(&mut self) -> bool {
        self.write_deadline
            .as_mut()
            .is_some_and(restore_preparation::WriteDeadline::missed)
    }

    fn restore_preparation_started(&mut self) {
        if let Some(guard) = &mut self.write_deadline {
            guard.preparation_started();
        }
    }

    fn now_ms(&mut self) -> u64 {
        self.host.now_ms()
    }
    fn pause_ms(&mut self, milliseconds: u64) {
        if milliseconds > 0 {
            self.host.pause_ms(milliseconds);
        }
    }
    fn frontmost_pid(&mut self) -> Option<u32> {
        let started = fronting_now();
        let frontmost = self.host.frontmost_pid();
        if let Some(guard) = &mut self.write_deadline {
            guard.os_read(started, fronting_now());
        }
        #[cfg(all(feature = "desk-probe", target_os = "macos"))]
        self.probe_timing.frontmost_observed(frontmost);
        frontmost
    }
    fn front_target(&mut self, _pid: u32, _stopped: &dyn Fn() -> bool) -> bool {
        // This host only restores the previous application.
        false
    }
    fn request_front(&mut self, _pid: u32, _leave: crate::computer::dispatch::MayAct) -> bool {
        false
    }
    fn return_to_previous(&mut self, pid: u32) -> bool {
        let mut check = restore_preparation::NativeWriteCheck {
            deadline: self.write_deadline.as_mut(),
            late_permit: self.late_permit,
        };
        #[cfg(all(feature = "desk-probe", target_os = "macos"))]
        {
            probe_timing::request_restore(
                &mut *self.host,
                self.probe_timing,
                pid,
                probe_timing::RestoreSlot::First,
                &mut check,
            )
        }
        #[cfg(not(all(feature = "desk-probe", target_os = "macos")))]
        self.host.request_front_while(pid, &mut check)
    }
    fn request_front_fallback(&mut self, pid: u32) -> bool {
        let mut check = restore_preparation::NativeWriteCheck {
            deadline: self.write_deadline.as_mut(),
            late_permit: self.late_permit,
        };
        #[cfg(all(feature = "desk-probe", target_os = "macos"))]
        {
            probe_timing::request_restore(
                &mut *self.host,
                self.probe_timing,
                pid,
                probe_timing::RestoreSlot::Second,
                &mut check,
            )
        }
        #[cfg(not(all(feature = "desk-probe", target_os = "macos")))]
        self.host.request_front_fallback_while(pid, &mut check)
    }
    fn late_activation_observed(&mut self, _latency_ms: u64) {
        #[cfg(all(feature = "desk-probe", target_os = "macos"))]
        late_fronting::note_landing(self._target, _latency_ms);
        #[cfg(all(feature = "desk-probe", target_os = "macos"))]
        self.probe_timing.late_landing();
    }
    fn our_pid(&self) -> i64 {
        i64::from(std::process::id())
    }
    fn create_tap(&mut self) -> Option<()> {
        None
    }
    fn read_idle(&mut self) -> crate::computer::platform::IdleReading {
        crate::computer::platform::IdleReading::Unreadable(
            crate::computer::platform::IdleUnreadable::TableUnavailable,
        )
    }
    fn drain(&mut self, _tap: &()) -> Vec<crate::computer::dispatch::SourcedInputEvent> {
        Vec::new()
    }
    fn post_heartbeat(&mut self) -> crate::computer::dispatch::HeartbeatProbe {
        unreachable!("the restore decision posts no heartbeat")
    }
    fn observe_heartbeat(
        &mut self,
        _tap: &(),
        _probe: crate::computer::dispatch::HeartbeatProbe,
        _watcher: &mut crate::computer::dispatch::SeizeWatcher,
    ) -> crate::computer::dispatch::HeartbeatObservation {
        crate::computer::dispatch::HeartbeatObservation::Missed
    }
    fn post_unit(
        &mut self,
        _index: usize,
    ) -> Result<crate::computer::dispatch::UnitPosted, crate::computer::platform::SequencePostFailure>
    {
        unreachable!("the restore decision posts no input")
    }
    fn hardware_input_snapshot(
        &mut self,
    ) -> Option<crate::computer::dispatch::HardwareInputSnapshot> {
        self.host.hardware_input_snapshot()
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
    open_app_launch: Option<Arc<cerebellum_computer::app_state::LaunchLatch>>,
    browser_release: Option<Arc<crate::user_browser_bridge::DispatchFence>>,
    opened_tab: Option<Arc<crate::user_browser::opened_tab::OpenedTab>>,
    #[cfg(any(windows, test))]
    windows_launch: windows_launch::WindowsLaunch,
    #[cfg(any(windows, test))]
    creation_cleanup: windows_launch::CreationCleanup,
    #[cfg(any(windows, test))]
    daemon_creation: bool,
    #[cfg(any(windows, test))]
    launch_generation: u64,
    #[cfg(ability_package_host_reviewed)]
    ability_blocks: Option<ability_blocks::Blocks>,
    reply_finalized: bool,
    step: CallStep,
    release: Option<ReleaseJob>,
    /// Reported by this call's background typing or key worker; see
    /// [`TerminalArbiter::report_stopped_typing`].
    stopped_typing: Option<u64>,
    /// A temporary front's restore obligation. Kept apart from `release`, so
    /// a chord holding Command owes both; `held_state` is derived from
    /// `release` alone.
    restore: Option<Arc<RestoreCell>>,
    pub(crate) settlement: Option<PendingSettlement>,
    #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
    pub(crate) picture_text_receipt: Option<crate::tool_result::PictureTextReceiptCell>,
    /// Run once, under this state's lock, at the moment the terminal is
    /// chosen, then dropped. They hold this lock while they run, so each must
    /// be constant-time and non-blocking: no I/O, no await, and no lock but
    /// the one small cell it closes (a posting interval in the own-input
    /// ledger).
    on_terminal: Vec<TerminalHook>,
    /// Told, when the terminal is chosen, whether a stop chose it.
    reply_watchers: Vec<tokio::sync::oneshot::Sender<bool>>,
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

pub(crate) enum AgentDataWrite {
    Intermediate,
    OutcomeBearing,
}

type TerminalHook = Box<dyn FnOnce() + Send>;
#[cfg(ability_package_host_reviewed)]
mod ability_blocks;
mod consent_execution;
mod late_fronting;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use late_fronting::{x11_watch_stop_for_test, X11WatchObserver};
#[cfg(all(feature = "desk-probe", target_os = "macos"))]
pub(crate) mod probe_timing;
mod restore_claim;
mod stored;
pub(crate) use restore_claim::deciding_restores;
use restore_claim::{ClaimedRestore, DecidingRestore, ForgoClaimOnUnwind};
pub(crate) mod restore_preparation;
#[cfg(any(windows, test))]
pub(crate) mod windows_launch;
#[cfg(test)]
mod windows_launch_wire_tests;
#[cfg(all(test, ability_package_host_reviewed))]
pub(crate) use consent_execution_tests::approved_app_cards;
#[cfg(all(feature = "desk-probe", target_os = "macos"))]
pub(crate) use late_fronting::take_landings;
pub(crate) use late_fronting::{
    cancel_late_fronting_all, cancel_late_fronting_request, cancel_late_fronting_route,
    capture_watch_generation, stop_late_fronting_target, WatchGeneration,
};
#[cfg(test)]
pub(crate) use late_fronting::{
    cancel_late_fronting_target, hold_pending_watch_for_test, hold_watch_for_test,
};

#[cfg(any(test, all(windows, feature = "desk-probe")))]
type LateWatchObserver = Box<dyn FnOnce(Option<crate::computer::dispatch::LateWatchEnd>) + Send>;

/// One decision shared by the route task and its workers. A worker retains this
/// handle when detached, but cannot change a terminal that has already won.
pub struct TerminalArbiter {
    pub gate: DispatchGate,
    pub(crate) witness: cerebellum_core::dispatch_witness::DispatchWitness,
    pub(crate) witness_committed: std::sync::atomic::AtomicBool,
    pub(crate) gate_dispatched: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) state: std::sync::Mutex<TerminalState>,
    request: Frame,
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
    #[cfg(any(test, all(windows, feature = "desk-probe")))]
    late_watch_observer: std::sync::Mutex<Option<LateWatchObserver>>,
    pub(crate) fronting_domain: std::sync::atomic::AtomicUsize,
    route_namespace: std::sync::atomic::AtomicUsize,
    host_command: std::sync::atomic::AtomicBool,
    /// Whether this call's Mail card saved a rule, which its reply must say.
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    pub(crate) rule_save: crate::mail_rule_save::RuleSave,
    #[cfg(test)]
    pub(crate) picture_text_boundary_bytes_for_test: std::sync::OnceLock<usize>,
}

tokio::task_local! {
    pub static CALL_TERMINAL: Arc<TerminalArbiter>;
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
                #[cfg(any(windows, test))]
                windows_launch: windows_launch::WindowsLaunch::OtherCall,
                #[cfg(any(windows, test))]
                creation_cleanup: windows_launch::CreationCleanup::NotStarted,
                #[cfg(any(windows, test))]
                daemon_creation: false,
                #[cfg(any(windows, test))]
                launch_generation: 0,
                #[cfg(ability_package_host_reviewed)]
                ability_blocks: None,
                reply_finalized: false,
                step: CallStep::Admission,
                release: None,
                stopped_typing: None,
                restore: None,
                settlement: None,
                #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
                picture_text_receipt: None,
                on_terminal: Vec::new(),
                reply_watchers: Vec::new(),
            }),
            request,
            delivery: None,
            stored_proxy: Default::default(),
            changed: tokio::sync::Notify::new(),
            #[cfg(ability_package_host_reviewed)]
            packaged_invocation: std::sync::atomic::AtomicBool::new(false),
            consent_desk: std::sync::Mutex::new(None),
            cursor_agent: std::sync::Mutex::new(None),
            #[cfg(any(test, all(windows, feature = "desk-probe")))]
            late_watch_observer: std::sync::Mutex::new(None),
            fronting_domain: std::sync::atomic::AtomicUsize::new(0),
            route_namespace: std::sync::atomic::AtomicUsize::new(0),
            host_command: std::sync::atomic::AtomicBool::new(false),
            #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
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

    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    pub(crate) fn stop_cause(&self) -> Option<TerminalCause> {
        self.state.lock().unwrap().cause
    }

    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    pub(crate) fn request_identity(&self) -> (u16, u32, u64) {
        request_id(&self.request)
    }

    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    pub(crate) fn check_mutation(self: Arc<Self>, cutoff: tokio::time::Instant) -> CheckedMutation {
        let result = self.gate.check_mutation(Some(cutoff));
        CheckedMutation(self, result)
    }

    #[cfg(test)]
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

    fn packaged_invocation(&self) -> bool {
        #[cfg(ability_package_host_reviewed)]
        return self
            .packaged_invocation
            .load(std::sync::atomic::Ordering::Acquire);
        #[cfg(not(ability_package_host_reviewed))]
        false
    }

    #[cfg(test)]
    pub(crate) fn guest_started_for_test(&self) -> bool {
        self.packaged_invocation()
    }

    /// Give a direct plane fixture the restore owner supplied by production
    /// route arbitration. Pending activation cleanup keeps that owner after
    /// the fixture's reply, just as it does after a route reply.
    #[doc(hidden)]
    pub async fn scope_for_test<T>(
        request: Frame,
        future: impl std::future::Future<Output = T>,
    ) -> T {
        let terminal = Arc::new(Self::new(request));
        let result = CALL_TERMINAL.scope(Arc::clone(&terminal), future).await;
        terminal.start_late_fronting(None);
        result
    }

    pub(crate) fn start_late_fronting(&self, restore: Option<&Arc<RestoreCell>>) {
        self.handoff_late_fronting(restore, None);
    }

    #[cfg(test)]
    pub(crate) fn observe_late_watch_for_test(
        &self,
    ) -> tokio::sync::oneshot::Receiver<crate::computer::dispatch::LateWatchEnd> {
        let (completed, result) = tokio::sync::oneshot::channel();
        self.observe_late_watch(Box::new(move |observed| {
            let _ = completed.send(observed.expect("this test observes a bracket watch"));
        }));
        result
    }

    #[cfg(any(test, all(windows, feature = "desk-probe")))]
    pub(crate) fn observe_late_watch(&self, observer: LateWatchObserver) {
        *self.late_watch_observer.lock().unwrap() = Some(observer);
    }

    fn handoff_late_fronting(
        &self,
        restore: Option<&Arc<RestoreCell>>,
        delivery: Option<late_fronting::Delivery>,
    ) {
        let (cell, cause) = {
            let state = self.state.lock().unwrap();
            (
                restore.cloned().or_else(|| state.restore.clone()),
                state.cause,
            )
        };
        if let Some(cell) = cell {
            let request = request_id(&self.request);
            let domain = self
                .fronting_domain
                .load(std::sync::atomic::Ordering::Acquire);
            let namespace = self
                .route_namespace
                .load(std::sync::atomic::Ordering::Acquire);
            #[cfg(any(test, all(windows, feature = "desk-probe")))]
            let completed = self.late_watch_observer.lock().unwrap().take();
            let weak = Arc::downgrade(&cell);
            let start = move || {
                if let Some(cell) = weak.upgrade() {
                    late_fronting::handoff(
                        &cell,
                        request,
                        domain,
                        namespace,
                        cause,
                        delivery,
                        #[cfg(any(test, all(windows, feature = "desk-probe")))]
                        completed,
                    );
                }
            };
            let mut inner = cell.inner();
            if inner.decided.is_none() || inner.reads_in_flight > 0 {
                // Terminal cleanup can give up waiting before the restore
                // owner hands the host and lock to the late activation watcher.
                inner.late_start.get_or_insert_with(|| Box::new(start));
            } else {
                drop(inner);
                start();
            }
        }
    }

    /// Isolate caller fixtures that exercise route-wide cleanup cancellation.
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn set_late_fronting_namespace_for_test(&self, namespace: usize) {
        self.route_namespace
            .store(namespace, std::sync::atomic::Ordering::Release);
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

    #[cfg(test)]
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
        let mut state = self.state.lock().unwrap();
        if state.chosen.is_none() {
            state.release = Some(Box::pin(release));
        }
    }

    /// Register the restore obligation of a temporary front, before its
    /// first front request. Independent of [`Self::set_release`]: a call may
    /// owe both, and terminal cleanup releases held input first.
    ///
    /// Refused when the terminal reply is already chosen: the obligation is
    /// dropped, releasing its fronting lock, and the worker must not front.
    /// A call owes one restore at a time, so a second registration is refused
    /// too while the first one's decision has not completed.
    pub fn register_restore(
        &self,
        obligation: RestoreObligation,
    ) -> Result<Arc<RestoreCell>, RestoreRegistrationRefused> {
        let mut state = self.state.lock().unwrap();
        if state.chosen.is_some()
            || state
                .restore
                .as_ref()
                .is_some_and(|cell| cell.decided().is_none())
        {
            drop(state);
            drop(obligation);
            return Err(RestoreRegistrationRefused);
        }
        let cell = Arc::new(RestoreCell::new(
            obligation,
            self.fronting_domain
                .load(std::sync::atomic::Ordering::Acquire),
            self.route_namespace
                .load(std::sync::atomic::Ordering::Acquire),
            request_id(&self.request),
        ));
        state.restore = Some(Arc::clone(&cell));
        Ok(cell)
    }

    #[cfg(windows)]
    pub(crate) fn replace_windows_restore(
        &self,
        previous: &Arc<RestoreCell>,
        obligation: RestoreObligation,
    ) -> Result<Arc<RestoreCell>, RestoreRegistrationRefused> {
        let mut state = self.state.lock().unwrap();
        if state.chosen.is_some()
            || state.reply_finalized
            || !state
                .restore
                .as_ref()
                .is_some_and(|cell| Arc::ptr_eq(cell, previous))
            || !previous.settled_windows_restore()
        {
            return Err(RestoreRegistrationRefused);
        }
        let cell = Arc::new(RestoreCell::new(
            obligation,
            self.fronting_domain
                .load(std::sync::atomic::Ordering::Acquire),
            self.route_namespace
                .load(std::sync::atomic::Ordering::Acquire),
            request_id(&self.request),
        ));
        state.restore = Some(Arc::clone(&cell));
        Ok(cell)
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
            let mut body = if let Some(refusal) = launch_refusal {
                refusal
            } else if possible {
                // Consent can be the last checkpoint even after its approval
                // starts a mutation. The gate/witness is stronger evidence:
                // never describe a possibly dispatched action as still queued
                // or waiting for permission.
                let mut reply = state.unknown_stop_dispatch_reply(cause);
                if self.is_user_browser() {
                    reply["remedy"] = json!(crate::user_browser::UNKNOWN_DISPATCH_REMEDY);
                }
                if browser_release_possible == Some(true) {
                    reply["remedy"] = json!(crate::user_browser::RELEASE_TAB_STATUS_REMEDY);
                }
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
                    match pre_dispatch_stop_body(&self.request, capability, cause) {
                        Ok(body) => body,
                        Err(error) => return error,
                    }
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

    pub(crate) fn track_browser_release(
        &self,
        handoff: Arc<crate::user_browser_bridge::DispatchFence>,
    ) {
        let mut state = self.state.lock().unwrap();
        if state.decided() || self.gate.stopped() {
            handoff.abandon();
        }
        state.browser_release = Some(handoff);
    }

    pub(crate) fn track_opened_tab(&self, opened: Arc<crate::user_browser::opened_tab::OpenedTab>) {
        self.state.lock().unwrap().opened_tab = Some(opened);
    }

    fn complete(&self, frame: Frame) -> bool {
        self.choose(TerminalChoice::Reply(frame))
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

/// The remedy of a call that was stopped after its action was sent. Its bytes
/// are fixed in `docs/contracts/turn-stop-cancel-v1.md`, so they stay. The text an
/// agent reads is worded in `tool_result::refusal_text` instead.
pub(crate) const STOPPED_DISPATCH_REMEDY: &str = "read the state before retrying";

fn unknown_dispatch_reply(cause: Option<TerminalCause>, step: CallStep, release: bool) -> Value {
    let step = match step {
        CallStep::Admission | CallStep::Queue | CallStep::Consent | CallStep::Preflight => {
            CallStep::Dispatch
        }
        step => step,
    };
    let mut body = json!({"outcome":"dispatch_outcome_unknown",
        "effect_status":"effect_indeterminate", "detail":{
            "dispatched":true, "step":step.name(),
            "held_state":if release { "unknown" } else { "none_held" }},
        "remedy":STOPPED_DISPATCH_REMEDY});
    if let Some(cause) = cause {
        body["detail"]["reason"] = json!(cause.name());
    }
    body
}

#[cfg(any(windows, test))]
pub(crate) fn unknown_open_app_dispatch_reply() -> Value {
    computer_stop::uncertain_open_app_reply(unknown_dispatch_reply(None, CallStep::Dispatch, false))
}
fn discard_panic(payload: Box<dyn std::any::Any + Send>) {
    // A panic payload can itself have a panicking destructor. Do not let
    // disposal of an already caught panic interrupt cleanup.
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload))) {
        std::mem::forget(payload);
    }
}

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
    let mut job = Box::pin(call_context::CALL_DEADLINE.scope(
        envelope_end,
        CALL_TERMINAL.scope(Arc::clone(&terminal), guarded),
    ));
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
            _ = cancellation.handle.cancelled(), if terminal.packaged_invocation() => {
                terminal.stop(cancel_cause());
            },
            out = outgoing.recv() => if let Some(out) = out {
                if terminal_frame(&out, request) {
                    if terminal.packaged_invocation() && cancellation.handle.is_cancelled() {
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
                if terminal.packaged_invocation() && cancellation.handle.is_cancelled() {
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
            _ = cancellation.handle.cancelled() => {
                terminal.stop(cancel_cause());
            },
            _ = async { while !*drain.borrow_and_update() { if drain.changed().await.is_err() { break; } } } => {
                terminal.stop(TerminalCause::Draining);
            },
        }
    }
    #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
    let picture_text_receipt;
    let (chosen, mut disclosure, silent, release, mut restore, pending) = {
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
            late_fronting::TakenRestore::take(&mut state, &terminal),
            state.settlement.take(),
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
            windows_launch::finalize_stop(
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
        // The Mail worker says it in its own reply. A stop chose this one
        // without knowing about the rule.
        #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
        if terminal.state.lock().unwrap().cause.is_some() {
            chosen = rebuild_body(chosen, |body| terminal.rule_save.disclose(body));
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
            restore.handoff(Some(late_fronting::Delivery::new(flushed)));
            receipt
        });
        if let Some(held) = held {
            chosen = rebuild_body(chosen, |body| {
                if body["outcome"] == "dispatch_outcome_unknown" {
                    body["detail"]["held_state"] = json!(held.name());
                    if let Some(remedy) = stopped_typing {
                        body["remedy"] = json!(remedy);
                    }
                }
            });
        }
        // Consent learns what the action itself did, before a failed restore
        // replaces the outcome naming it.
        terminal.finish_consent(&chosen);
        if let (Some(restore), Some(decided)) = (&restore, decided) {
            if chosen.header.ty == FrameType::Response {
                chosen = rebuild_body(chosen, |body| restore.cell.disclose(body, decided));
            }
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
                if let Some(mut pending) = pending {
                    crate::tool_dispatch::record_reply(&chosen, &mut pending, &planes).await;
                }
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

/// Terminal cleanup's half of a restore obligation, after held-input
/// release. It never restores: the bracket's thread owns the decision. A
/// front not yet requested is stopped and needs no restore; otherwise this
/// waits on a blocking thread, until `end` at most, for the owner's
/// decision. One not made by then is reported failed for now; the owner
/// still makes it, and a late watch it owes starts once it has.
async fn finish_restore(cell: Arc<RestoreCell>, end: tokio::time::Instant) -> RestoreDecided {
    let waiter = Arc::clone(&cell);
    let give_up =
        std::time::Instant::now() + end.saturating_duration_since(tokio::time::Instant::now());
    let wait = tokio::task::spawn_blocking(move || waiter.await_owner(give_up));
    match tokio::time::timeout_at(end, wait).await {
        Ok(Ok(Some(decided))) => decided,
        Ok(Ok(None) | Err(_)) | Err(_) => cell.failed(),
    }
}

/// Apply `update` to a JSON reply body and rebuild the frame, so the wire
/// body length agrees with the update. A body that does not parse, or that
/// `update` leaves unchanged, keeps its original bytes.
fn rebuild_body(frame: Frame, update: impl FnOnce(&mut Value)) -> Frame {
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
        fn append(&self, bytes: &[u8], version: u64) -> Result<(), CallRecordError> {
            self.before_write();
            self.memory.append(bytes, version)
        }
        fn replace(&self, bytes: &[u8], version: u64) -> Result<(), CallRecordError> {
            self.before_write();
            self.memory.replace(bytes, version)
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

#[cfg(test)]
impl RestoreCell {
    /// Queue a watchdog that expires when the test runs it with the read still held.
    pub(crate) fn hold_read_with_manual_watchdog(
        self: &Arc<Self>,
    ) -> Option<(ReadLockHold, impl FnOnce())> {
        let mut watchdog = None;
        let hold = self.hold_read_with_watchdog(Duration::ZERO, |run| {
            watchdog = Some(run);
            true
        })?;
        Some((hold, watchdog.unwrap()))
    }
}

#[cfg(test)]
mod restore_slot_tests;
