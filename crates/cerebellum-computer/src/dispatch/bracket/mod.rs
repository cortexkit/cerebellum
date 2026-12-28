//! The fronting bracket: bring a background application forward, post
//! keystrokes to it, and put the previous application back.
//!
//! Some applications (Chromium and Electron ones among them) drop keystrokes
//! posted to their process while they are in the background, so delivering to
//! them means making them frontmost. Fronting an application can take the
//! person's own keystrokes, so the bracket runs under the same guards the
//! observed pointer sequence does, through the same functions: the idle gate
//! and heartbeat in [`super::seize::begin_observed_sequence`], and the per-post heartbeat,
//! focus and seize checks in [`dispatch_observed_post_in_order`]. Any input
//! that is not ours stops it.
//!
//! The time the target spends in front is bounded: after each chunk's
//! deadline nothing new is posted or captured, and by it the restore of the
//! previous application has been requested (see [`CutoffGate`] for an
//! admitted app-use front). The restore's confirmation is measured and
//! reported, not promised within the bound. Text that cannot be posted
//! inside one bounded interval is split into chunks, and the previous
//! application is restored between chunks. How much fits is measured while
//! posting rather than assumed: each unit's post time and each restore's
//! latency are timed, and a chunk ends when the next unit and a restore would
//! no longer fit.
//!
//! A front needs time set aside for its restore. A bracket that finds none
//! measured yet uses its first front to measure one, sends nothing in it, and
//! goes on with one further front if that went well; [`second_front`] has the
//! order of checks between the two.
//!
//! # One owner
//!
//! The thread running the bracket owns the whole front and performs it in
//! sequence: front the target, act, release any held input, restore the
//! previous application. Nothing else performs the restore while the call
//! runs: there is no timer thread, and the call's terminal cleanup only
//! stops a front not yet requested or waits, bounded, for the owner's
//! decision. The owner keeps an app-use front's bound itself, from two
//! instants stamped before the front ([`CutoffGate`]):
//!
//! - Every wait it controls (poll sleeps, the wait for a picture's capture
//!   callback, accessibility messages to the target) ends at the start of
//!   the restore reserve, the deadline minus the measured restore reserve.
//! - A post, a capture or the target's front write may start only before the
//!   reserve starts. No new press (a key or button down that leaves input
//!   held until its paired release) or self-contained post (an event that
//!   leaves nothing held once it returns) begins preparation in the
//!   reserve; work already in flight can still finish there, as can
//!   held-input releases. The reserve accounts for time between its start
//!   and the owner's decision, restore-thread startup, and preparation for
//!   the first restore request.
//! - The decision checks the deadline before reading focus, and again at the
//!   first native restore write, after the process identity check.
//!
//! # Named exceptions
//!
//! The bound holds except in these cases, each reported rather than hidden:
//!
//! - **Uncapped work stalls**: WindowServer connection setup and its focus,
//!   listing and visibility reads; SkyLight authentication preparation and
//!   `AXIsProcessTrusted`; event posts and `proc_pidinfo`; the restore's own
//!   accessibility or AppKit write; ScreenCaptureKit acquisition or copying
//!   pixels while holding `abandoned` (the flag the caller sets when it stops
//!   waiting); thread creation; or OS preemption. An owner that never returns
//!   cannot restore or hand off the obligation. If it returns after the
//!   deadline before writing, a restore request that can no longer be made is
//!   refused, the restore reports failed, the miss is counted
//!   (`frontingRestoreExpiredAtWrite`, with known native stalls counted
//!   apart from our own overruns). Terminal cleanup can prepare a bounded
//!   late watch once the owner gives up the obligation. The watch waits for
//!   the reply to flush; if the flush is missed, cleanup allows only a short
//!   restore attempt instead. The reply can say that a restore may still
//!   happen. A late write requires the target to remain in front and
//!   continuous input observation to show no person input.
//! - **Our own work overruns the reserve**: winding down the bracket or
//!   preparing the restore can take longer than the reserve allowed. A miss
//!   attributed to our own work (`frontingRestoreExpiredAtWriteInternal`)
//!   also refuses the timed write and can leave it for a late watch.
//! - **A key release that has not settled**: the restore waits for it, since
//!   restoring under a held key would hand that key to the previous
//!   application. A release that settles before the deadline is followed by
//!   the restore under the deadline. One still unsettled at the
//!   deadline keeps the fronting lock held, and the restore follows the
//!   confirmed release without a deadline; an unconfirmed release restores
//!   nothing. Health tracks both locks still held after the reply and a
//!   cumulative count in `frontingLockHeldForUnsettledRelease`. For app-use
//!   fronts taking the ordinary restore path without a deadline,
//!   `frontingRestoreAfterHeldRelease` counts decisions with or without
//!   evidence of a native overrun.
//! - **The owner cannot safely run the restore**: a panic with input
//!   possibly held, an unconfirmed release, or failure to start the
//!   restore thread can end the obligation without restoring. Health
//!   counts forgone obligations in `frontingRestoreForgone`.
//!
//! None of these exceptions assumes focus or input is safe merely because
//! time has passed. Clock measurements cannot distinguish preemption inside
//! our code from its own work, so an overrun is attributed to a native stall
//! only when a native call was still running at the deadline and our own
//! work since stayed within its allowance.
//!
//! Everything platform-specific is behind [`FrontingBracketHost`], so the
//! ordering, the chunking and the bound are driven by a fake clock in tests.
//!
//! A build admitted to app-use fronting ([`FrontingAdmission`]) changes two
//! things about how a bracket ends: the restore runs the shared restore
//! decision ([`decide_restore`]), which leaves the person in an application
//! they switched to themselves, and a post failure that may have left a key
//! held defers the restore to the caller instead of putting the previous
//! application back under a held modifier. Without admission a bracket
//! behaves as it always has.
//!
//! Every activation names a process by pid, and the operating system offers
//! no activation bound to a process generation. The macOS host therefore
//! checks the generation (the target's admitted one, or the previous
//! application's start time) after resolving the application element and
//! immediately before writing `AXFrontmost`. One race remains and cannot be
//! closed from here: the system resolves the pid again when it delivers that
//! write, so a process that takes over the pid between the last check and
//! the delivery would be the one asked to come forward.

mod cutoff;
mod latency;
mod marker_idle;
mod press;
mod reason;
mod restore;
mod restore_predictor;
mod second_front;

pub use cutoff::*;
pub use latency::UNIT_POST_COST_MAX_AGE;
// Only the macOS keystroke host keeps unit post costs process-wide.
#[cfg(target_os = "linux")]
pub(crate) use latency::UnitPostCosts;
#[cfg(target_os = "macos")]
pub(crate) use latency::{measured_unit_post_cost_ms, record_unit_post_cost_ms};
#[cfg(feature = "desk-probe")]
pub use marker_idle::probe as marker_probe;
pub use marker_idle::*;
pub use press::*;
pub use reason::*;
pub use restore::*;
pub(crate) use restore_predictor::needs_front_restore_predictor;
pub(crate) use restore_predictor::RestorePredictor;
pub use restore_predictor::{load_needs_front_restore_predictor, RESTORE_LATENCY_FORMAT};

use std::cell::RefCell;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use super::seize::SourcedInputKind;
use super::seize::{
    dispatch_observed_post_in_order, observe_drained_events, AbortDecision, AbortReason,
    HeartbeatObservation, HeartbeatProbe, ObservedPostRefusal, SeizeWatcher, SourcedInputEvent,
    UserIdleEstimator,
};
use crate::platform::{HeldStateDisposition, IdleReading, SequencePostFailure};

