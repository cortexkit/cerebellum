//! Sequence-local observation of global Windows input.
//!
//! A program can imitate a no-op move at the cursor's own pixel within the
//! heartbeat window; it can't hide a real move.
//!
//! The hooks see keys and the mouse. Touch and pen contacts reach an app that
//! handles them itself without passing either hook. Windows' last-input time
//! shows them, so [`NativeObserver::touched`] asks for it right before the
//! application comes forward and between two pieces.

use super::super::held_keys::{is_button_release, HeldKeys};
use super::super::input_trail::InputTrail;
use super::super::observer_heartbeat::Window;
use super::super::observer_pace::{CallbackPace, ECHO_MS};
use super::super::observer_pointer_echo::{PointerSlot, Untagged, WM_MOUSEMOVE};
use super::super::person_input::{
    count_touches, is_person_input_heartbeat, note_swallowed_foreign_input, persons_last_input,
    post_own, process_input_tag, PUMP_LAG,
};
use super::super::*;
use super::{now_ms, Observer, UserIdleHistory};
use crate::dispatch::{
    HardwareInputSnapshot, HeartbeatMarker, HeartbeatObservation, HeartbeatProbe,
    MarkerTailEvidence, SeizeWatcher, SourcedInputEvent, UserIdleEstimator,
};
use cerebellum_windows::{
    absolute_mouse_probe, async_key_down, cursor_position, foreground_window_number, input_tick,
    last_input_tick, post_input, post_tagged_input, virtual_screen, InputHooks, RawInputEvent,
    RawInputPost,
};
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

#[cfg(all(feature = "desk-probe", debug_assertions))]
mod desk;
#[cfg(all(feature = "desk-probe", debug_assertions))]
use super::super::observer_desk_events::Use;

pub(super) const PUMP_START: Duration = Duration::from_millis(150);
const UNASSIGNED: u16 = 0xE8;
const NEVER: u64 = u64::MAX;

pub(super) use super::super::observer_pointer_echo::PointerEcho;

static UNTAGGED_MOUSE_ECHO_COUNT: AtomicU64 = AtomicU64::new(0);

pub fn untagged_mouse_echo_count() -> u64 {
    UNTAGGED_MOUSE_ECHO_COUNT.load(Relaxed)
}

pub(super) const MARKER: RawInputPost = RawInputPost::VirtualKey {
    key: UNASSIGNED,
    up: true,
    extended: false,
};

pub(in crate::platform::windows) fn trial_install() -> bool {
    InputHooks::start(None, PUMP_START, |_| false).is_ok()
}

/// The time since Windows' last input, whoever sent it.
pub(super) fn input_idle() -> IdleReading {
    idle_since(last_input_tick())
}

fn idle_since(last_input: Option<u32>) -> IdleReading {
    last_input
        .map(|last| IdleReading::Milliseconds(u64::from(input_tick().wrapping_sub(last))))
        .unwrap_or(IdleReading::Unreadable(IdleUnreadable::TableUnavailable))
}

struct Record {
    tag: usize,
    heartbeat_tag: usize,
    heartbeat: Mutex<Option<Window<PendingMove>>>,
    fallback_ready: AtomicBool,
    #[cfg(any(test, all(feature = "desk-probe", debug_assertions)))]
    fallback_accepted: AtomicBool,
    armed: AtomicBool,
    coverage_start: u64,
    person: AtomicU64,
    first_person: OnceLock<(u32, u32)>,
    first_rejected_move: OnceLock<(u32, u32)>,
    payload: AtomicUsize,
    marker: AtomicUsize,
    mouse: AtomicUsize,
    watching_route: AtomicBool,
    route_start: AtomicU32,
    route_changed: AtomicBool,
    route_hwnd: AtomicU32,
    automation_held: HeldKeys,
    callback_slow: AtomicBool,
    pace: CallbackPace,
    /// The sequence is over and the hooks only watch: they keep nothing from
    /// the person any more.
    only_watching: AtomicBool,
    pointer: Mutex<PointerSlot>,
    pointer_passed: AtomicBool,
    #[cfg(all(feature = "desk-probe", debug_assertions))]
    desk: Option<desk::Diagnostics>,
}

struct PendingMove {
    arrived_ms: u64,
    delivery: (u32, u32),
    first: bool,
}

impl Record {
    fn new() -> Self {
        fn fresh_tag() -> usize {
            static NONCE_COUNTER: AtomicUsize = AtomicUsize::new(0);
            let random = RandomState::new().hash_one(NONCE_COUNTER.fetch_add(1, Relaxed));
            if usize::BITS == 64 {
                (((random as u32 | 1) as u64) << 32 | u64::from(process_input_tag())) as usize
            } else {
                random as usize | 1
            }
        }
        let tag = fresh_tag();
        // Give the one heartbeat batch a fresh private marker tag. Its marker
        // cannot be confused with a marker from an earlier heartbeat or one
        // used to confirm that dispatched input reached the hooks.
        let mut heartbeat_tag = fresh_tag();
        while heartbeat_tag == tag {
            heartbeat_tag = fresh_tag();
        }
        Self {
            tag,
            heartbeat_tag,
            heartbeat: Mutex::new(None),
            fallback_ready: AtomicBool::new(false),
            #[cfg(any(test, all(feature = "desk-probe", debug_assertions)))]
            fallback_accepted: AtomicBool::new(false),
            armed: AtomicBool::new(false),
            coverage_start: now_ms(),
            person: AtomicU64::new(NEVER),
            first_person: OnceLock::new(),
            first_rejected_move: OnceLock::new(),
            payload: AtomicUsize::new(0),
            marker: AtomicUsize::new(0),
            mouse: AtomicUsize::new(0),
            watching_route: AtomicBool::new(false),
            route_start: AtomicU32::new(0),
            route_changed: AtomicBool::new(false),
            route_hwnd: AtomicU32::new(0),
            automation_held: HeldKeys::default(),
            callback_slow: AtomicBool::new(false),
            pace: CallbackPace::default(),
            only_watching: AtomicBool::new(false),
            pointer: Mutex::default(),
            pointer_passed: AtomicBool::new(false),
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            desk: desk::Diagnostics::capture(),
        }
    }

