//! X11 keyboard actuation under the caller's front, with a conditional
//! restore of the previous window.
//!
//! Each new down takes a server grab; consecutive matching ups need no new
//! accessibility proof and stay on that grab. The XID focus and event history
//! bind the target. Screen extents are matched to the receiving X client's
//! geometry before the grab because the app may need its own X round trip.
//! The sensitive-field floor runs immediately before the grab; under the grab
//! we check X geometry and drain accessibility events without querying the app.
//! The drain refuses a state change, legacy Focus, Qt activation, a role, name,
//! parent or attributes property change, new attributes on the field or its
//! ancestry, and new children on any node read by the pre-grab focus checks.
//! Before a down is written, with the input observer held, the bus is fenced
//! once more and any watched signal since the drain withholds the key. A
//! signal the bus routes after that last reply is unseen.
//! The extents are read once, before the first grab, and the per-down event
//! window opens later, so a re-layout inside an unchanged window between the
//! pre-grab extents and the post may go unnoticed even when the app announces
//! it, as long as the X geometry stays the same.
//! Qt applications must announce real focus changes; a focus change Qt does not announce between the anchoring event and the post is bounded only by the X-side window checks.
//! A server grab does not stop app-side widget changes caused by events that
//! the app queued before the grab, nor X input processing. A focus window with
//! a mapped child withholds the current down, because the pointer could select
//! where normal delivery starts. Person input can also activate a passive grab
//! after the last grab probe, changing routing before the write.
//! Matching ups are best-effort on the retained wire, not bound to the
//! recipient of the down.
//!
//! On the fronted route no new down is committed after +950 ms; its write
//! completes within the 1 s I/O bound or can time out. A matching up may
//! still post after the cutoff. The pre-down and held-input deadlines bound
//! checks and I/O, not wall-clock grab time if the worker is stalled. Cleanup
//! attempts releases and a checked ungrab, closing the armed wire if ungrab
//! cannot be confirmed. Nothing paces or sleeps under the grab. A later
//! refusal withholds the current down, not earlier taps or a modifier prefix;
//! release of earlier held keys may be unconfirmed.
//! The restore request deadline bounds when a restore may be requested, not
//! whether one happens: the restore declines on person input, on input this
//! front may still hold, when the active window is no longer the target, or
//! when the observer cannot read the route, and a broken observer can only
//! report what is in front.

use std::sync::Arc;
use std::time::{Duration, Instant};

use cerebellum_linux::{atspi::FocusHistory, x11};

use crate::dispatch::{
    idle_gate, BracketOutcome, BracketReport, BracketStop, CutoffGate, HardwareInputSnapshot,
    HeartbeatMarker, HeartbeatObservation, HeartbeatProbe, RestoreOutcome, RestoreStatus,
    SeizeWatcher, SourcedInputEvent,
};
use crate::platform::process_event::{PostCallFailure, ProcessEventRefusal, SequencePostFailure};
use crate::platform::{
    DispatchResult, EffectStatus, FrontedDispatchHooks, FrontingRestoreHost, FrontingSession,
    HeldStateDisposition, IdleReading, ProcessGrant,
};

use super::super::{actions::FocusProofError, ClassifiedFocus};
use super::{
    active, ancestors, keyboard, read_active_window, Sample, Seat, SeatGuard, WindowRecord, FOCUS,
    PERSON, UNAVAILABLE,
};

mod estimate;
mod focus;
mod late;
pub(super) use estimate::TypingCosts;
pub use late::{LateRestore, LateRestoreStatus, X11RestoreDecision, HANDED_OFF_REMEDY};

const FRONT_WAIT: Duration = Duration::from_millis(200);
const SETTLE: Duration = Duration::from_millis(200);
const RESTORE_WAIT: Duration = Duration::from_millis(200);
const POLL: Duration = Duration::from_millis(2);
const GRAB_LIMIT: Duration = Duration::from_millis(75);
// Qt needs a full focus tree scan with X still free. Bound the total scan and
// field proof separately so the scan does not spend the server-grab budget.
const PRE_GRAB_PROOF_LIMIT: Duration = Duration::from_millis(200);
const HELD_INPUT_LIMIT: Duration = Duration::from_millis(600);
const SUBSCRIBE_LIMIT: Duration = Duration::from_millis(50);
// Cap each app reply separately from the entire pre-grab floor so a busy
// app can finish its X work before we try again.
const APP_REPLY_LIMIT: Duration = Duration::from_millis(8);
const APP_BUSY_RETRIES: usize = 3;

pub type EpochCheck = Arc<dyn Fn() -> Result<(), &'static str> + Send + Sync>;

pub fn failure(
    reason: &str,
    posts_returned: u64,
    held_state: HeldStateDisposition,
) -> SequencePostFailure {
    SequencePostFailure {
        posts_returned,
        refusal: if reason == "cancelled" {
            ProcessEventRefusal::Cancelled
        } else {
            ProcessEventRefusal::WindowServerUnreadable {
                reason: reason.to_owned(),
            }
        },
        held_state,
    }
}

pub fn observe_idle(seat: &Seat) -> Result<Sample, &'static str> {
    let _operation = x11::operation_scope();
    let started = Instant::now();
    seat.marker()?;
    if started.elapsed() > Duration::from_millis(crate::dispatch::OBSERVER_HEARTBEAT_BOUND_MS) {
        return Err(UNAVAILABLE);
    }
    let sample = seat.sample()?;
    let idle = seat
        .idle
        .lock()
        .map_err(|_| UNAVAILABLE)?
        .user_idle(sample.idle(), Instant::now());
    idle_gate(idle).map_err(|_| "user_idle_below_threshold")?;
    Ok(sample)
}

pub struct Target<'a> {
    pub seat: &'a Arc<Seat>,
    pub grant: &'a ProcessGrant,
    pub window: Arc<WindowRecord>,
    pub epoch: EpochCheck,
    none_sequence: Arc<std::sync::OnceLock<u64>>,
}

impl<'a> Target<'a> {
    pub fn new(
        seat: &'a Arc<Seat>,
        grant: &'a ProcessGrant,
        window: Arc<WindowRecord>,
        epoch: EpochCheck,
    ) -> Self {
        Self {
            seat,
            grant,
            window,
            epoch,
            none_sequence: Arc::default(),
        }
    }

    pub(in crate::platform::linux) fn check(&self) -> Result<(), &'static str> {
        (self.epoch)()?;
        self.window.current().then_some(()).ok_or("stale_reference")
    }

    pub(in crate::platform::linux) fn active(&self) -> Result<bool, &'static str> {
        let _operation = x11::operation_scope();
        super::active_from_read(
            &self.seat.connection,
            self.window.id,
            self.grant,
            self.read_active()?,
        )
    }

    fn read_active(&self) -> Result<Option<u32>, &'static str> {
        read_active_window(&self.seat.connection, Some(&self.none_sequence))
            .map(|(active, _)| active)
            .map_err(|_| FOCUS)
    }

    pub(in crate::platform::linux) fn require_active(&self) -> Result<(), &'static str> {
        self.active()?.then_some(()).ok_or(FOCUS)
    }
}

struct Held<'a> {
    seat: &'a Seat,
    keys: Vec<u8>,
    deadline: Option<Instant>,
}

impl Held<'_> {
    fn release(&mut self) -> HeldStateDisposition {
        if self.keys.is_empty() {
            return HeldStateDisposition::NoneHeld;
        }
        let mut posts_returned = 0;
        for code in self.keys.iter().rev() {
            let result = if self.deadline.is_some_and(|end| Instant::now() >= end) {
                // A down may have reached the server. Its matching up is
                // best-effort on this retained wire, not recipient-bound.
                let _emergency = x11::tight_scope();
                self.seat.connection.post_key(*code, false).map(|_| ())
            } else {
                let _release = cleanup_scope(self.deadline);
                self.seat.release_key(*code)
            };
            if result.is_ok() {
                posts_returned += 1;
            }
        }
        // The compositor or post receipt cannot attest that all devices are
        // up. This is server state, not evidence a window consumed a release.
        let released = self.deadline.is_none_or(|end| Instant::now() < end) && {
            let _verify = self
                .deadline
                .map_or_else(x11::operation_scope, x11::bracket_scope);
            self.seat.keys_confirmed_up(&self.keys)
        };
        self.keys.clear();
        if released {
            HeldStateDisposition::Released { posts_returned }
        } else {
            HeldStateDisposition::Unknown
        }
    }
}