/// How often a fronting or restore request is checked for having taken
/// effect, in milliseconds. Small against the bracket's bound, so the check
/// itself does not use up the interval.
pub const FRONTING_POLL_MS: u64 = 2;

/// What [`FrontingBracketHost::cap_target_waits_until`] keeps: the cap lasts
/// while it is held and is lifted when it is dropped, on the same thread.
pub type TargetWaitCap = Box<dyn std::any::Any>;

/// What one unit's posting did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UnitPosted {
    pub posts_returned: u64,
    pub generation_verifications: u64,
}

/// The observation already admitted by the bracket, shared with a gesture
/// that contains several posts. No unit may start a second idle sequence.
pub struct ObservedUnit<'a, T> {
    pub tap: &'a T,
    pub watcher: &'a mut SeizeWatcher,
    pub probe: HeartbeatProbe,
    pub heartbeat: HeartbeatObservation,
    pub cancelled: &'a dyn Fn() -> bool,
    pub deadline_ms: u64,
    /// Time spent confirming already-posted input when confirmation ran past
    /// the posting deadline. Leave at zero for units that cannot wait longer.
    pub confirmation_wait_ms: &'a std::cell::Cell<u64>,
    /// The bracket's cutoff gate, when its host keeps one. A unit that
    /// checks it itself ([`FrontingBracketHost::unit_checks_cutoff`]) must
    /// call [`CutoffGate::begin_post`] before each post.
    pub cutoff: Option<&'a CutoffGate>,
}

/// The platform a bracket runs on.
///
/// A unit must not be split across a restore: one image read, one character
/// of typed text, one whole key chord, or one complete pointer gesture. Held
/// modifiers or mouse buttons must never cross a restore.
pub trait FrontingBracketHost {
    type Tap;

    /// Milliseconds on the bracket's clock.
    fn now_ms(&mut self) -> u64;
    /// Wait before checking again whether a fronting request took effect.
    fn pause_ms(&mut self, milliseconds: u64);
    /// The frontmost application's pid, or `None` when it cannot be read.
    fn frontmost_pid(&mut self) -> Option<u32>;
    /// Ask the application `pid` runs to become frontmost. `false` when the
    /// request itself was refused.
    fn request_front(&mut self, pid: u32, leave: super::MayAct) -> bool;
    /// Ask to front `pid` only if `permitted` still holds at the native write.
    fn request_front_while(
        &mut self,
        pid: u32,
        permitted: &mut dyn FnMut() -> Option<super::MayAct>,
    ) -> bool {
        permitted().is_some_and(|leave| self.request_front(pid, leave))
    }
    /// Ask for a new target front. The host must authorize the native write
    /// and register the restore before requesting the front.
    fn front_target(&mut self, pid: u32, stopped: &dyn Fn() -> bool) -> bool;
    /// Restore the previous application of this bracket, not a new target.
    fn return_to_previous(&mut self, _previous: u32) -> bool {
        false
    }
    /// The native request failed and readback still shows the saved window.
    /// A host that cannot prove both facts must keep the activation pending.
    fn front_request_definitively_denied(&self) -> bool {
        false
    }
    /// Start a bounded interval without switching focus. Hooked picture
    /// reads still need a deadline and a lock owner on this path.
    fn begin_without_switch(&mut self, _pid: u32) -> bool {
        true
    }
    /// A second way to ask for `pid` to come to the front, used by a restore
    /// when [`Self::request_front`] was refused or has not taken effect within
    /// [`RESTORE_FALLBACK_AFTER_MS`]. `false` when the host has none or the
    /// request was refused.
    fn request_front_fallback(&mut self, _pid: u32) -> bool {
        false
    }
    /// Optional diagnostic observation; it never authorizes more action input.
    fn late_activation_observed(&mut self, _latency_ms: u64) {}
    /// How many milliseconds the restore decision may still wait (for an
    /// unconfirmed activation to land) before it must request the restore:
    /// the time left before the restore reserve starts, zero once it has.
    /// `None` when no absolute restore deadline applies.
    fn restore_wait_left_ms(&mut self) -> Option<u64> {
        None
    }
    /// Whether the first restore request can no longer be made by its
    /// deadline. Asked before each native call that precedes that request,
    /// and after it; once `true` the decision writes nothing more and the
    /// host hands the obligation to the late watch. Hosts without an
    /// absolute restore deadline never miss it.
    fn restore_deadline_missed(&mut self) -> bool {
        false
    }
    /// The decision stopped waiting and began preparing its restore
    /// request: the reads and the request that follow are the restore's own
    /// cost, which is what the restore reserve must cover.
    fn restore_preparation_started(&mut self) {}
    /// The action's confirmation wait ended. Later observations belong only
    /// to cleanup and must not turn the refused action into a confirmed front.
    fn front_attempt_finished(&mut self) {}
    /// A hooked caller owns pending-activation cleanup; ordinary hosts use
    /// the same bounded confirmation-aware decision directly.
    fn restore_front_attempt(
        &mut self,
        previous: u32,
        target: u32,
        since: u64,
        wait_ms: u64,
        activation_observed: bool,
    ) -> RestoreOutcome {
        restore_after_front_attempt(self, previous, target, since, wait_ms, activation_observed)
    }
    /// The largest of the last eight restore costs in this process, shared
    /// across calls and targets. Hosts with an isolated clock may keep their
    /// own samples instead.
    fn measured_restore_latency_ms(&mut self) -> Option<u64> {
        latency::measured_restore_latency_ms()
    }
    /// Retain a completed restore's cost, or a conservative timeout cost.
    /// Skipped restores and already-frontmost targets supply no sample.
    fn record_restore_latency_ms(&mut self, milliseconds: u64) {
        latency::record_restore_latency_ms(milliseconds);
    }
    /// The largest recent unit post cost this host keeps, reserved for the
    /// first unit of a bracket before the bracket has timed one of its own.
    /// The default keeps none, which reserves nothing; a host that posts
    /// keystrokes keeps them process-wide, each for
    /// [`UNIT_POST_COST_MAX_AGE`].
    fn measured_unit_post_cost_ms(&mut self) -> Option<u64> {
        None
    }
    /// Retain a posted unit's cost. The default keeps nothing.
    fn record_unit_post_cost_ms(&mut self, _milliseconds: u64) {}
    /// Our own pid as input sources carry it.
    fn our_pid(&self) -> i64;
    /// Checks on the target that need no front, run before each front is
    /// requested so their cost is not spent inside the bounded interval. A
    /// failure stops the bracket before that front: nothing is fronted and
    /// nothing posted for the chunk. The default has no such checks.
    fn before_front(&mut self) -> Result<(), SequencePostFailure> {
        Ok(())
    }
    /// Start watching session input. `None` when no observer can be started.
    fn create_tap(&mut self) -> Option<Self::Tap>;
    /// Time since the last hardware input.
    fn read_idle(&mut self) -> IdleReading;
    /// Input the observer saw since it was last drained.
    fn drain(&mut self, tap: &Self::Tap) -> Vec<SourcedInputEvent>;
    /// Post the observer's heartbeat marker.
    fn post_heartbeat(&mut self) -> HeartbeatProbe;
    /// Wait for the heartbeat to come back through the observer, feeding
    /// anything else it sees to the watcher.
    fn observe_heartbeat(
        &mut self,
        tap: &Self::Tap,
        probe: HeartbeatProbe,
        watcher: &mut SeizeWatcher,
    ) -> HeartbeatObservation;
    /// Whether [`Self::check_focus_in_front`] has anything to check. The
    /// default has not.
    fn checks_focus_in_front(&self) -> bool {
        false
    }
    /// Look at what has the target's focus, with the target in front and the
    /// next unit about to be posted. A failure stops the bracket: the unit
    /// isn't posted, and the previous application comes back.
    ///
    /// The host has to be done after `left_ms`. That is what this front has
    /// left beyond the time that the unit and the restore need. The bracket
    /// looks at the clock again afterwards and posts nothing that no longer
    /// fits, so a slow check never makes the front longer.
    fn check_focus_in_front(&mut self, _left_ms: u64) -> Result<(), SequencePostFailure> {
        Ok(())
    }
    /// Post unit `index` to the target process, checking its generation
    /// before each post.
    fn post_unit(&mut self, index: usize) -> Result<UnitPosted, SequencePostFailure>;
    fn post_observed_unit(
        &mut self,
        index: usize,
        _observation: ObservedUnit<'_, Self::Tap>,
    ) -> Result<UnitPosted, SequencePostFailure> {
        self.post_unit(index)
    }
    /// Complete any platform-specific observation tail after restoration.
    fn finish_observation(
        &mut self,
        _tap: &Self::Tap,
        _estimator: &mut UserIdleEstimator,
        _user_idle: IdleReading,
        _idle_read_at: Instant,
    ) {
    }
    /// What this host can say now about input its marker may hide, for a
    /// sequence that posted nothing else into the session; see
    /// [`finish_marker_sequence`]. `None`, the default, when the marker does
    /// not count as input here or the sequence records its own posts through
    /// [`Self::finish_observation`]: the idle history is then left alone.
    fn marker_tail_evidence(&mut self, _tap: &Self::Tap) -> Option<MarkerTailEvidence> {
        None
    }
    /// What the observers show now, asked between two fronts of one call
    /// before either posted anything. The same as
    /// [`Self::marker_tail_evidence`] unless the host answers that only for
    /// some sequences.
    fn observer_evidence(&mut self, tap: &Self::Tap) -> Option<MarkerTailEvidence> {
        self.marker_tail_evidence(tap)
    }
    /// The call wants one further front after a front that only measured the
    /// restore; see [`second_front`]. `false` when it may not have one. A
    /// host that keeps a cutoff gate and a restore obligation confirms the
    /// first restore is finished and the action still approved, and starts
    /// anew with both. The default keeps neither, so there is nothing spent.
    fn prepare_second_front(&mut self) -> bool {
        true
    }
    /// The process-wide session observer's hardware input timestamps, on
    /// this host's clock, for the restore decision. `None` when unavailable,
    /// which cannot establish safe inactivity, so the decision leaves focus
    /// alone instead of requesting the previous application.
    fn hardware_input_snapshot(&mut self) -> Option<HardwareInputSnapshot> {
        None
    }
    /// The front's bound, shared with its restore cell and the call's
    /// terminal cleanup, when this host keeps one. The default keeps none.
    fn cutoff_gate(&mut self) -> Option<std::sync::Arc<CutoffGate>> {
        None
    }
    /// Cap, until the returned value is dropped, how long anything this
    /// thread asks of the target can block: every accessibility message (its
    /// messaging timeout, refreshed before each call) and every wait for a
    /// system callback ends by `until`, the start of the restore reserve. A
    /// hung target then costs at most the time left before it. The default
    /// caps nothing.
    fn cap_target_waits_until(&mut self, _until: Instant) -> Option<TargetWaitCap> {
        None
    }
    /// Whether [`Self::post_observed_unit`] checks the cutoff before each of
    /// its own posts and marks the presses it holds. When it does not, the
    /// bracket checks it once before the unit and counts the whole unit as
    /// holding input until it returns.
    fn unit_checks_cutoff(&self) -> bool {
        false
    }
}

