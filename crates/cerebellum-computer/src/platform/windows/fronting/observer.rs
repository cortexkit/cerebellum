//! Sequence-local observation of global Windows input.

use super::super::*;
use super::{now_ms, Observer, NATIVE_PAYLOAD_DELIVERY_PROVEN};
use crate::dispatch::{
    HardwareInputSnapshot, HeartbeatMarker, HeartbeatObservation, HeartbeatProbe, SeizeWatcher,
    SourcedInputEvent,
};
use cerebellum_windows::{
    absolute_mouse_probe, async_key_down, foreground_window_number, input_tick, last_input_tick,
    per_monitor_v2, physical_cursor_position, physical_display_modes, post_input, InputHooks,
    PhysicalDisplayMode, RawInputEvent, RawInputPost,
};
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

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
    probe_point: OnceLock<(i32, i32)>,
    watching_route: AtomicBool,
    route_start: AtomicU32,
    route_changed: AtomicBool,
    route_hwnd: AtomicU32,
    automation_held: AtomicUsize,
    callback_slow: AtomicBool,
    lost: AtomicBool,
    pointer: Mutex<Option<PointerEcho>>,
    pointer_passed: AtomicBool,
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
            probe_point: OnceLock::new(),
            watching_route: AtomicBool::new(false),
            route_start: AtomicU32::new(0),
            route_changed: AtomicBool::new(false),
            route_hwnd: AtomicU32::new(0),
            automation_held: AtomicUsize::new(0),
            callback_slow: AtomicBool::new(false),
            lost: AtomicBool::new(false),
            pointer: Mutex::new(None),
            pointer_passed: AtomicBool::new(false),
        }
    }

    fn observe(&self, event: RawInputEvent, held: &std::cell::RefCell<Vec<u32>>) -> bool {
        match event {
            RawInputEvent::Keyboard {
                tag,
                key,
                up,
                injected,
                ..
            } if tag == self.tag && injected => {
                if !self.armed.load(Acquire) {
                    return true;
                }
                if up && key == u32::from(UNASSIGNED) {
                    self.marker.fetch_add(1, Release);
                    true
                } else {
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
                if !self.armed.load(Acquire) {
                    return true;
                }
                let Ok(mut pointer) = self.pointer.try_lock() else {
                    // A hook callback must never wait on the posting thread.
                    self.callback_slow.store(true, Release);
                    return true;
                };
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
                    if self.probe_point.get() == Some(&point) {
                        self.mouse.fetch_add(1, Release);
                    } else {
                        self.lost.store(true, Release);
                    }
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
                let _ = self
                    .first_person
                    .set((event_tick, input_tick().wrapping_sub(event_tick)));
                self.person.store(now_ms(), Release);
                false
            }
        }
    }

    fn snapshot(&self) -> Option<HardwareInputSnapshot> {
        (!(self.lost.load(Acquire) || self.callback_slow.load(Acquire))).then(|| {
            let last = self.person.load(Acquire);
            HardwareInputSnapshot {
                coverage_start_ms: self.coverage_start,
                last_input_ms: (last != NEVER).then_some(last),
            }
        })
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
}

pub(super) struct NativeObserver {
    record: Arc<Record>,
    hooks: Option<Arc<InputHooks>>,
    #[cfg(test)]
    probe_fixture: Option<ProbeFixture>,
    idle: IdleReading,
    held_at_start: bool,
    echo_at: OnceLock<Option<u64>>,
    drained: AtomicBool,
}

impl NativeObserver {
    pub(super) fn start(pid: u32, floor: impl FnOnce() -> bool) -> Option<Arc<Self>> {
        if !per_monitor_v2() {
            return None;
        }
        let record = Arc::new(Record::new());
        let observer = Arc::clone(&record);
        let held = std::cell::RefCell::new(Vec::with_capacity(4));
        let hooks = InputHooks::start(Some(pid), PUMP_START, move |event| {
            let started = Instant::now();
            if !per_monitor_v2() {
                observer.lost.store(true, Release);
            }
            let swallow = observer.observe(event, &held);
            if started.elapsed() > CALLBACK_BUDGET {
                observer.callback_slow.store(true, Release);
            }
            swallow
        })
        .ok()?;
        if !floor() || !per_monitor_v2() {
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
            hooks: Some(Arc::new(hooks)),
            #[cfg(test)]
            probe_fixture: None,
            idle,
            held_at_start,
            echo_at: OnceLock::new(),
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
            hooks: None,
            probe_fixture: Some(fixture),
            idle: IdleReading::Milliseconds(crate::dispatch::OBSERVED_DISPATCH_IDLE_MS + 1),
            held_at_start: false,
            echo_at: OnceLock::new(),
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
        self.record.lost.load(Acquire) || self.record.callback_slow.load(Acquire)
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
        if !NATIVE_PAYLOAD_DELIVERY_PROVEN || !per_monitor_v2() {
            return 0;
        }
        post_input(self.record.tag, events)
    }

    fn post_probe(&self, mouse: RawInputPost) -> usize {
        #[cfg(test)]
        if let Some(fixture) = &self.probe_fixture {
            assert!(matches!(mouse, RawInputPost::AbsoluteMouseProbe { .. }));
            fixture.posts.fetch_add(2, Relaxed);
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
                    flags: 0x90,
                    up: true,
                    injected: true,
                    event_tick: 0,
                },
                &held,
            ));
            return 2;
        }
        if !per_monitor_v2() || !super::desktop_safe() {
            return 0;
        }
        post_input(self.record.tag, &[mouse, MARKER])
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
        physical_cursor_position().ok()
    }

    fn probe_displays(&self) -> Option<Vec<PhysicalDisplayMode>> {
        #[cfg(test)]
        if self.probe_fixture.is_some() {
            return Some(vec![PhysicalDisplayMode {
                device: [0; 32],
                origin: (0, 0),
                size: (200, 200),
            }]);
        }
        if !per_monitor_v2() {
            return None;
        }
        let mut modes = physical_display_modes().ok()?;
        modes.sort_unstable();
        Some(modes)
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
            self.record.lost.store(true, Release);
            return false;
        }
        true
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