pub(super) fn cleanup_scope(deadline: Option<Instant>) -> x11::IoScope {
    match deadline {
        Some(end) if Instant::now() >= end => x11::tight_scope(),
        Some(end) => x11::bracket_scope(end),
        None => x11::operation_scope(),
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

fn require_held(keys: &[u8], code: u8) -> Result<(), &'static str> {
    keys.contains(&code).then_some(()).ok_or(keyboard::MAP)
}

type KeyboardFloor<'a> = dyn Fn(
        &Target<'_>,
        Option<Instant>,
        Option<&FocusHistory>,
    ) -> Result<ClassifiedFocus<'a>, &'static str>
    + 'a;

pub struct Typing<'a> {
    pub plan: &'a keyboard::Plan,
    pub interval: Duration,
    pub floor: &'a KeyboardFloor<'a>,
    pub subscribe: &'a dyn Fn(Instant) -> Option<FocusHistory>,
    pub requires_focus_anchor: bool,
    /// When set, end new posts this far ahead of the restore request deadline.
    pub restore_request_reserve: Option<Duration>,
}

pub fn type_active(
    target: &Target<'_>,
    typing: &Typing<'_>,
    stopped: &dyn Fn() -> bool,
) -> Result<DispatchResult, SequencePostFailure> {
    let mut report = report(None);
    run_posts(target, typing, stopped, None, None, &mut report)?;
    Ok(DispatchResult {
        accepted_by_platform: report.posts_returned != 0,
        effect_status: EffectStatus::EffectIndeterminate,
        unreadable_subtrees: 0,
        delivery_posts_returned: report.posts_returned,
        delivery_generation_verifications: report.generation_verifications,
    })
}

