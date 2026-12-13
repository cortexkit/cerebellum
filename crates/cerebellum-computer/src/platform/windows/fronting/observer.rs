//! Sequence-local observation of global Windows input.

use super::super::*;
use super::{now_ms, Observer};
use crate::dispatch::{
    HardwareInputSnapshot, HeartbeatMarker, HeartbeatObservation, HeartbeatProbe, SeizeWatcher,
    SourcedInputEvent,
};
use cerebellum_windows::{
    absolute_mouse_probe, async_key_down, cursor_position, foreground_window_number, input_tick,
    last_input_tick, post_input, virtual_screen, InputHooks, RawInputEvent, RawInputPost,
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
    armed: AtomicBool,
    coverage_start: u64,
    person: AtomicU64,
    first_person: OnceLock<(u32, u32)>,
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

#[derive(Clone, Copy)]
pub(super) struct PointerEcho {
    pub(super) message: u32,
    pub(super) point: (i32, i32),
    pub(super) release: bool,
}

impl Record {
    fn new() -> Self {
        static NONCE_COUNTER: AtomicUsize = AtomicUsize::new(0);
        let tag = RandomState::new().hash_one(NONCE_COUNTER.fetch_add(1, Relaxed)) as usize | 1;
        Self {
            tag,
            armed: AtomicBool::new(false),
            coverage_start: now_ms(),
            person: AtomicU64::new(NEVER),
            first_person: OnceLock::new(),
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
            desk.observe(event, self.tag, used_as);
        }
    }

    fn observe(&self, event: RawInputEvent, held: &std::cell::RefCell<Vec<u32>>) -> bool {
        if !self.armed.load(Acquire) {
            return false;
        }
        match event {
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
    // None scripts a keyboard-only echo while the pointer remains at its initial position.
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
        Self::probe_for_test(ProbeFixture { posts, after: None })
    }

    #[cfg(test)]
    pub(super) fn moved_pointer_probe_for_test(posts: Arc<AtomicUsize>) -> Arc<Self> {
        Self::probe_for_test(ProbeFixture {
            posts,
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
        if let Some(fixture) = &self.probe_fixture {
            assert!(matches!(
                events,
                [RawInputPost::AbsoluteMouseProbe { .. }, MARKER]
            ));
            fixture.posts.fetch_add(events.len(), Relaxed);
            let held = std::cell::RefCell::new(Vec::new());
            if fixture.after.is_some() {
                assert!(self.record.observe(
                    RawInputEvent::Mouse {
                        tag: self.record.tag,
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
                    tag: self.record.tag,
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
            return events.len();
        }
        post_input(self.record.tag, events)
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
            desk.finish(self.record.callback_slow.load(Acquire), self.lost());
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
            if self.record.first_person.get().is_some() {
                desk.consumed(phase);
            }
        }
    }

    fn drain(&self) -> Vec<SourcedInputEvent> {
        if let Some(&(tick, platform)) = self
            .record
            .first_person
            .get()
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
            let posted = self.post(&[mouse, MARKER]);
            let echo = (posted == 2
                && wait_until(stamp.saturating_add(ECHO_MS), || {
                    self.record.mouse.load(Acquire) == 1 && self.record.marker.load(Acquire) == 1
                }))
            .then(now_ms);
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