/// Whether the previous application is back in front.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "restore", rename_all = "snake_case")]
pub enum RestoreStatus {
    /// Nothing was fronted, so there was nothing to put back.
    NotNeeded,
    /// The previous application is frontmost again.
    Restored,
    /// It could not be put back. `left_in_front` is what was frontmost when
    /// the bracket gave up, when that could be read.
    Failed { left_in_front: Option<u32> },
    /// Not put back, on purpose: the person switched to `now_front` with
    /// hardware input while the target was in front, and is left there.
    ///
    /// In memory only. It is skipped by serde, so it can never be written to
    /// storage (serializing it is an error) or read back from it.
    #[serde(skip)]
    SkippedPerson { now_front: Option<u32> },
}

/// Why a bracket stopped before posting every unit.
#[derive(Debug, Clone, PartialEq)]
pub enum BracketStop {
    /// The frontmost application could not be read, so it could not have been
    /// restored; nothing was fronted.
    PreviousUnknown,
    /// No input observer could be started; nothing was fronted.
    ObserverUnavailable,
    /// The foreground window was found to have administrator rights; nothing was fronted.
    AdministratorWindow,
    /// The target did not become frontmost within the bound.
    FrontFailed,
    /// A chunk could not fit inside the bound, or ran past it.
    BoundExceeded,
    /// The idle gate refused, the observer went blind, focus moved, or input
    /// that was not ours arrived.
    Aborted(AbortDecision),
    /// The caller cancelled at a chunk boundary.
    Cancelled,
    /// A post failed; the failure says what was left held.
    PostFailed(SequencePostFailure),
    /// The previous application could not be put back, so no further chunk
    /// was fronted.
    RestoreFailed,
}

/// What a bracket did, whatever it ended with.
#[derive(Debug, Clone, PartialEq)]
pub struct BracketReport {
    /// The application that was frontmost before, and is restored after. When
    /// the bracket went on after measuring, the one in front before the
    /// second front, which the person may have changed.
    pub previous_frontmost: Option<u32>,
    pub chunks: u32,
    pub units_posted: usize,
    pub posts_returned: u64,
    pub generation_verifications: u64,
    /// The longest time the target spent in front, from the fronting request
    /// to the restore being seen.
    pub longest_fronted_interval_ms: u64,
    /// The slowest unit post and restore seen, which is what decided where
    /// each chunk ended.
    pub slowest_unit_ms: u64,
    pub slowest_restore_ms: u64,
    pub restore: RestoreStatus,
    pub stop: Option<BracketStop>,
    /// The stop is `BoundExceeded` only because recent unit posts in this
    /// process were slow: the front and the restore alone would have fit.
    /// That reserve ages out, so a later retry can be admitted.
    pub waiting_out_slow_post: bool,
    /// The stop is `BoundExceeded` before anything was posted only because
    /// recent restores of the previous application were measured slow: the
    /// front, this bracket's own restores and the unit post alone would have
    /// fit. A refusal while no restore has been measured yet (the full restore
    /// allowance stands in) does not count: nothing was seen to be slow.
    pub waiting_out_slow_restore: bool,
    /// The first front only measured the restore, and the restore was
    /// confirmed within the allowance. That front sends no keys or clicks;
    /// like every bracket this one posts the observer's liveness marker (a
    /// pointer move to where the pointer already is) first. The bracket then
    /// goes on once if it may, so this does not say that nothing was done:
    /// [`Self::only_measured`] does.
    pub restore_calibrated: bool,
    /// The front was ended only once its cutoff, the start of the restore
    /// reserve, had passed: it reached its bound while the bracket was still
    /// busy in a unit.
    pub restore_started_by_cutoff: bool,
}