fn run_posts(
    target: &Target<'_>,
    typing: &Typing<'_>,
    stopped: &dyn Fn() -> bool,
    cutoff: Option<&CutoffGate>,
    mut events: Option<FocusHistory>,
    report: &mut BracketReport,
) -> Result<(), SequencePostFailure> {
    let front_held_deadline = cutoff.and_then(CutoffGate::deadline);
    let mut held = Held {
        seat: target.seat,
        keys: Vec::new(),
        deadline: front_held_deadline,
    };
    let stop = || stopped() || cutoff.is_some_and(CutoffGate::closed);
    let input_cutoff = || {
        #[cfg(feature = "test-support")]
        target
            .seat
            .restore_checkpoint(super::restore_fixture::Checkpoint::InputCutoff);
        "fronting_bound_exceeded"
    };
    let check = || {
        if stopped() {
            Err("cancelled")
        } else if stop() {
            Err(input_cutoff())
        } else {
            Ok(())
        }
    };
    let after_x_read = |result: Result<(), &'static str>| {
        if result.is_err() {
            check()?;
        }
        result
    };
    let mut uncertain_post = false;
    let mut cleaned = None;
    let mut pivot = super::KeyboardPivot::default();
    let deadline = cutoff.and_then(CutoffGate::reserve_start);
    let first_began = Instant::now();
    let result = (|| {
        if typing.plan.units().next().is_none() {
            return Ok(());
        }
        let (history, classified) = {
            let _scope = deadline.map_or_else(x11::operation_scope, x11::bracket_scope);
            check()?;
            let history = target.seat.watch_keyboard_focus(target.window.id)?;
            let classification_began = Instant::now();
            if events.is_none() && cutoff.is_none() {
                events = (typing.subscribe)(classification_began + SUBSCRIBE_LIMIT);
            }
            {
                let events = events.as_mut().ok_or(focus::UNREADABLE)?;
                let fence = Instant::now() + SUBSCRIBE_LIMIT;
                cerebellum_linux::atspi::bounded(
                    deadline.map_or(fence, |limit| fence.min(limit)),
                    async {
                        if typing.requires_focus_anchor {
                            // Qt uses the latest event as the recipient anchor.
                            events.fence().await
                        } else {
                            // Discard fronting events before taking the snapshot
                            // used by toolkits that report exactly one focused object.
                            events.begin_classification().await
                        }
                    },
                )
                .map_err(|_| focus::UNREADABLE)?;
            }
            #[cfg(feature = "desk-probe")]
            let _reading = cerebellum_linux::desk_trace::phase(
                "keyboard",
                "AT-SPI focus with both X input-focus checks",
            );
            let classified = (typing.floor)(target, deadline, events.as_ref());
            // Report the cutoff or a focus change before an incomplete read.
            check()?;
            target.seat.require_unchanged_focus(history)?;
            (history, classified?)
        };
        let window = {
            let _scope = deadline.map_or_else(x11::operation_scope, x11::bracket_scope);
            check()?;
            // Screen extents can ask X for coordinates. Read them outside the
            // grab, then check the same X geometry under every unit's grab.
            desk_step!("keyboard", "pre-grab window snapshot", {
                let extents_deadline = (Instant::now() + GRAB_LIMIT).min(x11::operation_deadline());
                let extents = classified.extents_before_grab(extents_deadline);
                check()?;
                focus::WindowSnapshot::read(target, extents?)
            })?
        };
        if cutoff.is_some() && events.is_some() {
            target
                .seat
                .typing_costs
                .lock()
                .map_err(|_| UNAVAILABLE)?
                .record_classification(first_began);
        }
        for (index, unit) in typing.plan.units().enumerate() {
            let began = Instant::now();
            if index != 0 {
                let _front = deadline.map(x11::bracket_scope);
                #[cfg(feature = "desk-probe")]
                let _pacing = cerebellum_linux::desk_trace::phase("keyboard", "inter-key pacing");
                let since = Instant::now();
                while since.elapsed() < typing.interval {
                    check()?;
                    typing.plan.sample().unchanged(target.seat.sample()?)?;
                    std::thread::sleep(POLL.min(typing.interval.saturating_sub(since.elapsed())));
                }
            }
            let work_began = if index == 0 && events.is_none() {
                first_began
            } else {
                Instant::now()
            };
            let x = &target.seat.connection;
            // The grab budget sets the I/O deadline for pre-down checks.
            // The held-input budget spans every grab and retry in the chord.
            held.deadline = front_held_deadline.or_else(|| Some(Instant::now() + HELD_INPUT_LIMIT));
            let admission = deadline.or(held.deadline);
            let mut unit_route = None;
            let mut attempt = |steps: &[keyboard::Step],
                               first_in_unit: bool,
                               retry: bool|
             -> Result<(), FocusProofError> {
                let check_before_grab = || {
                    check()
                        .and_then(|()| {
                            if held.deadline.is_some_and(|end| Instant::now() >= end) {
                                Err("fronting_bound_exceeded")
                            } else {
                                Ok(())
                            }
                        })
                        .map_err(|reason| match reason {
                            "fronting_bound_exceeded" if retry => focus::UNREADABLE,
                            _ => reason,
                        })
                };
                let (grab, grab_deadline, reads) = {
                    let _scope = admission.map_or_else(x11::operation_scope, x11::bracket_scope);
                    check_before_grab()?;
                    {
                        let _read = held.deadline.map(x11::read_cleanup_scope);
                        after_x_read(target.check())?;
                        after_x_read(target.require_active())?;
                        after_x_read(target.seat.require_unchanged_focus(history))?;
                    }
                    check_before_grab()?;
                    if let Some(end) = deadline.filter(|_| first_in_unit) {
                        let now = Instant::now();
                        let reserve = target
                            .seat
                            .typing_costs
                            .lock()
                            .map_err(|_| UNAVAILABLE)?
                            .unit_reserve(events.is_some(), index == 0, now);
                        if end.saturating_duration_since(now) < reserve {
                            let reason = if retry {
                                focus::UNREADABLE
                            } else {
                                input_cutoff()
                            };
                            return Err(reason.into());
                        }
                    }
                    let proof_end =
                        (Instant::now() + PRE_GRAB_PROOF_LIMIT).min(x11::operation_deadline());
                    let events = events.as_mut().ok_or(focus::UNREADABLE)?;
                    let verified = (|| {
                        // Watch across the entire proof, including the slow uniqueness walk.
                        cerebellum_linux::atspi::bounded(proof_end, events.begin_keyboard_floor())
                            .map_err(|_| focus::UNREADABLE)?;
                        classified.verify_peer_set(proof_end, APP_REPLY_LIMIT)?;
                        // Each attempt follows confirmation of the previous grab's release.
                        // The final GetState reply from the same app is also the toolkit
                        // round trip after the preceding XTEST posts, if there were any.
                        classified.verify_floor(events, proof_end, APP_REPLY_LIMIT)
                    })();
                    check_before_grab()?;
                    let (reads, last_reply) = verified?;
                    let end = Instant::now() + GRAB_LIMIT;
                    let grab_deadline = admission.map_or(end, |limit| end.min(limit));
                    let _grab_io = x11::bracket_scope(grab_deadline);
                    let grab =
                        desk_step!("keyboard", "take X11 server grab", x.grab_keyboard_server());
                    #[cfg(feature = "desk-probe")]
                    let grab = cerebellum_linux::desk_trace::Step::at(
                        "keyboard",
                        "last AT-SPI state reply to X11 server grab",
                        last_reply,
                    )
                    .result(grab);
                    #[cfg(not(feature = "desk-probe"))]
                    let _ = last_reply;
                    let grab = grab.map_err(|_| UNAVAILABLE)?;
                    (grab, grab_deadline, reads)
                };
                #[cfg(feature = "desk-probe")]
                let hold = cerebellum_linux::desk_trace::phase("keyboard", "hold X11 server grab");
                let step_result = (|| -> Result<_, FocusProofError> {
                    let route = {
                        let _unit = x11::bracket_scope(grab_deadline);
                        let _read = held.deadline.map(x11::read_cleanup_scope);
                        after_x_read(target.require_active())?;
                        let route = desk_step!(
                            "keyboard",
                            "under-grab X keyboard delivery path",
                            focus::DeliveryPath::read(target)
                        )?;
                        if unit_route.as_ref().is_some_and(|initial| initial != &route) {
                            return Err(FOCUS.into());
                        }
                        after_x_read(window.require_unchanged(target))?;
                        route
                    };
                    let devices = target.seat.keyboards()?;
                    for &step in steps {
                        let down = step.down();
                        let code = step.code();
                        if down {
                            let _unit = x11::bracket_scope(grab_deadline);
                            check()?;
                            if Instant::now() >= grab_deadline {
                                return Err(focus::UNREADABLE.into());
                            }
                            {
                                let _read = held.deadline.map(x11::read_cleanup_scope);
                                after_x_read(target.check())?;
                                after_x_read(desk_step!(
                                    "keyboard",
                                    "under-grab active keyboard routing probes",
                                    grab.probe_active_keyboard(target.window.id, devices)
                                        .map_err(|_| focus::GRABBED)
                                ))?;
                                after_x_read(typing.plan.check(
                                    target.seat,
                                    step,
                                    report.posts_returned != 0,
                                ))?;
                                let suffix = if first_in_unit { &unit[1..] } else { &[] };
                                after_x_read(desk_step!(
                                    "keyboard",
                                    "under-grab passive keyboard routing probes",
                                    {
                                        let result =
                                            route.probe_passive_down(&grab, devices, step, suffix);
                                        #[cfg(feature = "desk-probe")]
                                        if result.is_ok() {
                                            cerebellum_linux::desk_trace::point_at(
                                                "keyboard",
                                                "last grab probe complete",
                                                Instant::now(),
                                            );
                                        }
                                        result
                                    }
                                ))?;
                                after_x_read(target.seat.require_unchanged_focus(history))?;
                            }
                            after_x_read(desk_step!(
                                "keyboard",
                                "re-read X keyboard delivery path before post",
                                route.check(x)
                            ))?;
                            after_x_read(typing.plan.sample().unchanged(target.seat.sample()?))?;
                            // An app that silently changes its own focused field into a password or payment field in the few milliseconds between the pre-grab check and the key, without announcing the change over accessibility, receives the key. Only the app itself, or a same-user program driving it, can do this; the person's own input is watched throughout.
                            let verified = classified.verify_announced_floor(
                                events.as_mut().ok_or(focus::UNREADABLE)?,
                                &reads,
                                grab_deadline,
                            );
                            check()?;
                            verified?;
                            if Instant::now() >= grab_deadline {
                                return Err(focus::UNREADABLE.into());
                            }
                            // Admission only. The final callback checks the
                            // input cutoff again and commits the down there.
                            if cutoff.is_some_and(CutoffGate::closed) {
                                return Err("fronting_bound_exceeded".into());
                            }
                            report.generation_verifications += 1;
                            #[cfg(feature = "test-support")]
                            target.seat.restore_checkpoint(
                                super::restore_fixture::Checkpoint::DownAdmitted,
                            );
                            if held.deadline.is_some_and(|end| Instant::now() >= end) {
                                // Not added to `held.keys`: cleanup only
                                // releases keys this action may hold down.
                                return Err("fronting_bound_exceeded".into());
                            }
                            held.keys.push(code);
                        } else {
                            require_held(&held.keys, code)?;
                        }
                        if held.deadline.is_some_and(|end| Instant::now() >= end) {
                            // Cleanup can still attempt the up, but cannot confirm it.
                            return Err("fronting_bound_exceeded".into());
                        }
                        // The write and paired ups use the held-input I/O
                        // deadline, not the pre-down deadline. A paired up
                        // stays on the retained wire; its recipient is not
                        // proved to be the same as the down's.
                        let _posted =
                            x11::bracket_scope(front_held_deadline.unwrap_or(grab_deadline));
                        // With the observer held, resample announced changes
                        // and check the cutoff at commit, not at socket write.
                        // Signals after the reply can still go unseen, and a
                        // committed write can run after the cutoff. Matching
                        // ups need neither check.
                        let last_check = || -> Result<(), &'static str> {
                            if !down {
                                return Ok(());
                            }
                            let events = events.as_mut().ok_or(focus::UNREADABLE)?;
                            let fenced =
                                classified.require_no_late_floor_change(events, grab_deadline);
                            check()?;
                            fenced?;
                            if Instant::now() >= grab_deadline {
                                return Err(focus::UNREADABLE);
                            }
                            // Last, because this commits the post on the gate.
                            if cutoff.is_some_and(|gate| !gate.begin_post(true)) {
                                return Err("fronting_bound_exceeded");
                            }
                            Ok(())
                        };
                        let mut routed = Ok(());
                        let posted = typing
                            .plan
                            .post(target.seat, step, &mut pivot, last_check, || {
                                routed = desk_step!(
                                    "keyboard",
                                    "re-read X keyboard delivery path after post",
                                    route.check(x)
                                );
                            })
                            .map_err(|_| {
                                uncertain_post = true;
                                UNAVAILABLE
                            })?;
                        let observed = match posted {
                            super::KeyPost::Withheld(reason) => {
                                // Nothing was sent, so this down holds no key.
                                held.keys.pop();
                                return Err(reason.into());
                            }
                            super::KeyPost::Sent(observed) => observed,
                        };
                        report.posts_returned += 1;
                        if routed.is_err() {
                            uncertain_post = true;
                        }
                        if !down {
                            #[cfg(feature = "desk-probe")]
                            let _all_up = cerebellum_linux::desk_trace::phase(
                                "keyboard",
                                "query all-device key release confirmation",
                            );
                            if !target.seat.keys_confirmed_up(&[code]) {
                                return Err("held_input_unconfirmed".into());
                            }
                            held.keys.retain(|&held| held != code);
                        }
                        if held.keys.is_empty() {
                            if let Some(gate) = cutoff {
                                gate.all_released();
                            }
                        }
                        routed?;
                        observed?;
                        #[cfg(feature = "desk-probe")]
                        let _sample = cerebellum_linux::desk_trace::phase(
                            "keyboard",
                            "check seat sample after confirmed post",
                        );
                        typing.plan.sample().unchanged(target.seat.sample()?)?;
                        if !down {
                            check()?;
                        }
                    }
                    let _posted = x11::bracket_scope(front_held_deadline.unwrap_or(grab_deadline));
                    x.check().map_err(|_| UNAVAILABLE)?;
                    Ok(route)
                })();
                if matches!(step_result, Err(FocusProofError::Refused(_))) && !held.keys.is_empty()
                {
                    cleaned = Some(held.release());
                }
                // After a timeout, confirm ungrab outside the expired read scope.
                desk_step!("keyboard", "release X11 server grab", grab.finish())
                    .map_err(|_| UNAVAILABLE)?;
                #[cfg(feature = "desk-probe")]
                drop(hold);
                unit_route = Some(step_result?);
                Ok(())
            };
            let mut remaining = unit;
            let mut retry_cost = Duration::ZERO;
            while let [down, rest @ ..] = remaining {
                debug_assert!(down.down());
                let length = 1 + rest
                    .iter()
                    .position(|step| step.down())
                    .unwrap_or(rest.len());
                let (steps, next) = remaining.split_at(length);
                for retries in 0..=APP_BUSY_RETRIES {
                    let attempt_began = Instant::now();
                    match attempt(steps, remaining.len() == unit.len(), retries != 0) {
                        Ok(()) => break,
                        Err(FocusProofError::Refused(reason)) => return Err(reason),
                        Err(FocusProofError::AppBusy) => {
                            #[cfg(feature = "desk-probe")]
                            cerebellum_linux::desk_trace::note(
                                "keyboard",
                                "app reply timed out before X11 grab",
                                format_args!(
                                    "unit={index}; step={}; attempt={}; elapsed={:?}",
                                    unit.len() - remaining.len(),
                                    retries + 1,
                                    attempt_began.elapsed()
                                ),
                            );
                            if stopped() {
                                return Err("cancelled");
                            }
                            if retries == APP_BUSY_RETRIES || stop() {
                                return Err(focus::UNREADABLE);
                            }
                            // Give the app a round trip while X is free. Keep
                            // the same input ledger and retry the unposted down.
                            let end = Instant::now() + GRAB_LIMIT;
                            let ready_by = admission.map_or(end, |limit| end.min(limit));
                            classified.await_app_reply(ready_by)?;
                            retry_cost += attempt_began.elapsed();
                        }
                    }
                }
                remaining = next;
            }
            debug_assert!(held.keys.is_empty(), "a typing unit must release every key");
            if cutoff.is_some() {
                let work_ended = Instant::now();
                let measured_began = work_began + retry_cost;
                #[cfg(feature = "desk-probe")]
                cerebellum_linux::desk_trace::note(
                    "keyboard",
                    "typing unit work sample",
                    format_args!(
                        "{:?}; index={index}; retry_work={retry_cost:?}",
                        work_ended.duration_since(measured_began)
                    ),
                );
                target
                    .seat
                    .typing_costs
                    .lock()
                    .map_err(|_| UNAVAILABLE)?
                    .record_unit(measured_began, work_ended, events.is_some(), index == 0);
            }
            report.units_posted += 1;
            report.slowest_unit_ms = report
                .slowest_unit_ms
                .max(began.elapsed().as_millis() as u64);
        }
        Ok(())
    })();
    result.map_err(|reason| {
        #[cfg(feature = "desk-probe")]
        let _release =
            cerebellum_linux::desk_trace::phase("keyboard", "cleanup release and confirmation");
        let released = cleaned.unwrap_or_else(|| held.release());
        if released != HeldStateDisposition::Unknown {
            if let Some(gate) = cutoff {
                gate.all_released();
            }
        }
        let mut failure = failure(reason, report.posts_returned, released);
        if uncertain_post {
            failure.refusal = ProcessEventRefusal::PostCallFailed(PostCallFailure::new(reason));
        }
        failure
    })
}