    #[cfg(all(feature = "desk-probe", debug_assertions))]
    fn desk_hook(&self, event: RawInputEvent, used_as: Option<Use>) {
        if let Some(desk) = &self.desk {
            desk.observe(event, self.tag, self.heartbeat_tag, used_as);
        }
    }

    #[cfg(all(feature = "desk-probe", debug_assertions))]
    fn desk_route(&self, what: &'static str, age_ms: u32) {
        if let Some(desk) = &self.desk {
            let _ = desk.route.set((what, age_ms));
        }
    }

    fn hold_untagged_move(&self, event: RawInputEvent) -> bool {
        let RawInputEvent::Mouse {
            message: WM_MOUSEMOVE,
            injected: true,
            point,
            event_tick,
            ..
        } = event
        else {
            return false;
        };
        // Never block the hook. If the posting thread is closing the window,
        // the callback takes the normal person-input path instead.
        let Ok(mut window) = self.heartbeat.try_lock() else {
            return false;
        };
        let Some(window) = window.as_mut() else {
            return false;
        };
        let arrived_ms = now_ms();
        if !window.hold_move(arrived_ms, point, || PendingMove {
            arrived_ms,
            delivery: (event_tick, input_tick().wrapping_sub(event_tick)),
            first: self.first_person.get().is_none(),
        }) {
            return false;
        }
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        self.desk_hook(event, Some(Use::MouseEchoPending));
        self.fallback_ready.store(window.ready(), Release);
        true
    }

    /// Our own move or wheel turn, if another program took our tag off it.
    /// Returns whether to swallow it, or `None` for anyone else's event.
    fn untagged_pointer(&self, event: RawInputEvent) -> Option<bool> {
        let RawInputEvent::Mouse {
            message,
            point,
            data,
            injected,
            ..
        } = event
        else {
            return None;
        };
        // While the posting thread fills the slot nothing of ours is on its
        // way, so an event that finds it locked is the person's.
        let expected = self.pointer.try_lock().ok()?.take_untagged(Untagged {
            message,
            point,
            data,
            injected,
            after_person: self.person.load(Acquire) != NEVER,
        })?;
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        self.desk_hook(event, Some(Use::PointerEchoUntagged));
        Some(self.route_pointer(expected, message, point))
    }

    /// Let our own pointer event through if it is the expected one and its
    /// window is still in front. Returns whether to swallow it.
    fn route_pointer(&self, expected: PointerEcho, message: u32, point: (i32, i32)) -> bool {
        let foreground = self.route_hwnd.load(Acquire);
        let matches = message == expected.message
            && point == expected.point
            && foreground != 0
            && foreground_window_number() == Some(foreground);
        if !matches {
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            self.desk_route("pointer_event_differs", 0);
            self.route_changed.store(true, Release);
        }
        let pass = matches
            && (expected.release
                || (self.person.load(Acquire) == NEVER && !self.route_changed.load(Acquire)));
        self.pointer_passed.store(pass, Release);
        self.payload.fetch_add(1, Release);
        !pass
    }

    fn finish_heartbeat(&self, posted: usize) -> Option<()> {
        let window = self.heartbeat.lock().ok()?.take()?;
        if let Some((pending, accepted)) = window.finish(posted) {
            // Our batch echoes its move once. When the tagged echo already arrived,
            // an untagged move at the same point came from someone else.
            if accepted && self.mouse.load(Acquire) == 0 {
                self.mouse.fetch_add(1, Release);
                #[cfg(any(test, all(feature = "desk-probe", debug_assertions)))]
                self.fallback_accepted.store(true, Release);
                UNTAGGED_MOUSE_ECHO_COUNT.fetch_add(1, Relaxed);
                self.pointer.lock().ok()?.tags_are_replaced();
            } else {
                if pending.first {
                    let _ = self.first_rejected_move.set(pending.delivery);
                }
                // A failed candidate is person input at its original arrival,
                // not at the deadline, and must not overwrite any newer input.
                let _ = self.person.try_update(AcqRel, Acquire, |last| {
                    (last == NEVER || pending.arrived_ms > last).then_some(pending.arrived_ms)
                });
            }
        }
        Some(())
    }

    fn first_person(&self) -> Option<&(u32, u32)> {
        self.first_rejected_move
            .get()
            .or_else(|| self.first_person.get())
    }