impl BracketReport {
    /// Whether measuring the restore was all the bracket did: it brought the
    /// target forward once, sent nothing and put the person's application
    /// back.
    pub fn only_measured(&self) -> bool {
        self.restore_calibrated && self.chunks == 1
    }

    /// Whether every unit was posted inside the bound and the previous
    /// application is back. A skipped restore is not held: the previous
    /// application is not back, even though nothing failed.
    pub fn held(&self, maximum_interval_ms: u64) -> bool {
        self.stop.is_none()
            && matches!(
                self.restore,
                RestoreStatus::Restored | RestoreStatus::NotNeeded
            )
            && self.longest_fronted_interval_ms <= maximum_interval_ms
    }
}

/// What the bracket is asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BracketPlan {
    pub target_pid: u32,
    pub units: usize,
    pub maximum_interval_ms: u64,
    pub maximum_seize_detection_latency_ms: u32,
}

/// Which fronting rules this build is admitted to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrontingAdmission {
    /// The takeover review and the app-use review are both bound. Only then
    /// does a bracket skip the restore after a person's own switch, and hold
    /// the restore back after a post failure that may have left a key held.
    pub app_use_fronting_admitted: bool,
}

/// A restore the bracket did not run because a key may still be held: no
/// application is brought back while a chord's modifier may be down, since
/// it would land on that application. The caller settles the held input and
/// then runs [`finish_deferred_restore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeferredRestore {
    pub previous: u32,
    pub target: u32,
    /// When the front that is still to be undone was requested, on the
    /// host's clock; the floor for hardware input in the restore decision.
    pub front_instant_ms: u64,
}

/// What an admitted bracket did: the report, and the two facts only the
/// admitted rules produce.
#[derive(Debug, Clone, PartialEq)]
pub struct BracketOutcome {
    pub report: BracketReport,
    /// Hardware input arrived after a front, whether the previous application
    /// was then restored or the restore was skipped.
    pub person_input_during_fronting: bool,
    /// Set when the restore waits on the held input being settled. Until
    /// [`finish_deferred_restore`] runs, `report.restore` is `Failed` naming
    /// what is in front, which is what the call reports if it never does.
    pub deferred_restore: Option<DeferredRestore>,
}

/// Wait until `pid` is frontmost, for at most `budget_ms` from `since_ms`.
fn await_front<H: FrontingBracketHost>(
    host: &RefCell<&mut H>,
    pid: u32,
    since_ms: u64,
    budget_ms: u64,
) -> bool {
    loop {
        if host.borrow_mut().frontmost_pid() == Some(pid) {
            return true;
        }
        let now = host.borrow_mut().now_ms();
        if now.saturating_sub(since_ms) >= budget_ms {
            return false;
        }
        host.borrow_mut().pause_ms(FRONTING_POLL_MS);
    }
}

/// The poll sleep a bracket with `cutoff` may take now: never past the start
/// of the restore reserve, and zero once it has started.
fn poll_pause_ms(cutoff: Option<&CutoffGate>) -> u64 {
    cutoff
        .and_then(CutoffGate::time_to_reserve_start)
        .map_or(FRONTING_POLL_MS, |left| {
            FRONTING_POLL_MS.min(u64::try_from(left.as_millis()).unwrap_or(u64::MAX))
        })
}

/// Run the bracket.
///
/// The previous application is read first, and nothing is fronted when it
/// cannot be, because it could not be put back. The idle gate and the
/// observer heartbeat run once, before anything is fronted. Each chunk then
/// fronts the target, posts units through the per-post checks, and restores
/// the previous application; the cancel signal and the observer are consulted
/// at every chunk boundary, and the observer again between units. Every stop
/// after a front still restores.
///
/// This is the bracket without app-use fronting admission; see
/// [`run_fronting_bracket_with`].
pub fn run_fronting_bracket<H: FrontingBracketHost>(
    host: &mut H,
    estimator: &mut UserIdleEstimator,
    plan: BracketPlan,
    cancelled: &dyn Fn() -> bool,
) -> BracketReport {
    run_fronting_bracket_with(
        host,
        estimator,
        plan,
        FrontingAdmission::default(),
        cancelled,
    )
    .report
}

/// Run the bracket under `admission`.
///
/// Without app-use fronting admission this is exactly
/// [`run_fronting_bracket`]. With it, each chunk's restore runs the shared
/// restore decision: a restore skipped because the person switched to
/// another application ends the bracket with a stop when units remain, so
/// the target is not fronted over the person again. A post failure whose
/// held state is `Unknown` ends the bracket without any restore request and
/// hands the restore to the caller as [`BracketOutcome::deferred_restore`].
pub fn run_fronting_bracket_with<H: FrontingBracketHost>(
    host: &mut H,
    estimator: &mut UserIdleEstimator,
    plan: BracketPlan,
    admission: FrontingAdmission,
    cancelled: &dyn Fn() -> bool,
) -> BracketOutcome {
    run_fronting_bracket_with_predictor(host, estimator, plan, admission, cancelled, None)
}

/// A bracket can update idle history without owning its mutex across native work.
pub(crate) enum BracketIdle<'a> {
    Local(&'a mut UserIdleEstimator),
    #[cfg(any(target_os = "macos", windows, test))]
    Shared(&'a std::sync::Mutex<UserIdleEstimator>),
}

impl<'a> From<&'a mut UserIdleEstimator> for BracketIdle<'a> {
    fn from(estimator: &'a mut UserIdleEstimator) -> Self {
        Self::Local(estimator)
    }
}

impl BracketIdle<'_> {
    fn with<T>(&mut self, use_idle: impl FnOnce(&mut UserIdleEstimator) -> T) -> T {
        match self {
            Self::Local(estimator) => use_idle(estimator),
            #[cfg(any(target_os = "macos", windows, test))]
            Self::Shared(estimator) => {
                use_idle(&mut estimator.lock().unwrap_or_else(|p| p.into_inner()))
            }
        }
    }
}