pub enum Work<'a> {
    Type(Typing<'a>),
    Read(&'a mut dyn FnMut()),
    Pointer(super::super::pointer::Posting<'a>),
}

pub fn run(
    target: Target<'_>,
    stack: &[u32],
    maximum_interval_ms: u64,
    stopped: &dyn Fn() -> bool,
    hooks: &mut dyn FrontedDispatchHooks,
    work: Work<'_>,
) -> BracketReport {
    let x = &target.seat.connection;
    let mut output = report(None);
    let mut person = false;
    let keyboard = matches!(&work, Work::Type(_));
    let outcome = (|| -> Result<(), &'static str> {
        let precheck = x11::operation_scope();
        #[cfg(feature = "desk-probe")]
        let preflight = keyboard.then(|| {
            cerebellum_linux::desk_trace::phase(
                "bracket",
                "preflight through previous window and idle checks",
            )
        });
        let sample = observe_idle(target.seat)?;
        target.check()?;
        if target.active()? {
            drop(precheck);
            // Focus may have moved back while the caller waited on the seat.
            #[cfg(feature = "desk-probe")]
            drop(preflight);
            #[cfg(feature = "desk-probe")]
            if keyboard {
                cerebellum_linux::desk_trace::note(
                    "bracket",
                    "effective cutoffs",
                    format_args!(
                        "target already active when the bracket began; no fronting cutoff applied",
                    ),
                );
            }
            perform(&target, work, stopped, None, None, &mut output);
            return Ok(());
        }
        let old = target.read_active()?;
        let previous_id = match old {
            Some(id) => Some(id),
            None => focused_client(&target, stack)?,
        };
        let previous = previous_id.map(|id| target.seat.record(id)).transpose()?;
        let above_id = stack
            .iter()
            .position(|id| *id == target.window.id)
            .and_then(|index| stack.get(index + 1).copied());
        let above = above_id
            .filter(|id| Some(*id) != previous_id)
            .map(|id| target.seat.record(id))
            .transpose()?;
        let previous_pid = previous_id
            .map(|id| x.owner_pid(id).ok().flatten().ok_or(FOCUS))
            .transpose()?;
        output.previous_frontmost = previous_pid;
        target.check()?;
        if target.read_active()? != old || x.client_stack().map_err(|_| FOCUS)? != stack {
            return Err(FOCUS);
        }
        if target.seat.sample()?.inputs != sample.inputs {
            return Err(PERSON);
        }
        drop(precheck);
        #[cfg(feature = "desk-probe")]
        drop(preflight);
        let mut restore_request_reserve = None;
        let events = if let Work::Type(typing) = &work {
            restore_request_reserve = typing.restore_request_reserve;
            let units = typing.plan.units().len();
            if units == 0 {
                return Ok(());
            }
            let mut events =
                (typing.subscribe)(Instant::now() + SUBSCRIBE_LIMIT).ok_or(focus::UNREADABLE)?;
            if typing.requires_focus_anchor {
                cerebellum_linux::atspi::bounded(
                    Instant::now() + SUBSCRIBE_LIMIT,
                    events.begin_fronting(),
                )
                .map_err(|_| focus::UNREADABLE)?;
            }
            let capacity = target
                .seat
                .typing_costs
                .lock()
                .map_err(|_| UNAVAILABLE)?
                .capacity(
                    maximum_interval_ms,
                    typing.interval,
                    true,
                    restore_request_reserve.unwrap_or_default(),
                    Instant::now(),
                );
            #[cfg(feature = "desk-probe")]
            cerebellum_linux::desk_trace::note(
                "bracket",
                "typing capacity estimate",
                format_args!("{capacity} units in {maximum_interval_ms} ms; requested={units}; confirmed_focus_history=true"),
            );
            if units as u64 > capacity {
                output.stop = Some(BracketStop::BoundExceeded);
                return Ok(());
            }
            Some(events)
        } else {
            None
        };
        let cutoff = Arc::new(CutoffGate::new());
        let origin = Instant::now();
        let bound = Duration::from_millis(maximum_interval_ms);
        let bound_end = origin + bound;
        let settle_end = origin + FRONT_WAIT + SETTLE;
        let (input_end, request_end, restore_end) = if let Some(reserve) = restore_request_reserve {
            (
                origin + bound.saturating_sub(reserve),
                bound_end,
                bound_end + RESTORE_WAIT,
            )
        } else {
            let end = bound_end.max(settle_end) + RESTORE_WAIT;
            (bound_end, end, end)
        };
        cutoff.set_bound(input_end, request_end);
        #[cfg(feature = "desk-probe")]
        let trace = keyboard.then(|| {
            cerebellum_linux::desk_trace::note("bracket", "effective cutoffs", format_args!(
                "new key posts stop at +{:?}; FRONT_WAIT={FRONT_WAIT:?}; restore request deadline +{:?}; latest restore confirmation +{:?}",
                input_end.duration_since(origin), request_end.duration_since(origin),
                restore_end.duration_since(origin),
            ));
            cerebellum_linux::desk_trace::Timeline::capture(origin, input_end, restore_end)
        }).flatten();
        #[cfg(feature = "desk-probe")]
        let registration = trace
            .as_ref()
            .map(|trace| trace.phase("bracket", "register restore and recheck front permission"));
        let history = Arc::new(std::sync::OnceLock::new());
        let restore = Restore {
            seat: target.seat.clone(),
            target: target.window.clone(),
            epoch: target.epoch.clone(),
            previous,
            above,
            above_id,
            origin,
            sample,
            settle_end,
            request_end,
            restore_end,
            history: history.clone(),
            late: false,
            late_coverage_lost: false,
            none_sequence: target.none_sequence.clone(),
            sent: None,
            #[cfg(feature = "desk-probe")]
            trace: trace.clone(),
        };
        // The terminal keeps the lock and only the restore host knows window
        // identities. Zero denotes a read of no active window, never a PID.
        if !hooks.register(
            previous_pid.unwrap_or(0),
            target.grant.pid,
            Box::new(restore),
            &cutoff,
        ) {
            return Err("cancelled");
        }
        let mut attempt = Attempt {
            hooks,
            cutoff: &cutoff,
            pending: false,
        };
        let front_end = input_end.min(origin + FRONT_WAIT);
        let front_io = x11::bracket_scope(front_end);
        let boundary = (|| {
            target.check()?;
            if target.read_active()? != old {
                return Err(FOCUS);
            }
            if target.seat.sample()?.inputs != sample.inputs {
                return Err(PERSON);
            }
            let front_history = late::History::before_request(&target, old);
            if stopped() || cutoff.closed() || !attempt.hooks.begin_front_attempt(0) {
                return Err("cancelled");
            }
            attempt.pending = true;
            if !attempt.hooks.target_front_permitted() || stopped() || cutoff.closed() {
                attempt.hooks.front_attempt_denied();
                attempt.pending = false;
                return Err("cancelled");
            }
            // A failed round trip does not establish the WM saw no request.
            #[cfg(feature = "desk-probe")]
            drop(registration);
            #[cfg(feature = "desk-probe")]
            let _request = trace
                .as_ref()
                .map(|trace| trace.phase("bracket", "send _NET_ACTIVE_WINDOW for target"));
            let request = x.request_active(target.window.id, old);
            // If the send did not round-trip, a later event for this XID
            // cannot be attributed to this request instead of a newer one.
            let _ = history.set(front_history.filter(|_| request.is_ok()));
            request.map_err(|_| FOCUS)
        })();
        if !attempt.pending {
            return boundary;
        }
        output.chunks = 1;
        #[cfg(feature = "desk-probe")]
        let waiting = trace
            .as_ref()
            .filter(|_| boundary.is_ok())
            .map(|trace| trace.phase("bracket", "wait until the exact target holds X input focus"));
        let fronting = boundary.and_then(|_| {
            // A poll cutoff ends the wait, not the observer's coverage. A
            // read already in flight can finish its write without accepting a
            // late reply or leaving a broken sequence on the restore wire.
            let _read = x11::read_cleanup_scope(restore_end);
            loop {
                if stopped() {
                    break Err("cancelled");
                }
                if cutoff.closed() || origin.elapsed() >= FRONT_WAIT {
                    break Ok(false);
                }
                #[cfg(feature = "test-support")]
                target
                    .seat
                    .restore_checkpoint(super::restore_fixture::Checkpoint::FrontPoll);
                let Some(observed) = target.seat.sample_before(front_end)? else {
                    break Ok(false);
                };
                if observed.inputs != sample.inputs {
                    break Err(PERSON);
                }
                if Instant::now() >= front_end {
                    break Ok(false);
                }
                let active = target.read_active()?;
                #[cfg(feature = "test-support")]
                if active.is_none() {
                    target
                        .seat
                        .restore_checkpoint(super::restore_fixture::Checkpoint::FrontReadNone);
                }
                if active == Some(target.window.id) {
                    break super::active_from_read(x, target.window.id, target.grant, active);
                }
                if active.is_some() && active != old {
                    break Err(FOCUS);
                }
                std::thread::sleep(POLL);
            }
        });
        drop(front_io);
        let front_latency = origin.elapsed();
        #[cfg(feature = "desk-probe")]
        drop(waiting);
        #[cfg(feature = "desk-probe")]
        let hooks_phase = trace
            .as_ref()
            .map(|trace| trace.phase("bracket", "record the front attempt and confirmation"));
        attempt.hooks.front_attempt_returned();
        match fronting {
            Ok(true) => {
                attempt.hooks.front_confirmed();
                #[cfg(feature = "desk-probe")]
                drop(hooks_phase);
                #[cfg(feature = "desk-probe")]
                if let Some(trace) = &trace {
                    trace.with_phases(|| {
                        perform(&target, work, stopped, Some(&cutoff), events, &mut output)
                    });
                } else {
                    perform(&target, work, stopped, Some(&cutoff), events, &mut output);
                }
                #[cfg(not(feature = "desk-probe"))]
                perform(&target, work, stopped, Some(&cutoff), events, &mut output);
            }
            Ok(false) => {
                #[cfg(feature = "desk-probe")]
                drop(hooks_phase);
                output.stop = Some(BracketStop::FrontFailed);
            }
            Err(reason) => {
                #[cfg(feature = "desk-probe")]
                drop(hooks_phase);
                output.stop = Some(stop(reason));
            }
        }
        cutoff.end_front();
        if cutoff.input_held() {
            attempt.hooks.forgo_restore();
            output.restore = RestoreStatus::Failed {
                left_in_front: None,
            };
        } else {
            let restore = attempt.hooks.decide_restore();
            output.restore = restore.restore;
            output.slowest_restore_ms = restore.restore_ms.unwrap_or(0);
            person = restore.person_input_during_fronting;
            if keyboard && matches!(output.restore, RestoreStatus::Restored) {
                if let Ok(mut costs) = target.seat.typing_costs.lock() {
                    costs.record_transition(front_latency, output.slowest_restore_ms);
                }
            }
        }
        attempt.pending = false;
        output.longest_fronted_interval_ms = origin.elapsed().as_millis() as u64;
        Ok(())
    })();
    if let Err(reason) = outcome {
        output.stop = Some(stop(reason));
    }
    #[cfg(feature = "desk-probe")]
    if keyboard {
        cerebellum_linux::desk_trace::note(
            "keyboard",
            "typing posts returned",
            format_args!("{}", output.posts_returned),
        );
    }
    hooks.finished(&BracketOutcome {
        report: output.clone(),
        person_input_during_fronting: person,
        deferred_restore: None,
    });
    output
}

/// The managed window that keeps keyboard focus while no active window is
/// published. An empty `_NET_ACTIVE_WINDOW` can be a window manager's
/// transition, not proof that fronting displaces nothing. `None` only when
/// focus is on no window, PointerRoot, the root, or already in the target.
fn focused_client(target: &Target<'_>, stack: &[u32]) -> Result<Option<u32>, &'static str> {
    let x = &target.seat.connection;
    let Some(focus) = x.input_focus().map_err(|_| FOCUS)? else {
        return Ok(None);
    };
    if focus == x.root() {
        return Ok(None);
    }
    let chain = ancestors(x, focus)?;
    if chain.contains(&target.window.id) {
        return Ok(None);
    }
    stack
        .iter()
        .rev()
        .copied()
        .find(|id| chain.contains(id))
        .map(Some)
        .ok_or(FOCUS)
}

/// Unwinding closes the call's gate. Only the hooked obligation can restore.
struct Attempt<'a> {
    hooks: &'a mut dyn FrontedDispatchHooks,
    cutoff: &'a CutoffGate,
    pending: bool,
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        if self.pending && std::thread::panicking() {
            self.cutoff.end_front();
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.hooks.front_attempt_returned();
                if self.cutoff.input_held() {
                    self.hooks.forgo_restore();
                } else {
                    self.hooks.decide_restore();
                }
            }));
        }
    }
}