    fn observe(&self, event: RawInputEvent) -> bool {
        if !self.armed.load(Acquire) {
            return false;
        }
        match event {
            RawInputEvent::Keyboard {
                tag,
                key,
                up: true,
                injected: true,
                ..
            } if is_person_input_heartbeat(tag, key) => {
                // Let the watch see its marker without counting it as person
                // input or as confirmation that a posted action was delivered.
                false
            }
            RawInputEvent::Keyboard {
                tag,
                key,
                up: true,
                injected: true,
                ..
            } if tag == self.heartbeat_tag && key == u32::from(UNASSIGNED) => {
                #[cfg(all(feature = "desk-probe", debug_assertions))]
                self.desk_hook(event, Some(Use::MarkerEcho));
                if let Ok(mut window) = self.heartbeat.try_lock() {
                    if let Some(window) = window.as_mut() {
                        window.marker(tag, now_ms());
                        self.fallback_ready.store(window.ready(), Release);
                    }
                }
                self.marker.fetch_add(1, Release);
                true
            }
            // The paired release of a key an earlier batch left down. It carries
            // no observer's tag, and a restore that is still pending keeps this
            // hook running while it is sent.
            RawInputEvent::Keyboard {
                tag,
                up: true,
                injected: true,
                ..
            } if tag == process_input_tag() as usize => false,
            RawInputEvent::Keyboard {
                tag,
                key,
                up,
                injected,
                ..
            } if tag == self.tag && injected => {
                if up && key == u32::from(UNASSIGNED) {
                    #[cfg(all(feature = "desk-probe", debug_assertions))]
                    self.desk_hook(event, Some(Use::MarkerEcho));
                    match self.pointer.try_lock() {
                        Ok(mut pointer) => pointer.close(),
                        Err(_) => self.callback_slow.store(true, Release),
                    }
                    self.marker.fetch_add(1, Release);
                    true
                } else {
                    #[cfg(all(feature = "desk-probe", debug_assertions))]
                    self.desk_hook(event, None);
                    let hwnd = self.route_hwnd.load(Acquire);
                    let same_window = hwnd != 0 && foreground_window_number() == Some(hwnd);
                    if !same_window {
                        #[cfg(all(feature = "desk-probe", debug_assertions))]
                        self.desk_route("key_at_another_window", 0);
                        self.route_changed.store(true, Release);
                    }
                    let may_press = same_window
                        && self.person.load(Acquire) == NEVER
                        && !self.route_changed.load(Acquire);
                    let pass = self.automation_held.let_through(key, up, may_press);
                    self.payload.fetch_add(1, Release);
                    !pass
                }
            }
            RawInputEvent::Mouse {
                tag,
                message,
                point,
                injected,
                ..
            } if tag == self.tag && injected => {
                let Ok(mut pointer) = self.pointer.try_lock() else {
                    #[cfg(all(feature = "desk-probe", debug_assertions))]
                    self.desk_hook(event, None);
                    // A hook callback must never wait on the posting thread.
                    self.callback_slow.store(true, Release);
                    return true;
                };
                #[cfg(all(feature = "desk-probe", debug_assertions))]
                self.desk_hook(
                    event,
                    match message {
                        _ if pointer.awaits() => Some(Use::PointerEcho),
                        WM_MOUSEMOVE => Some(Use::MouseEcho),
                        _ => None,
                    },
                );
                if let Some(expected) = pointer.take_tagged() {
                    return self.route_pointer(expected, message, point);
                }
                if message == WM_MOUSEMOVE {
                    self.mouse.fetch_add(1, Release);
                }
                true
            }
            // In another window than the one that the piece is meant for.
            RawInputEvent::Focus {
                elsewhere: Some(window),
                ..
            } if window != self.route_hwnd.load(Acquire) => false,
            RawInputEvent::Foreground { event_tick } | RawInputEvent::Focus { event_tick, .. } => {
                let age = event_tick.wrapping_sub(self.route_start.load(Relaxed));
                if self.watching_route.load(Acquire) && age < (1 << 31) {
                    #[cfg(all(feature = "desk-probe", debug_assertions))]
                    self.desk_route(
                        if matches!(event, RawInputEvent::Focus { .. }) {
                            "focus_event"
                        } else {
                            "foreground_event"
                        },
                        age,
                    );
                    self.route_changed.store(true, Release);
                }
                false
            }
            RawInputEvent::Keyboard { event_tick, .. }
            | RawInputEvent::Mouse { event_tick, .. } => {
                if let Some(swallow) = self.untagged_pointer(event) {
                    return swallow;
                }
                // The person may have pressed this key or button before the
                // hooks started. Swallowing its release would leave it down.
                let release = match event {
                    RawInputEvent::Keyboard { up, .. } => up,
                    RawInputEvent::Mouse { message, .. } => is_button_release(message),
                    _ => false,
                };
                let swallow = !release && !self.only_watching.load(Acquire);
                if swallow {
                    // Raw Input may not see an event the routing hook suppresses.
                    // Invalidate continuity without recording a hook timestamp.
                    note_swallowed_foreign_input();
                    if self.hold_untagged_move(event) {
                        return true;
                    }
                }
                #[cfg(all(feature = "desk-probe", debug_assertions))]
                self.desk_hook(event, Some(Use::Person));
                let _ = self
                    .first_person
                    .set((event_tick, input_tick().wrapping_sub(event_tick)));
                self.person.store(now_ms(), Release);
                swallow
            }
        }
    }
}

#[cfg(test)]
struct ProbeFixture {
    posts: Arc<AtomicUsize>,
    // None scripts a keyboard-only echo; Some(false) scripts a rewritten tag.
    mouse_tagged: Option<bool>,
    // Another program's untagged no-op move at the same point, in the same window.
    foreign_move: bool,
    after: Option<(i32, i32)>,
    /// Someone touched the screen after the observer started.
    touched: bool,
    /// When this desk last had input, on the clock of [`now_ms`].
    last_input: Arc<AtomicU32>,
}

#[cfg(test)]
impl ProbeFixture {
    const START: (i32, i32) = (100, 100);
    const SCREEN: [i32; 4] = [0, 0, 200, 200];
}

pub(super) struct NativeObserver {
    record: Arc<Record>,
    #[cfg(not(test))]
    _hooks: InputHooks,
    #[cfg(test)]
    _hooks: Option<InputHooks>,
    #[cfg(test)]
    probe_fixture: Option<ProbeFixture>,
    /// The person's idle time when the observer started.
    idle: IdleReading,
    user_idle: UserIdleHistory,
    trail: Mutex<InputTrail>,
    held_at_start: bool,
    touches_at_start: u64,
    echo_at: OnceLock<Option<u64>>,
    lost: AtomicBool,
    drained: AtomicBool,
}

