//! Sequence-local observation of global Windows input.
//!
//! A program can imitate a no-op move at the cursor's own pixel within the
//! heartbeat window; it can't hide a real move.

use super::super::observer_heartbeat::Window;
use super::super::person_input::{
    is_person_input_heartbeat, note_swallowed_foreign_input, process_input_tag,
};
use super::super::*;
use super::{now_ms, Observer};
use crate::dispatch::{
    HardwareInputSnapshot, HeartbeatMarker, HeartbeatObservation, HeartbeatProbe, SeizeWatcher,
    SourcedInputEvent,
};
use cerebellum_windows::{
    absolute_mouse_probe, async_key_down, cursor_position, foreground_window_number, input_tick,
    last_input_tick, post_input, post_tagged_input, virtual_screen, InputHooks, RawInputEvent,
    RawInputPost,
};
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[cfg(all(feature = "desk-probe", debug_assertions))]
mod desk;
#[cfg(all(feature = "desk-probe", debug_assertions))]
use super::super::observer_desk_events::Use;

pub(super) const PUMP_START: Duration = Duration::from_millis(150);
const ECHO_MS: u64 = 30;
const CALLBACK_BUDGET: Duration = Duration::from_millis(2);
const UNASSIGNED: u16 = 0xE8;
const WM_MOUSEMOVE: u32 = 0x0200;
const NEVER: u64 = u64::MAX;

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
    automation_held: AtomicUsize,
    callback_slow: AtomicBool,
    pointer: Mutex<Option<PointerEcho>>,
    pointer_passed: AtomicBool,
    #[cfg(all(feature = "desk-probe", debug_assertions))]
    desk: Option<desk::Diagnostics>,
}

struct PendingMove {
    arrived_ms: u64,
    delivery: (u32, u32),
    first: bool,
}

#[derive(Clone, Copy)]
pub(super) struct PointerEcho {
    pub(super) message: u32,
    pub(super) point: (i32, i32),
    pub(super) release: bool,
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
            automation_held: AtomicUsize::new(0),
            callback_slow: AtomicBool::new(false),
            pointer: Mutex::new(None),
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

    fn observe(&self, event: RawInputEvent, held: &std::cell::RefCell<Vec<u32>>) -> bool {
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
                    self.marker.fetch_add(1, Release);
                    true
                } else {
                    #[cfg(all(feature = "desk-probe", debug_assertions))]
                    self.desk_hook(event, None);
                    let hwnd = self.route_hwnd.load(Acquire);
                    let same_window = hwnd != 0 && foreground_window_number() == Some(hwnd);
                    if !same_window {
                        self.route_changed.store(true, Release);
                    }
                    let mut held = held.borrow_mut();
                    let pass = if !same_window {
                        false
                    } else if up {
                        held.iter().rposition(|vk| *vk == key).is_some_and(|index| {
                            held.remove(index);
                            true
                        })
                    } else if self.person.load(Acquire) != NEVER || self.route_changed.load(Acquire)
                    {
                        false
                    } else {
                        held.push(key);
                        true
                    };
                    self.automation_held.store(held.len(), Release);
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
                    (pointer.is_none() && message == WM_MOUSEMOVE).then_some(Use::MouseEcho),
                );
                if let Some(expected) = pointer.take() {
                    let foreground = self.route_hwnd.load(Acquire);
                    let matches = message == expected.message
                        && point == expected.point
                        && foreground != 0
                        && foreground_window_number() == Some(foreground);
                    if !matches {
                        self.route_changed.store(true, Release);
                    }
                    let pass = matches
                        && (expected.release
                            || (self.person.load(Acquire) == NEVER
                                && !self.route_changed.load(Acquire)));
                    self.pointer_passed.store(pass, Release);
                    self.payload.fetch_add(1, Release);
                    return !pass;
                }
                if message == WM_MOUSEMOVE {
                    self.mouse.fetch_add(1, Release);
                }
                true
            }
            RawInputEvent::Foreground { event_tick } | RawInputEvent::Focus { event_tick } => {
                if self.watching_route.load(Acquire)
                    && event_tick.wrapping_sub(self.route_start.load(Relaxed)) < (1 << 31)
                {
                    self.route_changed.store(true, Release);
                }
                false
            }
            RawInputEvent::Keyboard { event_tick, .. }
            | RawInputEvent::Mouse { event_tick, .. } => {
                // Raw Input may not see an event the routing hook suppresses.
                // Invalidate continuity without recording a hook timestamp.
                note_swallowed_foreign_input();
                if self.hold_untagged_move(event) {
                    return true;
                }
                #[cfg(all(feature = "desk-probe", debug_assertions))]
                self.desk_hook(event, Some(Use::Person));
                let _ = self
                    .first_person
                    .set((event_tick, input_tick().wrapping_sub(event_tick)));
                self.person.store(now_ms(), Release);
                true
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
    idle: IdleReading,
    held_at_start: bool,
    echo_at: OnceLock<Option<u64>>,
    lost: AtomicBool,
    drained: AtomicBool,
}

