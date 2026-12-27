//! Fronting locks, restore obligations, and the watch that follows late activation.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use super::budgets;
use crate::egress::request_id;
use crate::terminal_arbiter::{discard_panic, TerminalArbiter, TerminalCause, TerminalState};
use crate::wall_clock_ms;

pub(crate) mod computer_stop;
mod late_fronting;
#[cfg(all(feature = "desk-probe", target_os = "macos"))]
pub(crate) mod probe_timing;
mod restore_claim;
pub(crate) mod restore_preparation;
#[cfg(test)]
mod restore_slot_tests;

#[cfg(all(feature = "desk-probe", target_os = "macos"))]
pub(crate) use late_fronting::take_landings;
pub(crate) use late_fronting::{
    cancel_late_fronting_all, cancel_late_fronting_request, cancel_late_fronting_route,
    capture_watch_generation, stop_late_fronting_target, Delivery, TakenRestore, WatchGeneration,
};
#[cfg(test)]
pub(crate) use late_fronting::{
    cancel_late_fronting_target, hold_pending_watch_for_test, hold_watch_for_test,
};
#[cfg(all(test, target_os = "linux"))]
pub(crate) use late_fronting::{x11_watch_stop_for_test, X11WatchObserver};
pub(crate) use restore_claim::deciding_restores;
use restore_claim::{ClaimedRestore, DecidingRestore, ForgoClaimOnUnwind};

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
pub(crate) const OWNER_GONE_AFTER_MS: u64 =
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
    pub(crate) fn disclose(&self, body: &mut Value, decided: RestoreDecided) {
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

#[cfg(any(test, all(windows, feature = "desk-probe")))]
pub(crate) type LateWatchObserver =
    Box<dyn FnOnce(Option<crate::computer::dispatch::LateWatchEnd>) + Send>;

impl TerminalArbiter {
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

    pub(crate) fn handoff_late_fronting(
        &self,
        restore: Option<&Arc<RestoreCell>>,
        delivery: Option<Delivery>,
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
}

/// Terminal cleanup's half of a restore obligation, after held-input
/// release. It never restores: the bracket's thread owns the decision. A
/// front not yet requested is stopped and needs no restore; otherwise this
/// waits on a blocking thread, until `end` at most, for the owner's
/// decision. One not made by then is reported failed for now; the owner
/// still makes it, and a late watch it owes starts once it has.
pub(crate) async fn finish_restore(
    cell: Arc<RestoreCell>,
    end: tokio::time::Instant,
) -> RestoreDecided {
    let waiter = Arc::clone(&cell);
    let give_up =
        std::time::Instant::now() + end.saturating_duration_since(tokio::time::Instant::now());
    let wait = tokio::task::spawn_blocking(move || waiter.await_owner(give_up));
    match tokio::time::timeout_at(end, wait).await {
        Ok(Ok(Some(decided))) => decided,
        Ok(Ok(None) | Err(_)) | Err(_) => cell.failed(),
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