fn perform(
    target: &Target<'_>,
    work: Work<'_>,
    stopped: &dyn Fn() -> bool,
    cutoff: Option<&CutoffGate>,
    events: Option<FocusHistory>,
    report: &mut BracketReport,
) {
    match work {
        Work::Type(typing) => {
            if let Err(failure) = run_posts(target, &typing, stopped, cutoff, events, report) {
                report.stop = Some(BracketStop::PostFailed(failure));
            }
        }
        Work::Read(read) => {
            let _read = cutoff
                .and_then(CutoffGate::reserve_start)
                .map_or_else(x11::operation_scope, x11::bracket_scope);
            if stopped() || cutoff.is_some_and(CutoffGate::closed) {
                report.stop = Some(BracketStop::Cancelled);
            } else if let Err(reason) = target
                .check()
                .and_then(|()| target.active()?.then_some(()).ok_or(FOCUS))
            {
                report.stop = Some(stop(reason));
            } else {
                read();
                report.units_posted = 1;
            }
        }
        Work::Pointer(pointer) => {
            if let Err(failure) = pointer.run(target, stopped, cutoff, report) {
                report.stop = Some(BracketStop::PostFailed(failure));
            }
        }
    }
}

fn stop(reason: &str) -> BracketStop {
    match reason {
        "cancelled" => BracketStop::Cancelled,
        UNAVAILABLE => BracketStop::ObserverUnavailable,
        _ => BracketStop::PostFailed(failure(reason, 0, HeldStateDisposition::NoneHeld)),
    }
}