impl NativeObserver {
    pub(super) fn start(
        pid: u32,
        floor: impl FnOnce() -> bool,
        user_idle: &UserIdleHistory,
    ) -> Option<Arc<Self>> {
        // Our own events are about to move Windows' last-input time, which hides
        // what it says now. Ask before the hooks start, so that the wait for a
        // slow Raw Input thread holds up nobody's keys.
        let touches_at_start = count_touches(PUMP_LAG);
        let record = Arc::new(Record::new());
        let observer = Arc::clone(&record);
        let hooks = InputHooks::start(Some(pid), PUMP_START, move |event| {
            let started = Instant::now();
            let swallow = observer.observe(event);
            if !observer.pace.note(started.elapsed()) {
                observer.callback_slow.store(true, Release);
            }
            swallow
        });
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        if hooks.is_err() {
            cerebellum_windows::desk_note!("input_observer.start", "hooks_not_ready");
        }
        let hooks = hooks.ok()?;
        if !floor() {
            cerebellum_windows::desk_note!("input_observer.start", "recipient_recheck_refused");
            return None;
        }
        record.armed.store(true, Release);
        let last_input = last_input_tick();
        // The check before an action in the app in front has just sent a marker
        // of its own, and that isn't the person.
        let idle = persons_idle(user_idle, idle_since(persons_last_input(last_input)));
        // Mouse buttons use virtual keys 1–6. Reserved keys read as up.
        let held_at_start = (1..=254).any(async_key_down);
        cerebellum_windows::desk_note!(
            "input_observer.start",
            "windows_idle={:?} without_our_marker={:?} persons_idle={idle:?} raw_input_idle={:?} held={held_at_start} touches={touches_at_start}",
            idle_since(last_input),
            idle_since(persons_last_input(last_input)),
            idle_since(cerebellum_windows::last_raw_input_tick())
        );
        Some(Arc::new(Self {
            record,
            #[cfg(not(test))]
            _hooks: hooks,
            #[cfg(test)]
            _hooks: Some(hooks),
            #[cfg(test)]
            probe_fixture: None,
            idle,
            user_idle: Arc::clone(user_idle),
            trail: Mutex::new(InputTrail::new(last_input)),
            held_at_start,
            touches_at_start,
            echo_at: OnceLock::new(),
            lost: AtomicBool::new(false),
            drained: AtomicBool::new(false),
        }))
    }

    #[cfg(test)]
    pub(super) fn keyboard_only_probe_for_test(posts: Arc<AtomicUsize>) -> Arc<Self> {
        Self::probe_for_test(ProbeFixture {
            posts,
            mouse_tagged: None,
            foreign_move: false,
            after: None,
            touched: false,
            last_input: Arc::default(),
        })
    }

    /// An observer whose hooks work, on a desk that last had input at
    /// `last_input`. Its marker moves that time as Windows does.
    #[cfg(test)]
    pub(super) fn on_desk_for_test(
        last_input: &Arc<AtomicU32>,
        user_idle: &UserIdleHistory,
    ) -> Arc<Self> {
        let mut observer = Self::probe_for_test(ProbeFixture {
            posts: Arc::default(),
            mouse_tagged: Some(true),
            foreign_move: false,
            after: None,
            touched: false,
            last_input: Arc::clone(last_input),
        });
        let started = Arc::get_mut(&mut observer).expect("a new fixture has one owner");
        let last = last_input.load(Acquire);
        let idle = IdleReading::Milliseconds(u64::from((now_ms() as u32).wrapping_sub(last)));
        started.idle = persons_idle(user_idle, idle);
        started.user_idle = Arc::clone(user_idle);
        started.trail = Mutex::new(InputTrail::new(Some(last)));
        observer
    }

    /// The person presses a key, as the hooks and Windows' last-input time
    /// show it. Returns whether the hooks kept it from their app.
    #[cfg(test)]
    pub(super) fn person_types_for_test(&self) -> bool {
        let fixture = self.probe_fixture.as_ref().expect("only on a fixture");
        fixture.last_input.store(now_ms() as u32, Release);
        self.record.observe(RawInputEvent::Keyboard {
            tag: 0,
            key: 0x41,
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            message: 0x0100,
            flags: 0,
            up: false,
            injected: false,
            event_tick: 0,
        })
    }

    #[cfg(test)]
    pub(super) fn only_watches_for_test(&self) -> bool {
        self.record.only_watching.load(Acquire)
    }

    #[cfg(test)]
    pub(super) fn moved_pointer_probe_for_test(posts: Arc<AtomicUsize>) -> Arc<Self> {
        Self::probe_for_test(ProbeFixture {
            posts,
            mouse_tagged: Some(true),
            foreign_move: false,
            after: Some((ProbeFixture::START.0 + 1, ProbeFixture::START.1)),
            touched: false,
            last_input: Arc::default(),
        })
    }

    #[cfg(test)]
    pub(super) fn touched_for_test() -> Arc<Self> {
        let mut observer = Self::keyboard_only_probe_for_test(Arc::default());
        Self::touch_for_test(&mut observer);
        observer
    }

    /// Someone touches the screen, which no hook reports.
    #[cfg(test)]
    pub(super) fn touch_for_test(observer: &mut Arc<Self>) {
        Arc::get_mut(observer)
            .and_then(|observer| observer.probe_fixture.as_mut())
            .expect("a new fixture has one owner")
            .touched = true;
    }