pub(crate) fn run_fronting_bracket_with_predictor<'a, H: FrontingBracketHost>(
    host: &mut H,
    estimator: impl Into<BracketIdle<'a>>,
    plan: BracketPlan,
    admission: FrontingAdmission,
    cancelled: &dyn Fn() -> bool,
    predictor: Option<&RestorePredictor>,
) -> BracketOutcome {
    let mut estimator = estimator.into();
    let unfronted = |report| BracketOutcome {
        report,
        person_input_during_fronting: false,
        deferred_restore: None,
    };
    let mut report = BracketReport {
        previous_frontmost: None,
        chunks: 0,
        units_posted: 0,
        posts_returned: 0,
        generation_verifications: 0,
        longest_fronted_interval_ms: 0,
        slowest_unit_ms: 0,
        slowest_restore_ms: 0,
        restore: RestoreStatus::NotNeeded,
        stop: None,
        waiting_out_slow_post: false,
        waiting_out_slow_restore: false,
        restore_calibrated: false,
        restore_started_by_cutoff: false,
    };
    let Some(mut previous) = host.frontmost_pid() else {
        report.stop = Some(BracketStop::PreviousUnknown);
        return unfronted(report);
    };
    report.previous_frontmost = Some(previous);

    let our_pid = host.our_pid();
    let mut cutoff = host.cutoff_gate();
    let unit_checks_cutoff = host.unit_checks_cutoff();
    let checks_focus = host.checks_focus_in_front();
    let host = RefCell::new(host);
    let mut watcher = SeizeWatcher::new(plan.maximum_seize_detection_latency_ms);
    for _ in 0..plan.units {
        watcher.queue_post();
    }
    let begun = begin_marker_sequence(&mut **host.borrow_mut(), &mut watcher, |hid_idle, at| {
        estimator.with(|estimator| estimator.user_idle(hid_idle, at))
    });
    let (tap, probe, marker) = match begun {
        Ok((Some(tap), probe, marker)) => (tap, probe, marker),
        Ok((None, _, _)) => {
            report.stop = Some(BracketStop::ObserverUnavailable);
            return unfronted(report);
        }
        Err(refusal) => {
            if matches!(
                refusal,
                ObservedPostRefusal::AlreadyAborted(AbortReason::UserSeizedControl)
            ) {
                estimator.with(UserIdleEstimator::clear_carry);
            }
            report.stop = Some(match watcher.abort_decision() {
                Some(abort) => BracketStop::Aborted(abort),
                None => BracketStop::ObserverUnavailable,
            });
            return unfronted(report);
        }
    };
    let heartbeat = host
        .borrow_mut()
        .observe_heartbeat(&tap, probe, &mut watcher);
    // A missed echo is a refusal before any activation, even when no input
    // event happened to give the watcher a separate abort reason.
    watcher.observe_heartbeat(super::seize::heartbeat_liveness(probe, heartbeat), 0);
    if let Some(abort) = watcher.abort_decision() {
        estimator.with(UserIdleEstimator::clear_carry);
        report.stop = Some(BracketStop::Aborted(abort));
        return unfronted(report);
    }

    let admitted = admission.app_use_fronting_admitted;
    let mut person_input = false;
    let mut deferred_restore = None;
    let bound = plan.maximum_interval_ms;
    let mut next_unit = 0;
    // The first front only measured the restore, and the bracket went on.
    let mut went_on = false;
    // The next front is the one after it, which has checks of its own.
    let mut second_front_due = false;
    while next_unit < plan.units {
        if cancelled() {
            report.stop = Some(BracketStop::Cancelled);
            break;
        }
        let drained = host.borrow_mut().drain(&tap);
        observe_drained_events(&mut watcher, drained, our_pid, next_unit);
        if let Some(abort) = watcher.abort_decision() {
            report.stop = Some(BracketStop::Aborted(abort));
            break;
        }

        // Front the target. The interval is counted from the request, so the
        // time the application takes to come forward is inside the bound.
        // Checks that need no front run first, outside it.
        if let Err(failure) = host.borrow_mut().before_front() {
            report.stop = Some(BracketStop::PostFailed(failure));
            break;
        }
        let measured_restore = restore_measurement(&host, predictor);
        let restore_reserve = if previous == plan.target_pid {
            0
        } else {
            measured_restore.unwrap_or(RESTORE_WAIT_MS)
        };
        let unit_reserve = host.borrow_mut().measured_unit_post_cost_ms().unwrap_or(0);
        let mut calibration = None;
        let cold = predictor.is_some() && previous != plan.target_pid && measured_restore.is_none();
        if cold || restore_reserve.saturating_add(unit_reserve) > bound {
            let restore_blocks =
                previous != plan.target_pid && restore_reserve > bound && unit_reserve <= bound;
            // Only a bracket with a restore predictor (one fronting the target
            // under the app's own grant because it needs it in front) may
            // measure without posting any keys or clicks. A cold
            // predictor, or one whose slow restore prevents any newer sample,
            // can otherwise keep every later call from even requesting a front.
            if (cold || restore_blocks) && next_unit == 0 && !went_on {
                calibration = predictor.and_then(|predictor| {
                    predictor.try_calibrate(measured_restore, Instant::now())
                });
            }
            if calibration.is_none() {
                report.stop = Some(BracketStop::BoundExceeded);
                report.waiting_out_slow_post = restore_reserve <= bound;
                report.waiting_out_slow_restore = restore_blocks && measured_restore.is_some();
                break;
            }
        }
        let calibrating = calibration.is_some();
        if std::mem::take(&mut second_front_due) {
            match second_front::prepare(
                &host,
                second_front::SecondFront {
                    tap: &tap,
                    watcher: &mut watcher,
                    marker,
                    target: plan.target_pid,
                    next_unit,
                    cancelled,
                },
            ) {
                Ok(now_in_front) => previous = now_in_front,
                Err(stop) => {
                    report.stop = Some(stop);
                    break;
                }
            }
            report.previous_frontmost = Some(previous);
            cutoff = host.borrow_mut().cutoff_gate();
        }
        let fronted_at = host.borrow_mut().now_ms();
        report.chunks += 1;
        let requested = if plan.target_pid == previous {
            host.borrow_mut().begin_without_switch(previous)
        } else {
            host.borrow_mut().front_target(plan.target_pid, cancelled)
        };
        let mut front_ok = requested;
        while front_ok {
            let drained = host.borrow_mut().drain(&tap);
            observe_drained_events(&mut watcher, drained, our_pid, next_unit);
            let cutoff_closed = cutoff.as_deref().is_some_and(CutoffGate::closed);
            if cancelled() || watcher.abort_decision().is_some() || cutoff_closed {
                front_ok = false;
                break;
            }
            if host.borrow_mut().frontmost_pid() == Some(plan.target_pid) {
                break;
            }
            if host.borrow_mut().now_ms().saturating_sub(fronted_at) >= bound {
                front_ok = false;
                break;
            }
            let pause = poll_pause_ms(cutoff.as_deref());
            if pause > 0 {
                host.borrow_mut().pause_ms(pause);
            }
        }
        host.borrow_mut().front_attempt_finished();
        if !front_ok {
            report.stop = Some(if cancelled() {
                BracketStop::Cancelled
            } else {
                watcher
                    .abort_decision()
                    .map(BracketStop::Aborted)
                    .unwrap_or(BracketStop::FrontFailed)
            });
            restore(
                &host,
                &mut report,
                Chunk {
                    previous,
                    target: plan.target_pid,
                    fronted_at,
                    bound,
                    activation_observed: false,
                    calibrating,
                },
                admitted,
                &mut person_input,
                predictor,
            );
            break;
        }

        let front_latency = host.borrow_mut().now_ms().saturating_sub(fronted_at);
        let mut chunk_units = 0;
        let mut chunk_confirmation_wait_ms = 0;
        let mut stop = None;
        // The unit did not fit only because the full allowance stood in for
        // a restore nobody had measured yet.
        let mut unmeasured = false;
        // The unit whose focus check passed in this front.
        let mut focus_checked = None;
        while !calibrating && next_unit < plan.units {
            let now = host.borrow_mut().now_ms();
            let elapsed = now.saturating_sub(fronted_at);
            // Without a restore measurement, reserve the full restore allowance.
            // The person's app may return more slowly than the target fronts.
            // The same reserve was checked before activation; elapsed front
            // time can still make the remaining allowance too small here.
            let measured_restore = if previous == plan.target_pid {
                None
            } else {
                restore_measurement(&host, predictor)
            };
            let restore_latency = if previous == plan.target_pid {
                0
            } else {
                measured_restore.unwrap_or(RESTORE_WAIT_MS)
            };
            // Until this bracket has timed a unit of its own, reserve the
            // slowest unit post the host measured recently, so a post that
            // has lately been slow is not started where it would overrun.
            let unit_cost = if report.units_posted == 0 {
                host.borrow_mut().measured_unit_post_cost_ms().unwrap_or(0)
            } else {
                report.slowest_unit_ms
            };
            let without_unit = elapsed.saturating_add(
                restore_latency
                    .max(report.slowest_restore_ms)
                    .max(front_latency),
            );
            let expected = without_unit.saturating_add(unit_cost);
            if expected > bound {
                if chunk_units == 0 {
                    stop = Some(BracketStop::BoundExceeded);
                    // Only the reserve for recent slow posts kept it from
                    // fitting, so a later retry can succeed once it ages out.
                    report.waiting_out_slow_post =
                        report.units_posted == 0 && without_unit <= bound;
                    // Only the measured restores kept it from fitting: the
                    // person's application has lately been slow to come back.
                    let without_measured_restore = elapsed
                        .saturating_add(report.slowest_restore_ms.max(front_latency))
                        .saturating_add(unit_cost);
                    let only_restore_blocks =
                        report.units_posted == 0 && without_measured_restore <= bound;
                    report.waiting_out_slow_restore =
                        only_restore_blocks && measured_restore.is_some();
                    unmeasured = only_restore_blocks && measured_restore.is_none();
                }
                break;
            }
            // The target can move its focus to a password field while it comes
            // forward, or while an earlier unit is posted. So its focus is read
            // here, after the front, and again for each unit.
            if checks_focus && focus_checked != Some(next_unit) {
                if cutoff.as_deref().is_some_and(CutoffGate::closed) {
                    stop = Some(BracketStop::BoundExceeded);
                    break;
                }
                let started = crate::fronting_clock::now();
                let checked = host.borrow_mut().check_focus_in_front(bound - expected);
                if let Some(gate) = cutoff.as_deref() {
                    gate.native_call(started, crate::fronting_clock::now());
                }
                if let Err(failure) = checked {
                    stop = Some(BracketStop::PostFailed(failure));
                    break;
                }
                focus_checked = Some(next_unit);
                // The check took time in which the person can have come back,
                // the call can have ended and the front can have run out.
                let drained = host.borrow_mut().drain(&tap);
                observe_drained_events(&mut watcher, drained, our_pid, next_unit);
                if let Some(abort) = watcher.abort_decision() {
                    stop = Some(BracketStop::Aborted(abort));
                    break;
                }
                if cancelled() {
                    stop = Some(BracketStop::Cancelled);
                    break;
                }
                continue;
            }
            // No unit starts once the cutoff closed. A unit that cannot check
            // the cutoff at each of its posts is checked once here and counts
            // as holding input for its whole length.
            if let Some(gate) = cutoff.as_deref() {
                let may_start = if unit_checks_cutoff {
                    !gate.closed()
                } else {
                    gate.begin_post(true)
                };
                if !may_start {
                    stop = Some(BracketStop::BoundExceeded);
                    break;
                }
            }
            let index = next_unit;
            debug_assert!(!checks_focus || focus_checked == Some(index));
            let confirmation_wait_ms = std::cell::Cell::new(0);
            let posted = dispatch_observed_post_in_order(
                &mut watcher,
                index,
                probe,
                |_| heartbeat,
                || host.borrow_mut().frontmost_pid() == Some(plan.target_pid),
                || (),
            );
            let posted = posted.map(|_| {
                let started = crate::fronting_clock::now();
                let posted = host.borrow_mut().post_observed_unit(
                    index,
                    ObservedUnit {
                        tap: &tap,
                        watcher: &mut watcher,
                        probe,
                        heartbeat,
                        cancelled,
                        deadline_ms: fronted_at.saturating_add(bound),
                        confirmation_wait_ms: &confirmation_wait_ms,
                        cutoff: cutoff.as_deref(),
                    },
                );
                // A unit is a run of posts, identity and focus reads, or a
                // capture: a stall in it is a native one.
                if let Some(gate) = cutoff.as_deref() {
                    gate.native_call(started, crate::fronting_clock::now());
                }
                posted
            });
            // A key that may still be down stays held: the restore waits until
            // the caller has settled its release.
            if let Some(gate) = cutoff.as_deref() {
                if !matches!(
                    &posted,
                    Ok(Err(failure)) if failure.held_state == HeldStateDisposition::Unknown
                ) {
                    gate.all_released();
                }
            }
            match posted {
                Ok(Ok(unit)) => {
                    watcher.take_post_slot();
                    report.units_posted += 1;
                    report.posts_returned += unit.posts_returned;
                    report.generation_verifications += unit.generation_verifications;
                    let after = host.borrow_mut().now_ms();
                    let elapsed = after.saturating_sub(now);
                    chunk_confirmation_wait_ms = confirmation_wait_ms.get().min(elapsed);
                    let unit_cost = elapsed - chunk_confirmation_wait_ms;
                    report.slowest_unit_ms = report.slowest_unit_ms.max(unit_cost);
                    host.borrow_mut().record_unit_post_cost_ms(unit_cost);
                    chunk_units += 1;
                    next_unit += 1;
                }
                Ok(Err(failure)) => {
                    report.posts_returned += failure.posts_returned;
                    stop = Some(BracketStop::PostFailed(failure));
                    break;
                }
                Err(_) => {
                    stop = watcher.abort_decision().map(BracketStop::Aborted);
                    if stop.is_none() {
                        stop = Some(BracketStop::ObserverUnavailable);
                    }
                    break;
                }
            }
            let drained = host.borrow_mut().drain(&tap);
            observe_drained_events(&mut watcher, drained, our_pid, next_unit);
            if let Some(abort) = watcher.abort_decision() {
                stop = Some(BracketStop::Aborted(abort));
                break;
            }
            // The posting deadline has passed. Restore before another unit,
            // even though the last one eventually confirmed.
            if chunk_confirmation_wait_ms != 0 {
                break;
            }
        }

        // A key may still be down after this failure. Bringing the previous
        // application back now would hand it the held modifier, so an
        // admitted bracket stops here with the target in front and leaves
        // the restore to the caller, which settles the held input first.
        if admitted
            && matches!(
                &stop,
                Some(BracketStop::PostFailed(failure))
                    if failure.held_state == HeldStateDisposition::Unknown
            )
            && previous != plan.target_pid
        {
            let now = host.borrow_mut().now_ms();
            report.longest_fronted_interval_ms = report
                .longest_fronted_interval_ms
                .max(now.saturating_sub(fronted_at));
            report.restore = RestoreStatus::Failed {
                left_in_front: host.borrow_mut().frontmost_pid(),
            };
            deferred_restore = Some(DeferredRestore {
                previous,
                target: plan.target_pid,
                front_instant_ms: fronted_at,
            });
            report.stop = stop;
            break;
        }

        let interval = restore(
            &host,
            &mut report,
            Chunk {
                previous,
                target: plan.target_pid,
                fronted_at,
                bound,
                activation_observed: true,
                calibrating,
            },
            admitted,
            &mut person_input,
            predictor,
        );
        // Without a predictor there is no calibration to rate-limit, but a
        // front whose unit was held back by the stand-in alone measured the
        // same thing. Only admitted brackets watch for the person's input
        // while they restore, so only they go on.
        if unmeasured
            && admitted
            && report.restore == RestoreStatus::Restored
            && interval <= bound
            && !person_input
        {
            report.restore_calibrated = true;
        }
        if (calibrating || unmeasured) && report.restore_calibrated && !went_on {
            went_on = true;
            second_front_due = true;
            report.waiting_out_slow_post = false;
            continue;
        }
        if stop.is_some() {
            report.stop = stop;
            break;
        }
        if matches!(report.restore, RestoreStatus::Failed { .. }) {
            if next_unit < plan.units {
                report.stop = Some(BracketStop::RestoreFailed);
            }
            break;
        }
        if let RestoreStatus::SkippedPerson { .. } = report.restore {
            // The person switched to another application while the target
            // was in front and was left there. Fronting the target again for
            // the next chunk would pull them back out of it, so the bracket
            // stops as it does for any input that is not ours.
            if next_unit < plan.units {
                report.stop = Some(BracketStop::Aborted(AbortDecision {
                    reason: AbortReason::UserSeizedControl,
                    stopped_action_index: next_unit,
                    detection_latency_ms: None,
                    platform_delivery_latency_ms: None,
                    sourced_input_kind: Some(SourcedInputKind::Hardware),
                    maximum_detection_latency_ms: plan.maximum_seize_detection_latency_ms,
                    queued_posts_cancelled: u32::try_from(plan.units - next_unit)
                        .unwrap_or(u32::MAX),
                }));
            }
            break;
        }
        if interval.saturating_sub(chunk_confirmation_wait_ms) > bound {
            // Past the bound with units still to post: stop, so the target is
            // not fronted again. Once every unit is posted the keystrokes have
            // landed, and the overrun is reported through the interval rather
            // than as a stop, which would refuse an action that took effect.
            if next_unit < plan.units {
                report.stop = Some(BracketStop::BoundExceeded);
            }
            break;
        }
        if calibrating {
            report.stop = Some(BracketStop::BoundExceeded);
            break;
        }
    }

    match &report.stop {
        Some(BracketStop::Aborted(abort))
            if matches!(abort.reason, AbortReason::UserSeizedControl) =>
        {
            estimator.with(UserIdleEstimator::clear_carry);
        }
        _ => {}
    }
    estimator.with(|estimator| {
        host.borrow_mut().finish_observation(
            &tap,
            estimator,
            marker.user_idle,
            marker.idle_read_at,
        );
    });
    // Nothing new starts from here, and the wait below is not the front's.
    if let Some(gate) = cutoff.as_deref() {
        gate.end_front();
    }
    let ended = MarkerSequenceEnd::after_restore(
        report.stop.is_some()
            || person_input
            || deferred_restore.is_some()
            || watcher.abort_decision().is_some(),
        report.restore,
    );
    // The wait for the marker's tail happens without the idle history's lock.
    let marked = finish_marker_sequence(&mut **host.borrow_mut(), &tap, marker, ended);
    estimator.with(|estimator| estimator.apply_marker(marked));
    BracketOutcome {
        report,
        person_input_during_fronting: person_input,
        deferred_restore,
    }
}