pub(in crate::platform::linux) fn report(previous_frontmost: Option<u32>) -> BracketReport {
    BracketReport {
        previous_frontmost,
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
    }
}

struct Restore {
    seat: Arc<Seat>,
    target: Arc<WindowRecord>,
    epoch: EpochCheck,
    previous: Option<WindowRecord>,
    above: Option<WindowRecord>,
    above_id: Option<u32>,
    origin: Instant,
    sample: Sample,
    settle_end: Instant,
    request_end: Instant,
    restore_end: Instant,
    history: Arc<std::sync::OnceLock<Option<late::History>>>,
    late: bool,
    late_coverage_lost: bool,
    none_sequence: Arc<std::sync::OnceLock<u64>>,
    /// Set once the synchronous return request was sent and its return
    /// could not be confirmed, so the late watch confirms that request.
    sent: Option<late::SentBaseline>,
    #[cfg(feature = "desk-probe")]
    trace: Option<cerebellum_linux::desk_trace::Timeline>,
}

enum RequestPrevious {
    Sent(Option<late::SentBaseline>),
    NotNeeded,
    Skipped(Option<u32>, bool),
    Handoff,
    Unreadable,
    Failed,
}

impl Restore {
    fn read_active(&self) -> Result<(Option<u32>, u64), x11::Error> {
        read_active_window(&self.seat.connection, Some(&self.none_sequence))
    }