    #[cfg(test)]
    pub(super) fn held_button_for_test(posts: Arc<AtomicUsize>) -> Arc<Self> {
        let mut observer = Self::keyboard_only_probe_for_test(posts);
        Arc::get_mut(&mut observer)
            .expect("a new fixture has one owner")
            .held_at_start = true;
        observer
    }

    #[cfg(test)]
    fn probe_for_test(fixture: ProbeFixture) -> Arc<Self> {
        assert_eq!(
            ECHO_MS, 30,
            "keep the hosted mouse check on the observer's deadline"
        );
        let record = Arc::new(Record::new());
        record.armed.store(true, Release);
        Arc::new(Self {
            record,
            _hooks: None,
            probe_fixture: Some(fixture),
            idle: IdleReading::Milliseconds(crate::dispatch::OBSERVED_DISPATCH_IDLE_MS + 1),
            user_idle: Arc::default(),
            trail: Mutex::new(InputTrail::new(None)),
            held_at_start: false,
            touches_at_start: 0,
            echo_at: OnceLock::new(),
            lost: AtomicBool::new(false),
            drained: AtomicBool::new(false),
        })
    }

    pub(super) fn person(&self) -> bool {
        self.record.person.load(Acquire) != NEVER
    }

    /// Whether someone has touched the screen since this observer started. The
    /// sink needs no time to catch up here: what it is late with is a key or
    /// the mouse, which the hooks have already reported as the person.
    pub(super) fn touched(&self) -> bool {
        #[cfg(test)]
        if let Some(fixture) = &self.probe_fixture {
            return fixture.touched;
        }
        count_touches(Duration::ZERO) != self.touches_at_start
    }

    /// Windows' last-input time, and the time now on the same clock.
    fn ticks(&self) -> (Option<u32>, u32) {
        #[cfg(test)]
        if let Some(fixture) = &self.probe_fixture {
            return (Some(fixture.last_input.load(Acquire)), now_ms() as u32);
        }
        let last = last_input_tick();
        (last, input_tick())
    }

    fn trail(&self) -> MutexGuard<'_, InputTrail> {
        self.trail.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What we are about to send will be the last input that Windows knows of,
    /// so what the idle history holds about an earlier marker no longer applies.
    /// Only a sequence that sent nothing else records its marker afterwards.
    fn clear_idle_history(&self) {
        lock_idle(&self.user_idle).clear_carry();
    }

    /// The sequence is over: from here on the person's input passes, and is only
    /// noticed.
    pub(super) fn only_watch(&self) {
        self.record.only_watching.store(true, Release);
    }

    pub(super) fn held(&self) -> bool {
        self.held_at_start
    }

    pub(super) fn lost(&self) -> bool {
        self.lost.load(Acquire) || self.record.callback_slow.load(Acquire)
    }

    #[cfg(all(feature = "desk-probe", debug_assertions))]
    pub(super) fn desk_lose_coverage(&self) {
        self.lost.store(true, Release);
    }

    pub(super) fn track_route(&self, hwnd: u32) {
        self.record.watching_route.store(false, Release);
        self.record.route_changed.store(false, Relaxed);
        self.record.route_start.store(input_tick(), Relaxed);
        self.record.route_hwnd.store(hwnd, Release);
        self.record.watching_route.store(true, Release);
    }

    pub(super) fn route_changed(&self) -> bool {
        self.record.route_changed.load(Acquire)
    }

    /// The keys our own events pressed and the hook has not seen released.
    pub(super) fn automation_held(&self) -> &HeldKeys {
        &self.record.automation_held
    }

    pub(super) fn stop_tracking_route(&self) {
        self.record.watching_route.store(false, Release);
        self.record.route_hwnd.store(0, Release);
    }

    pub(super) fn post(&self, events: &[RawInputPost]) -> usize {
        #[cfg(test)]
        assert!(self.probe_fixture.is_none(), "fixture cannot post payload");
        self.clear_idle_history();
        post_own(|| post_input(self.record.tag, events))
    }

    fn post_heartbeat(&self, mouse: RawInputPost) -> usize {
        self.clear_idle_history();
        let (last_input, now) = self.ticks();
        self.trail().before_marker(last_input, now);
        #[cfg(test)]
        if let Some(fixture) = &self.probe_fixture {
            assert!(matches!(mouse, RawInputPost::AbsoluteMouseProbe { .. }));
            fixture.posts.fetch_add(2, Relaxed);
            fixture.last_input.store(now_ms() as u32, Release);
            if let Some(tagged) = fixture.mouse_tagged {
                assert!(self.record.observe(RawInputEvent::Mouse {
                    tag: if tagged { self.record.tag } else { 0 },
                    message: WM_MOUSEMOVE,
                    point: ProbeFixture::START,
                    data: 0,
                    flags: 1,
                    injected: true,
                    event_tick: 0,
                },));
            }
            if fixture.foreign_move {
                assert!(self.record.observe(RawInputEvent::Mouse {
                    tag: 0,
                    message: WM_MOUSEMOVE,
                    point: ProbeFixture::START,
                    data: 0,
                    flags: 1,
                    injected: true,
                    event_tick: 0,
                },));
            }
            assert!(self.record.observe(RawInputEvent::Keyboard {
                tag: self.record.heartbeat_tag,
                key: u32::from(UNASSIGNED),
                #[cfg(all(feature = "desk-probe", debug_assertions))]
                message: 0x0101,
                flags: 0x90,
                up: true,
                injected: true,
                event_tick: 0,
            },));
            return 2;
        }
        post_own(|| {
            post_tagged_input([
                (self.record.tag, mouse),
                (self.record.heartbeat_tag, MARKER),
            ])
        })
    }