fn restore_measurement<H: FrontingBracketHost>(
    host: &RefCell<&mut H>,
    predictor: Option<&RestorePredictor>,
) -> Option<u64> {
    match predictor {
        Some(predictor) => predictor.maximum(),
        None => host.borrow_mut().measured_restore_latency_ms(),
    }
}

/// Finish a restore an admitted bracket deferred because a key may have been
/// held. `released` says whether settling the held input confirmed every
/// release. When it did, the restore decision runs as at any other chunk
/// end, waiting at most `wait_ms`. When it did not, nothing is requested,
/// since the previous application would receive the held key, and the
/// restore is reported failed, naming what is in front.
pub fn finish_deferred_restore<H: FrontingBracketHost>(
    host: &mut H,
    outcome: &mut BracketOutcome,
    released: bool,
    wait_ms: u64,
) {
    let Some(deferred) = outcome.deferred_restore.take() else {
        return;
    };
    if !released {
        outcome.report.restore = RestoreStatus::Failed {
            left_in_front: host.frontmost_pid(),
        };
        return;
    }
    let restore_at = host.now_ms();
    let restored = restore_after_front(
        host,
        deferred.previous,
        deferred.target,
        deferred.front_instant_ms,
        wait_ms,
    );
    remember_restore(
        host,
        restored.restore,
        restored.finished_at_ms.saturating_sub(restore_at),
    );
    outcome.person_input_during_fronting |= restored.person_input_during_fronting;
    outcome.report.longest_fronted_interval_ms = outcome.report.longest_fronted_interval_ms.max(
        restored
            .finished_at_ms
            .saturating_sub(deferred.front_instant_ms),
    );
    outcome.report.restore = restored.restore;
}