    fn state(&self) -> Result<(Option<u32>, bool, u64), &'static str> {
        (self.epoch)()?;
        self.observe()
    }

    /// The active window and whether person input arrived, read only on the
    /// seat's own connection, so it can run under that connection's server
    /// grab. The session check can use other connections, which a server
    /// grab would stall until the request deadline.
    fn observe(&self) -> Result<(Option<u32>, bool, u64), &'static str> {
        let (now, sequence) = self.read_active().map_err(|_| UNAVAILABLE)?;
        let input = self.seat.sample()?.inputs != self.sample.inputs;
        Ok((now, input, sequence))
    }

    /// Whether X keyboard focus is on `window` or a window inside it. The
    /// active-window property alone does not move keyboard focus: a window
    /// manager can publish a window before that window takes focus.
    fn focus_within(&self, window: u32) -> bool {
        let x = &self.seat.connection;
        matches!(x.input_focus(), Ok(Some(focus))
            if ancestors(x, focus).is_ok_and(|chain| chain.contains(&window)))
    }

    fn request_previous(
        &self,
        previous: &WindowRecord,
        permit: &mut dyn FnMut() -> bool,
    ) -> RequestPrevious {
        let request = self.request_previous_under_grab(previous, permit);
        #[cfg(feature = "test-support")]
        if !matches!(request, RequestPrevious::Sent(_)) && Instant::now() >= self.request_end {
            self.seat
                .restore_checkpoint(super::restore_fixture::Checkpoint::RestoreMissedDeadline);
        }
        request
    }

    fn request_previous_under_grab(
        &self,
        previous: &WindowRecord,
        permit: &mut dyn FnMut() -> bool,
    ) -> RequestPrevious {
        use RequestPrevious::*;
        let x = &self.seat.connection;
        let target = self.target.id;
        // Check the session before the grab, then everything on this
        // connection under it.
        if (self.epoch)().is_err() {
            return Unreadable;
        }
        let _request_io = x11::bracket_scope(self.request_end.min(Instant::now() + GRAB_LIMIT));
        let Ok(_grab) = x.grab_server() else {
            return Failed;
        };
        // Check the previous window and send on the same grab so it cannot
        // be unmapped or replaced between the proof and the request.
        match previous.viewable_incarnation() {
            Ok(false) => return NotNeeded,
            Ok(true) => {}
            Err(_) => return Failed,
        }
        match previous.current_incarnation() {
            Ok(false) => return NotNeeded,
            Ok(true) => {}
            Err(_) => return Failed,
        }
        if !self.target.current() || self.above.as_ref().is_some_and(|w| !w.current()) {
            return Failed;
        }
        match self.observe() {
            Ok((now, true, _)) => return Skipped(now, true),
            Ok(_) if self.none_sequence.get().is_some() => return Handoff,
            Ok((now, false, _)) if now != Some(target) => return Skipped(now, false),
            Err(_) => return Unreadable,
            _ => {}
        }
        // Taken under the same grab as the request, so the late watch can
        // tell this request's effects from anything that came before it.
        let baseline = self
            .history
            .get()
            .copied()
            .flatten()
            .and_then(|history| history.sent_baseline(self, previous));
        #[cfg(feature = "desk-probe")]
        let _request = self
            .trace
            .as_ref()
            .map(|trace| trace.phase("restore", "send _NET_ACTIVE_WINDOW for previous window"));
        if permit() && x.request_active(previous.id, Some(target)).is_ok() {
            Sent(baseline)
        } else {
            Failed
        }
    }

    fn decision(
        &mut self,
        mut confirmed: bool,
        permit: &mut dyn FnMut() -> bool,
    ) -> (RestoreStatus, bool, bool) {
        #[cfg(feature = "test-support")]
        self.seat
            .restore_checkpoint(super::restore_fixture::Checkpoint::RestoreStart);
        #[cfg(feature = "desk-probe")]
        let preparation = self
            .trace
            .as_ref()
            .map(|trace| trace.phase("restore", "recheck person input and original window"));
        let x = &self.seat.connection;
        let target = self.target.id;
        let old = self.previous.as_ref().map(|w| w.id);
        let needs_watch = || old.is_some() && self.none_sequence.get().is_some();
        // Restore declined. `person` is true only when the hardware sample
        // changed; an active-window change, including one made by another
        // program, also declines without proving the person acted.
        let skipped = |window: Option<u32>, person| {
            (
                RestoreStatus::SkippedPerson {
                    now_front: window.and_then(|id| x.owner_pid(id).ok().flatten()),
                },
                person,
                false,
            )
        };
        let failed = || {
            let front_pid = |wire: &x11::Connection, active: Result<(Option<u32>, u64), _>| {
                active
                    .ok()
                    .and_then(|(id, _)| wire.owner_pid(id?).ok().flatten())
            };
            let mut observed = (!x.is_disconnected())
                .then(|| front_pid(x, read_active_window(x, Some(&self.none_sequence))))
                .flatten();
            if x.is_disconnected() {
                // This new wire is only evidence of what is now in front.
                observed = x
                    .reopen_proven()
                    .ok()
                    .as_ref()
                    .and_then(|wire| front_pid(wire, read_active_window(wire, None)));
            }
            (
                RestoreStatus::Failed {
                    left_in_front: observed,
                },
                false,
                x.is_disconnected(),
            )
        };
        let unreadable = || {
            if x.is_disconnected() {
                return failed();
            }
            (
                RestoreStatus::SkippedPerson { now_front: None },
                false,
                true,
            )
        };
        // A fresh wire can identify what was left in front, but cannot replay
        // the hardware input or window destruction events that restore needs.
        if x.is_disconnected() {
            self.late = self.history.get().is_some();
            self.late_coverage_lost = true;
            return failed();
        }
        loop {
            if !confirmed && Instant::now() >= self.settle_end {
                self.late = self.history.get().is_some();
                return failed();
            }
            let observed = {
                let _settle = (!confirmed).then(|| x11::bracket_scope(self.settle_end));
                let _read = (!confirmed).then(|| x11::read_cleanup_scope(self.restore_end));
                #[cfg(feature = "test-support")]
                if !confirmed {
                    self.seat
                        .restore_checkpoint(super::restore_fixture::Checkpoint::SettleStart);
                }
                let observed = self.state();
                #[cfg(feature = "test-support")]
                if !confirmed {
                    use super::restore_fixture::Checkpoint;
                    match observed {
                        Ok((None, ..)) => self.seat.restore_checkpoint(Checkpoint::SettleReadNone),
                        Ok((Some(id), ..)) if id == target => {
                            self.seat.restore_checkpoint(Checkpoint::SettleReadTarget);
                        }
                        _ => {}
                    }
                }
                observed
            };
            let Ok((now, person, _)) = observed else {
                if !self.seat.is_live() {
                    self.late = self.history.get().is_some();
                    self.late_coverage_lost = true;
                    return unreadable();
                }
                if !confirmed && Instant::now() >= self.settle_end {
                    self.late = self.history.get().is_some();
                    return failed();
                }
                return unreadable();
            };
            if person {
                return skipped(now, person);
            }
            if needs_watch() && (confirmed || now == Some(target)) {
                // Only the watcher ties a None read to its notification,
                // proves focus left the previous window and entered the
                // target, and rules out competing requests for either window.
                self.late = self.history.get().is_some_and(Option::is_some);
                return failed();
            }
            if now != Some(target) && (confirmed || now.is_some() && now != old) {
                return skipped(now, false);
            }
            // A settle read of the target counts only once keyboard focus is
            // there too; until then keep waiting, and at the settle cutoff
            // leave the activation to the late watch.
            if now == Some(target) && (confirmed || self.focus_within(target)) {
                if !confirmed && Instant::now() >= self.settle_end {
                    self.late = self.history.get().is_some();
                    return failed();
                }
                confirmed = true;
                break;
            }
            if Instant::now() >= self.settle_end || !permit() {
                self.late = Instant::now() >= self.settle_end && self.history.get().is_some();
                return failed();
            }
            std::thread::sleep(POLL);
        }
        debug_assert!(confirmed);
        let Some(previous) = self.previous.as_ref() else {
            return (RestoreStatus::NotNeeded, false, false);
        };
        let end = (Instant::now() + RESTORE_WAIT).min(self.restore_end);
        let request = self.request_previous(previous, permit);
        #[cfg(feature = "desk-probe")]
        drop(preparation);
        if x.is_disconnected() {
            return failed();
        }
        let mut sent = match request {
            RequestPrevious::Sent(baseline) => baseline,
            RequestPrevious::NotNeeded => return (RestoreStatus::NotNeeded, false, false),
            RequestPrevious::Skipped(now, person) => return skipped(now, person),
            RequestPrevious::Handoff => {
                self.late = self.history.get().is_some_and(Option::is_some);
                return failed();
            }
            RequestPrevious::Unreadable => return unreadable(),
            RequestPrevious::Failed => return failed(),
        };
        let _restack = x11::bracket_scope(end);
        // A read admitted before the end of the wait may finish its write,
        // so a wait that ends mid-request leaves the observer wire intact
        // for the late watch.
        let _read = x11::read_cleanup_scope(self.restore_end);
        #[cfg(feature = "desk-probe")]
        let _confirmation = self.trace.as_ref().map(|trace| {
            trace.phase(
                "restore",
                "wait for previous window activation and target stacking",
            )
        });
        // After the request, only proof of the return reports `restored`.
        // Anything short of it, other than a different window or person
        // input, leaves confirming this same request to the late watch.
        // A read cut off by the end of the confirmation wait is that wait
        // ending, not a refusal: it hands off like any other unconfirmed
        // return.
        let expired = || Instant::now() >= end;
        let mut restacked = false;
        while !expired() {
            let Ok((now, person, sequence)) = self.state() else {
                if expired() {
                    break;
                }
                return unreadable();
            };
            if person {
                return skipped(now, person);
            }
            if now.is_none() {
                // Window managers can clear the property while switching.
                // Only the watch can tie this read to its notification.
                if let Some(sent) = sent.as_mut() {
                    sent.none = Some(sequence);
                }
                self.late = sent.is_some();
                self.sent = sent;
                return failed();
            }
            if now != old && now != Some(target) {
                return skipped(now, false);
            }
            if now == old {
                if !previous.current()
                    || previous.viewable_incarnation() != Ok(true)
                    || !self.target.current()
                    || self.above.as_ref().is_some_and(|w| !w.current())
                {
                    if expired() {
                        break;
                    }
                    return failed();
                }
                let Ok(stack) = x.client_stack() else {
                    if expired() {
                        break;
                    }
                    return failed();
                };
                if let Some(index) = stack.iter().position(|&id| id == target) {
                    if stack.get(index + 1).copied() == self.above_id
                        && self.focus_within(previous.id)
                    {
                        match self.state() {
                            Ok((now, false, _)) if now == old => {
                                return (RestoreStatus::Restored, false, false);
                            }
                            Ok((now, person, _)) if person || now.is_some() => {
                                return skipped(now, person);
                            }
                            Ok(_) => {}
                            Err(_) if expired() => break,
                            Err(_) => return unreadable(),
                        }
                    }
                }
                if !restacked {
                    match self.state() {
                        Ok((now, person, _)) if person || now.is_some_and(|id| Some(id) != old) => {
                            return skipped(now, person);
                        }
                        Err(_) if expired() => break,
                        Err(_) => return unreadable(),
                        _ => {}
                    }
                    if !permit() {
                        // Too late to restack in the bound; the late watch
                        // can still finish the return it confirms.
                        break;
                    }
                    if x.request_restack(target, self.above_id).is_err() {
                        if expired() {
                            break;
                        }
                        return failed();
                    }
                    restacked = true;
                    if let Some(sent) = sent.as_mut() {
                        sent.restacked = true;
                    }
                }
            }
            std::thread::sleep(POLL);
        }
        self.late = sent.is_some();
        self.sent = sent;
        failed()
    }
}

impl FrontingRestoreHost for Restore {
    fn restore_x11(
        &mut self,
        confirmed: bool,
        permit: &mut dyn FnMut() -> bool,
    ) -> Option<X11RestoreDecision> {
        // The restore host runs on a separate thread from the input bracket.
        let began = self.now_ms();
        let (restore, input, unavailable) = {
            let _restore = x11::bracket_scope(self.restore_end);
            self.decision(confirmed, permit)
        };
        let ended = self.now_ms();
        let remedy =
            matches!(restore, RestoreStatus::Failed { .. }).then(|| self.remedy(confirmed));
        Some(X11RestoreDecision {
            outcome: RestoreOutcome {
                restore,
                person_input_during_fronting: input,
                input_coverage_unavailable: unavailable,
                finished_at_ms: ended,
                restore_ms: Some(ended - began),
            },
            late: self.late,
            remedy,
        })
    }

    fn watch_late_x11(
        &mut self,
        bound: Duration,
        stopped: &dyn Fn() -> bool,
    ) -> Option<LateRestore> {
        Some(LateRestore {
            target: self.target.id,
            previous: self.previous.as_ref().map(|w| w.id),
            status: self.watch_late(bound, stopped),
        })
    }

    fn now_ms(&mut self) -> u64 {
        self.origin.elapsed().as_millis() as u64
    }
    fn pause_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    fn request_front(&mut self, _pid: u32) -> bool {
        false
    }
    fn frontmost_pid(&mut self) -> Option<u32> {
        let _restore = x11::bracket_scope(self.restore_end);
        self.read_active()
            .ok()
            .and_then(|(active, _)| active)
            .and_then(|id| self.seat.connection.owner_pid(id).ok().flatten())
    }
    fn hardware_input_snapshot(&mut self) -> Option<HardwareInputSnapshot> {
        let _restore = x11::bracket_scope(self.restore_end);
        let sample = self.seat.sample().ok()?;
        Some(HardwareInputSnapshot::from_instants(
            self.origin,
            sample.opened,
            sample.last_input,
        ))
    }
}