fn physical_screen(displays: &[PhysicalDisplayMode], point: (i32, i32)) -> Option<[i32; 4]> {
    let (mut left, mut top, mut right, mut bottom) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    let mut on_display = false;
    for mode in displays {
        let (x, y) = mode.origin;
        let (width, height) = mode.size;
        if width == 0 || height == 0 {
            return None;
        }
        let edge_x = x.checked_add(i32::try_from(width).ok()?)?;
        let edge_y = y.checked_add(i32::try_from(height).ok()?)?;
        left = left.min(x);
        top = top.min(y);
        right = right.max(edge_x);
        bottom = bottom.max(edge_y);
        on_display |= (x..edge_x).contains(&point.0) && (y..edge_y).contains(&point.1);
    }
    if !on_display {
        return None;
    }
    Some([
        left,
        top,
        right.checked_sub(left)?,
        bottom.checked_sub(top)?,
    ])
}

impl Drop for NativeObserver {
    fn drop(&mut self) {
        self.record.armed.store(false, Release);
    }
}

impl Observer for NativeObserver {
    fn may_front(&self) -> bool {
        !self.person() && !self.lost() && !self.held()
    }

    fn idle(&self) -> IdleReading {
        self.idle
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
            return HeartbeatProbe {
                marker,
                posted_at_ms: stamp,
                our_pid,
            };
        }
        let echo = self.echo_at.get_or_init(|| {
            if self.held() {
                return None;
            }
            let displays = self.probe_displays()?;
            let before = self.probe_position()?;
            let screen = physical_screen(&displays, before)?;
            let mouse = absolute_mouse_probe(before, screen)?;
            if self.person() || displays != self.probe_displays()? {
                return None;
            }
            self.record.probe_point.set(before).ok()?;
            let echo = (self.post_probe(mouse) == 2
                && wait_until(stamp.saturating_add(ECHO_MS), || {
                    self.record.mouse.load(Acquire) == 1 && self.record.marker.load(Acquire) == 1
                }))
            .then(now_ms);
            if self.probe_position()? != before {
                // Treat unexplained movement as person input, not a position to undo.
                self.record.person.store(now_ms(), Release);
                return None;
            }
            if displays != self.probe_displays()? {
                return None;
            }
            echo
        });
        if echo.is_none() {
            self.record.lost.store(true, Release);
        }
        HeartbeatProbe {
            marker,
            posted_at_ms: echo.unwrap_or(stamp),
            our_pid,
        }
    }

    fn echo(&self, probe: HeartbeatProbe, watcher: &mut SeizeWatcher) -> HeartbeatObservation {
        crate::dispatch::observe_drained_events(watcher, self.drain(), probe.our_pid, 0);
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
        self.record.snapshot()
    }

    fn restore_observation(&self) -> super::bracket::RestoreObservation {
        let record = Arc::clone(&self.record);
        let hooks = self.hooks.clone();
        Box::new(move || {
            // Keep the pump alive, but not the observer that can post probes.
            let _keep_alive = &hooks;
            record.snapshot()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_probe_geometry_uses_display_modes_and_refuses_a_gap() {
        let modes = [
            PhysicalDisplayMode {
                device: [1; 32],
                origin: (-1920, -180),
                size: (1920, 1080),
            },
            PhysicalDisplayMode {
                device: [2; 32],
                origin: (0, 0),
                size: (2560, 1440),
            },
        ];
        assert_eq!(
            physical_screen(&modes, (-1, -1)),
            Some([-1920, -180, 4480, 1620])
        );
        assert_eq!(physical_screen(&modes, (0, -1)), None);
        assert_eq!(physical_screen(&modes, (-1, 900)), None);
        assert_eq!(physical_screen(&[], (0, 0)), None);
    }

    fn person_key() -> RawInputEvent {
        RawInputEvent::Keyboard {
            tag: 0,
            key: 27,
            flags: 0,
            up: false,
            injected: false,
            event_tick: input_tick(),
        }
    }

    #[test]
    fn interrupt_key_is_latched_but_not_consumed() {
        let record = Record::new();
        record.armed.store(true, Release);
        assert!(!record.observe(person_key(), &std::cell::RefCell::default()));
        assert!(record.first_person.get().is_some());
    }

    #[test]
    fn a_late_restore_observer_does_not_consume_keyboard_or_mouse() {
        let observer = NativeObserver::keyboard_only_probe_for_test(Arc::default());
        let callback = Arc::clone(&observer.record);
        let restore_observer = observer.restore_observation();
        drop(observer);
        assert!(!callback.armed.load(Acquire));
        let mouse_release = RawInputEvent::Mouse {
            tag: 0,
            message: 0x0202,
            point: (100, 100),
            flags: 0,
            injected: false,
            event_tick: input_tick(),
        };
        let held = std::cell::RefCell::default();
        let keyboard_consumed = callback.observe(person_key(), &held);
        let mouse_consumed = callback.observe(mouse_release, &held);
        assert!(!keyboard_consumed && !mouse_consumed);
        assert!(restore_observer().unwrap().last_input_ms.is_some());
    }

    #[test]
    fn unproven_payload_is_not_submitted_even_with_a_live_observer() {
        let observer = NativeObserver::keyboard_only_probe_for_test(Arc::default());
        assert_eq!(
            observer.post(&[RawInputPost::VirtualKey {
                key: 65,
                up: false,
                extended: false,
            }]),
            0
        );
    }

    #[test]
    #[ignore = "requires physical keyboard and mouse input on an owned interactive Windows fixture"]
    fn native_late_restore_observation_passes_physical_keyboard_and_mouse_once() {
        cerebellum_windows::set_process_per_monitor_v2();
        assert!(per_monitor_v2());
        let fixture = |name| std::env::var(name).unwrap().parse::<u32>().unwrap();
        let hwnd = fixture("CK_WINDOWS_FRONTING_ORIGINAL_HWND");
        let pid = fixture("CK_WINDOWS_FRONTING_ORIGINAL_PID");
        assert_eq!(foreground_window_number(), Some(hwnd));
        assert!(cerebellum_windows::window_owner(hwnd).is_ok_and(|(owner, _)| owner == pid));

        let count = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
        let detached = Arc::new(AtomicBool::new(false));
        let count_events = Arc::clone(&count);
        let after_return = Arc::clone(&detached);
        // Install the witness first so Windows only invokes it after the
        // bracket observer passes the event to the next hook.
        let _witness = InputHooks::start(None, PUMP_START, move |event| {
            if after_return.load(Acquire) {
                let index = match event {
                    RawInputEvent::Keyboard {
                        key: 0x77,
                        up: true,
                        injected: false,
                        ..
                    } => Some(0),
                    RawInputEvent::Mouse {
                        message: 0x0202,
                        injected: false,
                        ..
                    } => Some(1),
                    _ => None,
                };
                if let Some(index) = index {
                    count_events[index].fetch_add(1, Release);
                }
            }
            false
        })
        .expect("install the witness on the fixture desktop");
        let observer = NativeObserver::start(pid, super::super::desktop_safe)
            .expect("install the bracket observer on the fixture desktop");
        let restore_observation = observer.restore_observation();
        drop(observer);
        detached.store(true, Release);
        // With the fixture still foreground, press F8 and click the fixture
        // once each during the five seconds after the observer detaches.
        std::thread::sleep(Duration::from_secs(5));
        assert_eq!(foreground_window_number(), Some(hwnd));
        assert_eq!([count[0].load(Acquire), count[1].load(Acquire)], [1, 1]);
        assert!(restore_observation().unwrap().last_input_ms.is_some());
    }
}