    fn probe_position(&self) -> Option<(i32, i32)> {
        #[cfg(test)]
        if let Some(fixture) = &self.probe_fixture {
            return Some(if fixture.posts.load(Relaxed) == 0 {
                ProbeFixture::START
            } else {
                fixture.after.unwrap_or(ProbeFixture::START)
            });
        }
        cursor_position().ok()
    }

    fn probe_screen(&self) -> [i32; 4] {
        #[cfg(test)]
        if self.probe_fixture.is_some() {
            return ProbeFixture::SCREEN;
        }
        virtual_screen()
    }

    pub(super) fn counts(&self) -> (usize, usize) {
        (
            self.record.marker.load(Acquire),
            self.record.payload.load(Acquire),
        )
    }

    /// Send one pointer event and the marker behind it. Both go in one
    /// `SendInput` call, because Windows lets no other input in between.
    /// Returns how many of the two Windows took.
    pub(super) fn post_pointer(&self, event: RawInputPost, echo: PointerEcho) -> usize {
        self.record.pointer_passed.store(false, Relaxed);
        {
            let Ok(mut pointer) = self.record.pointer.lock() else {
                return 0;
            };
            pointer.expect(echo);
        }
        self.post(&[event, MARKER])
    }

    pub(super) fn pointer_passed(&self) -> bool {
        self.record.pointer_passed.load(Acquire)
    }

    pub(super) fn fence(&self, before: (usize, usize), posted: usize, until_ms: u64) -> bool {
        // The callback for the tagged marker follows routing of the preceding
        // events. Counting payload callbacks alone cannot show that.
        let arrived = || {
            let (marker, payload) = self.counts();
            marker == before.0 + 1 && payload == before.1 + posted
        };
        // The bracket's time can be over once `SendInput` returns. The echoes
        // that have come by then still show that nothing was missed.
        let observed =
            wait_until(until_ms.min(now_ms().saturating_add(ECHO_MS)), arrived) || arrived();
        if !observed || self.lost() {
            self.lost.store(true, Release);
            return false;
        }
        true
    }

    #[cfg(all(feature = "desk-probe", debug_assertions))]
    fn desk_probe_result(&self, stage: &'static str, posted: Option<usize>, matched: bool) {
        if let Some(desk) = &self.record.desk {
            let _ = desk.probe.set(desk::ProbeResult {
                stage,
                posted,
                matched_before_deadline: matched,
                echo_counts_at_decision: posted.map(|_| {
                    (
                        self.record.mouse.load(Acquire),
                        self.record.marker.load(Acquire),
                    )
                }),
            });
        }
    }
}

fn lock_idle(user_idle: &UserIdleHistory) -> MutexGuard<'_, UserIdleEstimator> {
    user_idle.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The person's idle time behind `idle`, a reading of Windows' own that was
/// taken just now and counts our markers as well.
fn persons_idle(user_idle: &UserIdleHistory, idle: IdleReading) -> IdleReading {
    lock_idle(user_idle).user_idle(idle, crate::fronting_clock::now())
}