impl NativeObserver {
    pub(super) fn start(pid: u32, floor: impl FnOnce() -> bool) -> Option<Arc<Self>> {
        let record = Arc::new(Record::new());
        let observer = Arc::clone(&record);
        let held = std::cell::RefCell::new(Vec::with_capacity(4));
        let hooks = InputHooks::start(Some(pid), PUMP_START, move |event| {
            let started = Instant::now();
            let swallow = observer.observe(event, &held);
            if started.elapsed() > CALLBACK_BUDGET {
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
        let idle = last_input_tick()
            .map(|last| IdleReading::Milliseconds(u64::from(input_tick().wrapping_sub(last))))
            .unwrap_or(IdleReading::Unreadable(IdleUnreadable::TableUnavailable));
        // Mouse buttons use virtual keys 1–6. Reserved keys read as up.
        let held_at_start = (1..=254).any(async_key_down);
        Some(Arc::new(Self {
            record,
            #[cfg(not(test))]
            _hooks: hooks,
            #[cfg(test)]
            _hooks: Some(hooks),
            #[cfg(test)]
            probe_fixture: None,
            idle,
            held_at_start,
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
        })
    }

    #[cfg(test)]
    pub(super) fn moved_pointer_probe_for_test(posts: Arc<AtomicUsize>) -> Arc<Self> {
        Self::probe_for_test(ProbeFixture {
            posts,
            mouse_tagged: Some(true),
            foreign_move: false,
            after: Some((ProbeFixture::START.0 + 1, ProbeFixture::START.1)),
        })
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
            held_at_start: false,
            echo_at: OnceLock::new(),
            lost: AtomicBool::new(false),
            drained: AtomicBool::new(false),
        })
    }

    pub(super) fn person(&self) -> bool {
        self.record.person.load(Acquire) != NEVER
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

    pub(super) fn automation_held(&self) -> bool {
        self.record.automation_held.load(Acquire) != 0
    }

    pub(super) fn stop_tracking_route(&self) {
        self.record.watching_route.store(false, Release);
        self.record.route_hwnd.store(0, Release);
    }

    pub(super) fn post(&self, events: &[RawInputPost]) -> usize {
        #[cfg(test)]
        assert!(self.probe_fixture.is_none(), "fixture cannot post payload");
        post_input(self.record.tag, events)
    }

    fn post_heartbeat(&self, mouse: RawInputPost) -> usize {
        #[cfg(test)]
        if let Some(fixture) = &self.probe_fixture {
            assert!(matches!(mouse, RawInputPost::AbsoluteMouseProbe { .. }));
            fixture.posts.fetch_add(2, Relaxed);
            let held = std::cell::RefCell::new(Vec::new());
            if let Some(tagged) = fixture.mouse_tagged {
                assert!(self.record.observe(
                    RawInputEvent::Mouse {
                        tag: if tagged { self.record.tag } else { 0 },
                        message: WM_MOUSEMOVE,
                        point: ProbeFixture::START,
                        flags: 1,
                        injected: true,
                        event_tick: 0,
                    },
                    &held,
                ));
            }
            if fixture.foreign_move {
                assert!(self.record.observe(
                    RawInputEvent::Mouse {
                        tag: 0,
                        message: WM_MOUSEMOVE,
                        point: ProbeFixture::START,
                        flags: 1,
                        injected: true,
                        event_tick: 0,
                    },
                    &held,
                ));
            }
            assert!(self.record.observe(
                RawInputEvent::Keyboard {
                    tag: self.record.heartbeat_tag,
                    key: u32::from(UNASSIGNED),
                    #[cfg(all(feature = "desk-probe", debug_assertions))]
                    message: 0x0101,
                    flags: 0x90,
                    up: true,
                    injected: true,
                    event_tick: 0,
                },
                &held,
            ));
            return 2;
        }
        post_tagged_input([
            (self.record.tag, mouse),
            (self.record.heartbeat_tag, MARKER),
        ])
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

    pub(super) fn post_pointer(&self, event: RawInputPost, echo: PointerEcho) -> bool {
        self.record.pointer_passed.store(false, Relaxed);
        {
            let Ok(mut pointer) = self.record.pointer.lock() else {
                return false;
            };
            *pointer = Some(echo);
        }
        self.post(&[event]) == 1
    }

    pub(super) fn pointer_passed(&self) -> bool {
        self.record.pointer_passed.load(Acquire)
    }

    pub(super) fn fence(&self, before: (usize, usize), posted: usize, until_ms: u64) -> bool {
        // The callback for the tagged marker follows routing of the preceding
        // events. Counting payload callbacks alone cannot show that.
        let observed = wait_until(until_ms.min(now_ms().saturating_add(ECHO_MS)), || {
            let (marker, payload) = self.counts();
            marker == before.0 + 1 && payload == before.1 + posted
        });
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
                self.record.callback_slow.load(Acquire),
                self.lost(),
                self.record.fallback_accepted.load(Acquire),
            );
        }
    }
}

impl Observer for NativeObserver {
    fn may_front(&self) -> bool {
        !self.person() && !self.lost() && !self.held()
    }

    fn idle(&self) -> IdleReading {
        self.idle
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
            .then(now_ms);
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
        let held = std::cell::RefCell::new(Vec::new());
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
            assert!(!record.observe(key(tag, true), &held));
            assert_eq!(record.person.load(Acquire), NEVER);
            assert_eq!(record.marker.load(Acquire), 0);
            assert!(record.observe(key(record.tag, true), &held));
            assert_eq!(record.marker.load(Acquire), 1);
            assert!(record.observe(key(tag, false), &held));
            assert_ne!(record.person.load(Acquire), NEVER);
        });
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
            });
            observer.probe();
            assert_eq!(observer.record.mouse.load(Acquire), 1);
            // Set exactly where the acceptance counter is incremented; the global
            // counter itself is shared with tests running in parallel.
            assert!(!observer.record.fallback_accepted.load(Acquire));
            assert!(observer.person());
        });
    }
}