/// Use the observed bracket for one read, without posting a key or pointer event.
/// The observer heartbeat, idle gate, bound and restore are identical to keys.
pub fn run_fronting_read<H: FrontingBracketHost>(
    host: &mut H,
    estimator: &mut UserIdleEstimator,
    plan: BracketPlan,
    cancelled: &dyn Fn() -> bool,
    read: &mut dyn FnMut(),
) -> BracketReport {
    run_fronting_read_with(
        host,
        estimator,
        plan,
        FrontingAdmission::default(),
        cancelled,
        read,
    )
    .report
}

/// [`run_fronting_read`] under `admission`, with the same restore decision
/// as [`run_fronting_bracket_with`].
pub fn run_fronting_read_with<H: FrontingBracketHost>(
    host: &mut H,
    estimator: &mut UserIdleEstimator,
    plan: BracketPlan,
    admission: FrontingAdmission,
    cancelled: &dyn Fn() -> bool,
    read: &mut dyn FnMut(),
) -> BracketOutcome {
    run_fronting_read_with_predictor(host, estimator, plan, admission, cancelled, read, None)
}

pub(crate) fn run_fronting_read_with_predictor<'a, H: FrontingBracketHost>(
    host: &mut H,
    estimator: impl Into<BracketIdle<'a>>,
    mut plan: BracketPlan,
    admission: FrontingAdmission,
    cancelled: &dyn Fn() -> bool,
    read: &mut dyn FnMut(),
    predictor: Option<&RestorePredictor>,
) -> BracketOutcome {
    struct ReadingHost<'a, H> {
        host: &'a mut H,
        read: &'a mut dyn FnMut(),
    }
    impl<H: FrontingBracketHost> FrontingBracketHost for ReadingHost<'_, H> {
        type Tap = H::Tap;
        fn now_ms(&mut self) -> u64 {
            self.host.now_ms()
        }
        fn pause_ms(&mut self, ms: u64) {
            self.host.pause_ms(ms);
        }
        fn frontmost_pid(&mut self) -> Option<u32> {
            self.host.frontmost_pid()
        }
        fn request_front(&mut self, pid: u32, leave: super::MayAct) -> bool {
            self.host.request_front(pid, leave)
        }
        fn front_target(&mut self, pid: u32, stopped: &dyn Fn() -> bool) -> bool {
            self.host.front_target(pid, stopped)
        }
        fn return_to_previous(&mut self, previous: u32) -> bool {
            self.host.return_to_previous(previous)
        }
        fn begin_without_switch(&mut self, pid: u32) -> bool {
            self.host.begin_without_switch(pid)
        }
        fn request_front_fallback(&mut self, pid: u32) -> bool {
            self.host.request_front_fallback(pid)
        }
        fn front_attempt_finished(&mut self) {
            self.host.front_attempt_finished();
        }
        fn restore_front_attempt(
            &mut self,
            previous: u32,
            target: u32,
            since: u64,
            wait_ms: u64,
            activation_observed: bool,
        ) -> RestoreOutcome {
            self.host
                .restore_front_attempt(previous, target, since, wait_ms, activation_observed)
        }
        fn measured_restore_latency_ms(&mut self) -> Option<u64> {
            self.host.measured_restore_latency_ms()
        }
        fn record_restore_latency_ms(&mut self, milliseconds: u64) {
            self.host.record_restore_latency_ms(milliseconds);
        }
        fn our_pid(&self) -> i64 {
            self.host.our_pid()
        }
        fn create_tap(&mut self) -> Option<Self::Tap> {
            self.host.create_tap()
        }
        fn read_idle(&mut self) -> IdleReading {
            self.host.read_idle()
        }
        fn drain(&mut self, tap: &Self::Tap) -> Vec<SourcedInputEvent> {
            self.host.drain(tap)
        }
        fn post_heartbeat(&mut self) -> HeartbeatProbe {
            self.host.post_heartbeat()
        }
        fn observe_heartbeat(
            &mut self,
            tap: &Self::Tap,
            probe: HeartbeatProbe,
            watcher: &mut SeizeWatcher,
        ) -> HeartbeatObservation {
            self.host.observe_heartbeat(tap, probe, watcher)
        }
        fn post_unit(&mut self, _index: usize) -> Result<UnitPosted, SequencePostFailure> {
            (self.read)();
            Ok(UnitPosted::default())
        }
        // A picture unit posts no keys or clicks and holds nothing down. The
        // read starts only inside the bound, before the cutoff and before
        // cancellation; a hooked caller asks the cutoff again immediately
        // before acquiring pixels, ends its wait for them at the cutoff,
        // withholds any acquired after it, and keeps its fronting lock until
        // the read returns.
        fn post_observed_unit(
            &mut self,
            index: usize,
            observation: ObservedUnit<'_, Self::Tap>,
        ) -> Result<UnitPosted, SequencePostFailure> {
            if (observation.cancelled)()
                || observation.cutoff.is_some_and(CutoffGate::closed)
                || self.host.now_ms() >= observation.deadline_ms
            {
                return Err(SequencePostFailure {
                    posts_returned: 0,
                    refusal: crate::platform::ProcessEventRefusal::Cancelled,
                    held_state: HeldStateDisposition::NoneHeld,
                });
            }
            self.post_unit(index)
        }
        fn cutoff_gate(&mut self) -> Option<std::sync::Arc<CutoffGate>> {
            self.host.cutoff_gate()
        }
        fn unit_checks_cutoff(&self) -> bool {
            true
        }
        // Forwarded, not left to the default: the default reports no input,
        // which would restore over a person's own switch.
        fn hardware_input_snapshot(&mut self) -> Option<HardwareInputSnapshot> {
            self.host.hardware_input_snapshot()
        }
        fn marker_tail_evidence(&mut self, tap: &Self::Tap) -> Option<MarkerTailEvidence> {
            self.host.marker_tail_evidence(tap)
        }
        fn observer_evidence(&mut self, tap: &Self::Tap) -> Option<MarkerTailEvidence> {
            self.host.observer_evidence(tap)
        }
        fn prepare_second_front(&mut self) -> bool {
            self.host.prepare_second_front()
        }
    }
    plan.units = 1;
    run_fronting_bracket_with_predictor(
        &mut ReadingHost { host, read },
        estimator,
        plan,
        admission,
        cancelled,
        predictor,
    )
}