fn wait_until(until_ms: u64, read: impl Fn() -> bool) -> bool {
    loop {
        if now_ms() > until_ms {
            return false;
        }
        if read() {
            return true;
        }
        #[cfg(test)]
        if crate::fronting_clock::advance(Duration::from_millis(1)) {
            continue;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

impl Drop for NativeObserver {
    fn drop(&mut self) {
        self.record.armed.store(false, Release);
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        if let Some(desk) = &self.record.desk {
            desk.finish(
                self.counts(),
                self.record.callback_slow.load(Acquire),
                self.record.pace.slowest(),
                self.lost(),
                self.record.fallback_accepted.load(Acquire),
            );
        }
    }
}

impl Observer for NativeObserver {
    fn may_front(&self) -> bool {
        // The hooks don't see a touch, and once the application is in front
        // nothing keeps a tap away from it.
        !self.person() && !self.lost() && !self.held() && !self.touched()
    }

    fn idle(&self) -> IdleReading {
        self.idle
    }

    fn idle_history(&self) -> Option<&UserIdleHistory> {
        Some(&self.user_idle)
    }

    fn marker_tail_evidence(&self) -> Option<MarkerTailEvidence> {
        // The sequence is over. What the person types while we only watch
        // passes, however the sequence ended. If their application is back in
        // front, or never left, their keys belong to it. If the sequence was
        // stopped or their application didn't come back, the target may still
        // be in front and get a few of their letters. We accept that: the hooks
        // can stay for seconds after a failed return, and a keyboard that seems
        // dead for that long is worse. Letters that the hooks keep back are lost
        // in any case.
        self.only_watch();
        let alone = !self.lost() && !self.person() && !self.touched();
        let (last_input, now) = self.ticks();
        Some(self.trail().tail_evidence(alone, last_input, now))
    }

    #[cfg(all(feature = "desk-probe", debug_assertions))]
    fn desk_consumed(&self, phase: &'static str) {
        if let Some(desk) = &self.record.desk {
            if self.record.first_person().is_some() {
                desk.consumed(phase);
            }
        }
    }

    fn drain(&self) -> Vec<SourcedInputEvent> {
        if let Some(&(tick, platform)) = self
            .record
            .first_person()
            .filter(|_| !self.drained.swap(true, AcqRel))
        {
            vec![SourcedInputEvent {
                source_unix_process_id: 0,
                detection_latency_ms: input_tick().wrapping_sub(tick),
                platform_delivery_latency_ms: Some(platform),
            }]
        } else {
            Vec::new()
        }
    }

    fn probe(&self) -> HeartbeatProbe {
        let stamp = now_ms();
        let marker = HeartbeatMarker::new(self.record.tag as u64);
        let our_pid = i64::from(std::process::id());
        if self.person() {
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            self.desk_probe_result("person_before_probe", None, false);
            return HeartbeatProbe {
                marker,
                posted_at_ms: stamp,
                our_pid,
            };
        }
        let echo = self.echo_at.get_or_init(|| {
            if self.held() {
                #[cfg(all(feature = "desk-probe", debug_assertions))]
                self.desk_probe_result("held_input", None, false);
                return None;
            }
            let screen = self.probe_screen();
            let Some(before) = self.probe_position() else {
                #[cfg(all(feature = "desk-probe", debug_assertions))]
                self.desk_probe_result("cursor_unreadable_before", None, false);
                return None;
            };
            let Some(mouse) = absolute_mouse_probe(before, screen) else {
                #[cfg(all(feature = "desk-probe", debug_assertions))]
                self.desk_probe_result("cursor_outside_probe_grid", None, false);
                return None;
            };
            if self.person() {
                #[cfg(all(feature = "desk-probe", debug_assertions))]
                self.desk_probe_result("person_before_post", None, false);
                return None;
            }
            let deadline = stamp.saturating_add(ECHO_MS);
            *self.record.heartbeat.lock().ok()? =
                Some(Window::new(before, self.record.heartbeat_tag, deadline));
            let posted = self.post_heartbeat(mouse);
            let echo = (posted == 2
                && wait_until(deadline, || {
                    let mouse = self.record.mouse.load(Acquire);
                    self.record.marker.load(Acquire) == 1
                        && (mouse == 1 || (mouse == 0 && self.record.fallback_ready.load(Acquire)))
                }))
            .then(|| {
                self.trail().marker_seen(self.ticks().1);
                now_ms()
            });
            self.record.finish_heartbeat(posted)?;
            let echo = echo.filter(|_| self.record.mouse.load(Acquire) == 1);
            let Some(after) = self.probe_position() else {
                #[cfg(all(feature = "desk-probe", debug_assertions))]
                self.desk_probe_result("cursor_unreadable_after", Some(posted), echo.is_some());
                return None;
            };
            if after != before {
                // Treat unexplained movement as person input, not a position to undo.
                self.record.person.store(now_ms(), Release);
                #[cfg(all(feature = "desk-probe", debug_assertions))]
                self.desk_probe_result("cursor_moved", Some(posted), echo.is_some());
                return None;
            }
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            self.desk_probe_result(
                if echo.is_some() {
                    "matched"
                } else if posted != 2 {
                    "post_incomplete"
                } else {
                    "echo_deadline"
                },
                Some(posted),
                echo.is_some(),
            );
            echo
        });
        if echo.is_none() {
            self.lost.store(true, Release);
        }
        HeartbeatProbe {
            marker,
            posted_at_ms: echo.unwrap_or(stamp),
            our_pid,
        }
    }

    fn echo(&self, probe: HeartbeatProbe, watcher: &mut SeizeWatcher) -> HeartbeatObservation {
        let events = self.drain();
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        if !events.is_empty() {
            self.desk_consumed("heartbeat_echo");
        }
        crate::dispatch::observe_drained_events(watcher, events, probe.our_pid, 0);
        if self.lost() || !matches!(self.echo_at.get(), Some(Some(_))) {
            HeartbeatObservation::Missed
        } else {
            HeartbeatObservation::Seen {
                marker: probe.marker,
                source_unix_process_id: probe.our_pid,
                observed_at_ms: probe.posted_at_ms,
            }
        }
    }

    fn snapshot(&self) -> Option<HardwareInputSnapshot> {
        (!self.lost()).then(|| {
            let last = self.record.person.load(Acquire);
            HardwareInputSnapshot {
                coverage_start_ms: self.record.coverage_start,
                last_input_ms: (last != NEVER).then_some(last),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passes_only_the_pending_raw_input_watch_marker_through_the_hook() {
        let record = Record::new();
        record.armed.store(true, Release);
        let key = |tag, up| RawInputEvent::Keyboard {
            tag,
            key: u32::from(UNASSIGNED),
            // The low-level hook reports WM_KEYUP (0x0101) for a release and
            // WM_KEYDOWN (0x0100) for a press; the observer under test ignores
            // the message and only distinguishes them through `up`.
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            message: if up { 0x0101 } else { 0x0100 },
            flags: 0,
            up,
            injected: true,
            event_tick: input_tick(),
        };
        super::super::super::person_input::with_test_marker(|tag| {
            assert!(!record.observe(key(tag, true)));
            assert_eq!(record.person.load(Acquire), NEVER);
            assert_eq!(record.marker.load(Acquire), 0);
            assert!(record.observe(key(record.tag, true)));
            assert_eq!(record.marker.load(Acquire), 1);
            assert!(record.observe(key(tag, false)));
            assert_ne!(record.person.load(Acquire), NEVER);
        });
    }

    #[test]
    fn the_persons_own_releases_pass_and_still_count_as_their_input() {
        let observes = |event| {
            let record = Record::new();
            record.armed.store(true, Release);
            let swallowed = record.observe(event);
            assert_ne!(record.person.load(Acquire), NEVER);
            swallowed
        };
        for (up, message, swallowed) in [
            (true, 0x0202, false),
            (true, 0x0205, false),
            (true, 0x020C, false),
            (false, 0x0201, true),
            (false, WM_MOUSEMOVE, true),
        ] {
            assert_eq!(
                observes(RawInputEvent::Mouse {
                    tag: 0,
                    message,
                    point: (1, 1),
                    data: 0,
                    flags: 0,
                    injected: false,
                    event_tick: 0,
                }),
                swallowed
            );
            // Key remappers inject the person's releases.
            for injected in [false, true] {
                assert_eq!(
                    observes(RawInputEvent::Keyboard {
                        tag: 0,
                        key: 0xA2,
                        #[cfg(all(feature = "desk-probe", debug_assertions))]
                        message: if up { 0x0101 } else { 0x0100 },
                        flags: 0,
                        up,
                        injected,
                        event_tick: 0,
                    }),
                    !up
                );
            }
        }
    }

    /// A Store app's window belongs to Windows, so a focus in there is known by
    /// the window that the piece is meant for, not by the app's process.
    #[test]
    fn a_focus_in_the_addressed_window_ends_the_piece_whoever_owns_it() {
        for (elsewhere, ends) in [(None, true), (Some(7), true), (Some(8), false)] {
            let record = Record::new();
            record.armed.store(true, Release);
            record.route_hwnd.store(7, Release);
            record.route_start.store(100, Relaxed);
            record.watching_route.store(true, Release);
            assert!(!record.observe(RawInputEvent::Focus {
                event_tick: 101,
                elsewhere,
            }));
            assert_eq!(record.route_changed.load(Acquire), ends, "{elsewhere:?}");
        }
    }

    #[test]
    fn our_release_passes_when_the_addressed_window_is_no_longer_in_front() {
        let record = Record::new();
        record.armed.store(true, Release);
        // Route 0 never matches the window in front.
        let release = RawInputEvent::Keyboard {
            tag: record.tag,
            key: 0xA4,
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            message: 0x0101,
            flags: 0,
            up: true,
            injected: true,
            event_tick: 0,
        };
        assert!(record.observe(release), "a release without our press");
        assert!(record.automation_held.let_through(0xA4, false, true));
        assert!(!record.observe(release));
        assert!(!record.automation_held.any());
        assert!(record.route_changed.load(Acquire));
    }

    #[test]
    fn the_paired_release_sent_after_a_batch_passes_and_is_not_the_person() {
        let record = Record::new();
        record.armed.store(true, Release);
        let event = |up| RawInputEvent::Keyboard {
            tag: process_input_tag() as usize,
            key: 0xA4,
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            message: if up { 0x0101 } else { 0x0100 },
            flags: 0,
            up,
            injected: true,
            event_tick: 0,
        };
        assert!(!record.observe(event(true)));
        assert_eq!(record.person.load(Acquire), NEVER);
        // This process never sends a press with that tag.
        assert!(record.observe(event(false)));
        assert_ne!(record.person.load(Acquire), NEVER);
    }

    #[test]
    fn rewritten_mouse_tag_still_proves_the_native_observers_liveness() {
        crate::fronting_clock::FakeClock::frozen().run(|| {
            let posts = Arc::new(AtomicUsize::new(0));
            let observer = NativeObserver::probe_for_test(ProbeFixture {
                posts: Arc::clone(&posts),
                mouse_tagged: Some(false),
                foreign_move: false,
                after: None,
                touched: false,
                last_input: Arc::default(),
            });
            observer.probe();
            assert_ne!(observer.record.tag, observer.record.heartbeat_tag);
            assert_eq!(posts.load(Relaxed), 2);
            assert_eq!(observer.record.mouse.load(Acquire), 1);
            assert!(observer.record.fallback_accepted.load(Acquire));
            assert!(!observer.lost());
            assert!(!observer.person());
            assert!(observer.drain().is_empty());
        });
    }

    #[test]
    fn an_exact_untagged_move_beside_our_tagged_echo_is_person_input() {
        crate::fronting_clock::FakeClock::frozen().run(|| {
            let observer = NativeObserver::probe_for_test(ProbeFixture {
                posts: Arc::new(AtomicUsize::new(0)),
                mouse_tagged: Some(true),
                foreign_move: true,
                after: None,
                touched: false,
                last_input: Arc::default(),
            });
            observer.probe();
            assert_eq!(observer.record.mouse.load(Acquire), 1);
            // Set exactly where the acceptance counter is incremented; the global
            // counter itself is shared with tests running in parallel.
            assert!(!observer.record.fallback_accepted.load(Acquire));
            assert!(observer.person());
        });
    }

    #[test]
    fn windows_own_move_without_its_tag_is_ours_only_after_this_observers_own_proof() {
        let there = (120, 140);
        let moved = |injected| RawInputEvent::Mouse {
            tag: 0,
            message: WM_MOUSEMOVE,
            point: there,
            data: 0,
            flags: 0,
            injected,
            event_tick: 0,
        };
        let marker = |tag| RawInputEvent::Keyboard {
            tag,
            key: u32::from(UNASSIGNED),
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            message: 0x0101,
            flags: 0,
            up: true,
            injected: true,
            event_tick: 0,
        };
        // On a machine that keeps tags, an event without ours is the person's.
        for tags_kept in [false, true] {
            for (injected, after_marker) in [(true, false), (false, false), (true, true)] {
                crate::fronting_clock::FakeClock::frozen().run(|| {
                    let observer = NativeObserver::probe_for_test(ProbeFixture {
                        posts: Arc::default(),
                        mouse_tagged: Some(tags_kept),
                        foreign_move: false,
                        after: None,
                        touched: false,
                        last_input: Arc::default(),
                    });
                    observer.probe();
                    observer.record.pointer.lock().unwrap().expect(PointerEcho {
                        message: WM_MOUSEMOVE,
                        point: there,
                        wheel: None,
                        release: false,
                    });
                    if after_marker {
                        observer.record.observe(marker(observer.record.tag));
                    }
                    observer.record.observe(moved(injected));
                    let ours = !tags_kept && injected && !after_marker;
                    assert_eq!(observer.person(), !ours);
                    assert_eq!(observer.counts().1, usize::from(ours));
                    // A second one is the person's in any case.
                    observer.record.observe(moved(injected));
                    assert!(observer.person());
                    assert_eq!(observer.counts().1, usize::from(ours));
                });
            }
        }
    }
}