type GrantCheck = dyn Fn(&ProcessGrant) -> Result<(), &'static str>;

pub struct OneWay {
    seat: Arc<Seat>,
    epoch: EpochCheck,
    verify: Box<GrantCheck>,
    lane: Option<SeatGuard>,
    observed: Option<Sample>,
    destination: Option<(WindowRecord, ProcessGrant)>,
    origin: Instant,
    marker: Option<HeartbeatObservation>,
}

impl OneWay {
    pub fn new(
        seat: Arc<Seat>,
        epoch: EpochCheck,
        verify: impl Fn(&ProcessGrant) -> Result<(), &'static str> + 'static,
    ) -> Self {
        Self {
            seat,
            epoch,
            verify: Box::new(verify),
            lane: None,
            observed: None,
            destination: None,
            origin: Instant::now(),
            marker: None,
        }
    }
}

impl FrontingSession for OneWay {
    fn now_ms(&mut self) -> u64 {
        self.origin.elapsed().as_millis() as u64
    }
    fn pause_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    fn frontmost_pid(&mut self) -> Option<u32> {
        let _operation = x11::operation_scope();
        (self.epoch)().ok()?;
        let x = &self.seat.connection;
        if let Some((record, grant)) = &self.destination {
            return (record.current() && active(x, record.id, grant).ok()?).then_some(grant.pid);
        }
        read_active_window(x, None)
            .ok()
            .and_then(|(active, _)| active)
            .and_then(|id| x.owner_pid(id).ok().flatten())
    }
    fn request_front(&mut self, _pid: u32) -> bool {
        false
    }
    fn request_granted_front(&mut self, grant: &ProcessGrant) -> bool {
        let _operation = x11::operation_scope();
        let requested = (|| -> Result<(), &'static str> {
            if self.lane.is_none() {
                return Err(UNAVAILABLE);
            }
            let baseline = self.observed.ok_or(UNAVAILABLE)?;
            (self.verify)(grant)?;
            (self.epoch)()?;
            let x = &self.seat.connection;
            let (id, _) = super::target_window(x, grant)?;
            let record = self.seat.record(id)?;
            if !record.matches(grant) || !record.current() {
                return Err("stale_reference");
            }
            let (old, _) = read_active_window(x, None).map_err(|_| FOCUS)?;
            if baseline.inputs != self.seat.sample()?.inputs {
                return Err(PERSON);
            }
            x.request_active(id, old).map_err(|_| FOCUS)?;
            self.destination = Some((record, grant.clone()));
            Ok(())
        })();
        requested.is_ok()
    }
    fn our_pid(&self) -> i64 {
        i64::from(std::process::id())
    }
    fn open_observer(&mut self) -> bool {
        let deadline = Instant::now() + Duration::from_millis(50);
        self.lane = self.seat.take(&|| Instant::now() >= deadline).ok();
        let _observe = x11::bracket_scope(deadline);
        self.observed = self.seat.sample().ok();
        self.lane.is_some() && self.observed.is_some()
    }
    fn read_idle(&mut self) -> IdleReading {
        self.seat
            .sample()
            .map(Sample::idle)
            .unwrap_or_else(|_| super::unreadable_idle())
    }
    fn drain(&mut self) -> Vec<SourcedInputEvent> {
        let newest = self.seat.sample().ok();
        if let (Some(old), Some(new)) = (self.observed, newest) {
            self.observed = newest;
            if old.inputs == new.inputs {
                return Vec::new();
            }
        }
        vec![SourcedInputEvent {
            source_unix_process_id: 0,
            detection_latency_ms: 0,
            platform_delivery_latency_ms: None,
        }]
    }
    fn post_heartbeat(&mut self) -> HeartbeatProbe {
        let probe = HeartbeatProbe {
            marker: HeartbeatMarker::new(0),
            posted_at_ms: self.now_ms(),
            our_pid: self.our_pid(),
        };
        self.marker = (self.lane.is_some() && self.seat.marker().is_ok()).then(|| {
            HeartbeatObservation::Seen {
                marker: probe.marker,
                source_unix_process_id: probe.our_pid,
                observed_at_ms: self.now_ms(),
            }
        });
        probe
    }
    fn observe_heartbeat(
        &mut self,
        _probe: HeartbeatProbe,
        watcher: &mut SeizeWatcher,
    ) -> HeartbeatObservation {
        for event in self.drain() {
            watcher.observe_sourced_input(event, self.our_pid(), 0);
        }
        self.marker.take().unwrap_or(HeartbeatObservation::Missed)
    }
    fn hardware_input_snapshot(&mut self) -> Option<HardwareInputSnapshot> {
        let sample = self.seat.sample().ok()?;
        Some(HardwareInputSnapshot::from_instants(
            self.origin,
            sample.opened,
            sample.last_input,
        ))
    }
    fn restore_host(&self) -> Box<dyn FrontingRestoreHost> {
        Box::new(NoRestore(self.origin))
    }
    fn user_idle(&self) -> Arc<std::sync::Mutex<crate::dispatch::UserIdleEstimator>> {
        self.seat.idle.clone()
    }
}

// A one-way front has no authority to restore. Temporary fronts use Restore.
struct NoRestore(Instant);

impl FrontingRestoreHost for NoRestore {
    fn now_ms(&mut self) -> u64 {
        self.0.elapsed().as_millis() as u64
    }
    fn pause_ms(&mut self, _ms: u64) {}
    fn frontmost_pid(&mut self) -> Option<u32> {
        None
    }
    fn request_front(&mut self, _pid: u32) -> bool {
        false
    }
    fn hardware_input_snapshot(&mut self) -> Option<HardwareInputSnapshot> {
        None
    }
    fn remember_previous(&mut self, _pid: u32) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planned_up_requires_the_same_key_in_the_held_ledger() {
        assert_eq!(require_held(&[], 38), Err(keyboard::MAP));
        assert_eq!(require_held(&[50], 38), Err(keyboard::MAP));
        assert_eq!(require_held(&[50, 38], 38), Ok(()));
    }

    #[test]
    #[ignore = "requires a private Xvfb display"]
    fn observation_deadline_preserves_coverage_for_the_next_sample() {
        let display = std::env::var("DISPLAY").unwrap();
        let authority = std::env::var_os("XAUTHORITY").map(std::path::PathBuf::from);
        let server = x11::ProvenX11Server::for_fixture(&display, authority.as_deref()).unwrap();
        let seat = Seat::open_proven(&server).unwrap();
        let blocker = x11::Connection::open_proven(&server).unwrap();
        let before = seat.sample().unwrap();

        let stall = blocker.grab_server().unwrap();
        {
            let _phase = x11::bracket_scope(Instant::now() + Duration::from_millis(40));
            assert_eq!(seat.sample().err(), Some(UNAVAILABLE));
        }
        drop(stall);

        blocker.post_key(38, true).unwrap();
        blocker.post_key(38, false).unwrap();
        let after = seat.sample().expect("fresh sample on the same connection");
        assert_eq!(after.opened, before.opened);
        assert_eq!(after.inputs, before.inputs + 2);
    }

    #[test]
    #[ignore = "requires a private Xvfb display"]
    fn deadline_stall_still_pairs_a_posted_key() {
        let display = std::env::var("DISPLAY").unwrap();
        let authority = std::env::var_os("XAUTHORITY").map(std::path::PathBuf::from);
        let server = x11::ProvenX11Server::for_fixture(&display, authority.as_deref()).unwrap();
        let seat = Seat::open_proven(&server).unwrap();
        let blocker = x11::Connection::open_proven(&server).unwrap();
        let key = 38;
        let pressed = || {
            let _read = x11::operation_scope();
            blocker.keymap_pressed().unwrap()[usize::from(key / 8)] & (1 << (key % 8)) != 0
        };
        assert!(!pressed());

        let deadline = Instant::now() + Duration::from_millis(200);
        let front = x11::bracket_scope(deadline);
        let mut held = Held {
            seat: &seat,
            keys: vec![key],
            deadline: Some(deadline),
        };
        seat.connection.post_key(key, true).unwrap();
        assert!(pressed());
        let server_stall = blocker.grab_server().unwrap();
        assert_eq!(seat.connection.input_focus(), Err(x11::Error::Connection));
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        drop(front);
        drop(server_stall);

        held.release();
        assert!(!pressed(), "the failed bracket must still pair the down");
    }
}