/// One chunk's front, as its restore needs it.
struct Chunk {
    previous: u32,
    target: u32,
    fronted_at: u64,
    bound: u64,
    activation_observed: bool,
    calibrating: bool,
}

/// Put the previous application back and record how long the target was in
/// front. Returns that interval.
///
/// When `admitted`, the shared restore decision runs first and may leave the
/// person in an application they switched to; hardware input seen since the
/// front is recorded in `person_input` either way.
fn restore<H: FrontingBracketHost>(
    host: &RefCell<&mut H>,
    report: &mut BracketReport,
    chunk: Chunk,
    admitted: bool,
    person_input: &mut bool,
    predictor: Option<&RestorePredictor>,
) -> u64 {
    let Chunk {
        previous,
        target,
        fronted_at,
        bound,
        activation_observed,
        calibrating,
    } = chunk;
    if previous == target {
        report.restore = RestoreStatus::NotNeeded;
        let now = host.borrow_mut().now_ms();
        let interval = now.saturating_sub(fronted_at);
        report.longest_fronted_interval_ms = report.longest_fronted_interval_ms.max(interval);
        return interval;
    }
    let restore_at = host.borrow_mut().now_ms();
    if admitted || !activation_observed {
        let outcome = host.borrow_mut().restore_front_attempt(
            previous,
            target,
            fronted_at,
            bound,
            activation_observed,
        );
        *person_input |= outcome.person_input_during_fronting;
        if !matches!(outcome.restore, RestoreStatus::SkippedPerson { .. }) {
            report.slowest_restore_ms = report
                .slowest_restore_ms
                .max(outcome.finished_at_ms.saturating_sub(restore_at));
        }
        let interval = outcome.finished_at_ms.saturating_sub(fronted_at);
        // The sample is the restore's own cost as the side that ran it timed
        // it, not the time this thread spent reaching the decision.
        let sample = outcome.restore_ms;
        if let Some(predictor) = predictor {
            match outcome.restore {
                RestoreStatus::Restored => {
                    let calibrated =
                        calibrating && activation_observed && interval <= bound && !*person_input;
                    report.restore_calibrated |= calibrated;
                    if let Some(sample) = sample {
                        predictor.record(sample, calibrated.then_some(bound), Instant::now());
                    }
                }
                // As for the in-memory history: a failed wait is only a lower
                // bound on the restore's cost, so it counts as at least the
                // full cleanup allowance and can never shrink the reserve.
                RestoreStatus::Failed { .. } => {
                    predictor.record(
                        sample.unwrap_or(0).max(RESTORE_WAIT_MS),
                        None,
                        Instant::now(),
                    );
                }
                RestoreStatus::NotNeeded | RestoreStatus::SkippedPerson { .. } => {}
            }
        } else if let Some(sample) = sample {
            remember_restore(*host.borrow_mut(), outcome.restore, sample);
        } else if matches!(outcome.restore, RestoreStatus::Failed { .. }) {
            remember_restore(*host.borrow_mut(), outcome.restore, RESTORE_WAIT_MS);
        }
        report.longest_fronted_interval_ms = report.longest_fronted_interval_ms.max(interval);
        report.restore = outcome.restore;
        return interval;
    }
    // A failed request is not given up on at once: the previous application
    // being left behind the target is the failure this exists to prevent, so
    // the whole bound is spent trying before it is reported.
    let _ = host.borrow_mut().return_to_previous(previous);
    let restored = await_front(host, previous, restore_at, bound);
    let now = host.borrow_mut().now_ms();
    report.slowest_restore_ms = report
        .slowest_restore_ms
        .max(now.saturating_sub(restore_at));
    let interval = now.saturating_sub(fronted_at);
    report.longest_fronted_interval_ms = report.longest_fronted_interval_ms.max(interval);
    report.restore = if restored {
        RestoreStatus::Restored
    } else {
        RestoreStatus::Failed {
            left_in_front: host.borrow_mut().frontmost_pid(),
        }
    };
    remember_restore(
        *host.borrow_mut(),
        report.restore,
        now.saturating_sub(restore_at),
    );
    interval
}

/// A failed wait is only a lower bound on restore cost, not evidence of a
/// fast restore. Reserve at least the normal cleanup allowance after one.
fn remember_restore<H: FrontingBracketHost>(host: &mut H, status: RestoreStatus, elapsed: u64) {
    match status {
        RestoreStatus::Restored => host.record_restore_latency_ms(elapsed),
        RestoreStatus::Failed { .. } => {
            host.record_restore_latency_ms(elapsed.max(RESTORE_WAIT_MS));
        }
        RestoreStatus::NotNeeded | RestoreStatus::SkippedPerson { .. } => {}
    }
}

#[cfg(test)]
mod tests;
