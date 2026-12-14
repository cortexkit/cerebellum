//! Windows foreground guards prove the passive stream with one on-demand marker.

use super::super::windows_input_coverage::Coverage;
use cerebellum_windows::{post_input, RawInputPost, RawInputReading, RawInputSignal, RawInputSink};
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[cfg(all(feature = "desk-probe", debug_assertions))]
pub mod attended;

pub(super) const MARKER_KEY: u16 = 0xE8;
const ECHO_WAIT: Duration = Duration::from_millis(50);
const START_WAIT: Duration = Duration::from_millis(150);
const NEVER: u64 = u64::MAX;
static ACTIVE_MARKER: AtomicU32 = AtomicU32::new(0);
static HOOK_GAP: AtomicU64 = AtomicU64::new(0);

pub(super) fn note_swallowed_foreign_input() {
    HOOK_GAP.fetch_add(1, AcqRel);
}

pub(super) fn process_input_tag() -> u32 {
    static TAG: OnceLock<u32> = OnceLock::new();
    *TAG.get_or_init(|| RandomState::new().hash_one(std::process::id()) as u32 | 1)
}

fn next_marker() -> Option<u32> {
    static SEED: OnceLock<u32> = OnceLock::new();
    static SERIAL: AtomicU32 = AtomicU32::new(0);
    let seed = *SEED.get_or_init(|| RandomState::new().hash_one(()) as u32);
    loop {
        // Never reuse a marker in this process, even after a timeout. An old
        // queued WM_INPUT cannot attest to the next SendInput attempt.
        let serial = SERIAL
            .try_update(Relaxed, Relaxed, |n| n.checked_add(1))
            .ok()?;
        let marker = serial ^ seed;
        if marker != 0 && marker != process_input_tag() {
            return Some(marker);
        }
    }
}

pub(super) fn is_person_input_heartbeat(tag: usize, key: u32) -> bool {
    let active = ACTIVE_MARKER.load(Acquire);
    active != 0 && tag == active as usize && key == u32::from(MARKER_KEY)
}

#[cfg(test)]
pub(super) fn with_test_marker(run: impl FnOnce(usize)) {
    static TEST_MARKER: Mutex<()> = Mutex::new(());
    let _exclusive = TEST_MARKER.lock().unwrap();
    let marker = next_marker().expect("test heartbeat marker");
    ACTIVE_MARKER.store(marker, Release);
    let _pending = PendingMarker;
    run(marker as usize);
}

#[cfg(test)]
mod tests;

struct PendingMarker;

impl Drop for PendingMarker {
    fn drop(&mut self) {
        ACTIVE_MARKER.store(0, Release);
    }
}

pub(super) struct PersonInputWatch {
    pump: RawInputSink,
    stream: Arc<Stream>,
    coverage: Mutex<Coverage>,
}

struct Stream {
    origin: Instant,
    last: AtomicU64,
    echo: AtomicU64,
    generation: AtomicU64,
    private: u32,
}

impl Stream {
    fn new() -> Self {
        Self {
            origin: Instant::now(),
            last: AtomicU64::new(NEVER),
            echo: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            private: process_input_tag(),
        }
    }

    fn observe(&self, signal: RawInputSignal) {
        match signal {
            RawInputSignal::Input(input) => self.observe_input(input),
            RawInputSignal::DesktopSwitch
            | RawInputSignal::SessionChange(_)
            | RawInputSignal::ReadFailed => {
                self.generation.fetch_add(1, AcqRel);
            }
        }
    }

    fn observe_input(&self, input: RawInputReading) {
        let active = ACTIVE_MARKER.load(Acquire);
        if input.marker_release && active != 0 && input.extra == active {
            let elapsed = input.received.saturating_duration_since(self.origin);
            // Correlate the tag and receive time in one store. Round up so an
            // echo never claims coverage before the packet reached the pump.
            let micros = elapsed.as_nanos().div_ceil(1_000) as u32;
            self.echo
                .store((u64::from(active) << 32) | u64::from(micros), Release);
        } else if input.extra != self.private {
            let elapsed = input.received.saturating_duration_since(self.origin);
            self.last.store(elapsed.as_nanos() as u64, Release);
        }
    }

    fn echoed_at(&self, marker: u32, now: Instant) -> Option<Instant> {
        let echo = self.echo.load(Acquire);
        if (echo >> 32) as u32 != marker {
            return None;
        }
        let elapsed = now.saturating_duration_since(self.origin);
        let micros = (elapsed.as_nanos().div_ceil(1_000) as u32).wrapping_sub(echo as u32);
        if u128::from(micros) > ECHO_WAIT.as_micros() {
            return None;
        }
        let tick = (elapsed.as_nanos().div_ceil(1_000) as u64).checked_sub(u64::from(micros))?;
        self.origin.checked_add(Duration::from_micros(tick))
    }

    fn last_input(&self) -> Option<Instant> {
        let last = self.last.load(Acquire);
        (last != NEVER).then(|| self.origin + Duration::from_nanos(last))
    }

    fn coverage_generation(&self) -> u64 {
        self.generation
            .load(Acquire)
            .wrapping_add(HOOK_GAP.load(Acquire))
    }
}

impl PersonInputWatch {
    pub(super) fn start() -> Option<Self> {
        Self::with_sink(|stream| {
            RawInputSink::start(MARKER_KEY, START_WAIT, move |signal| stream.observe(signal))
        })
    }

    fn with_sink(start: impl FnOnce(Arc<Stream>) -> std::io::Result<RawInputSink>) -> Option<Self> {
        // The per-dispatch hooks must keep independent full tags, with the
        // same low word for Raw Input. There is no spare word on 32-bit Windows.
        if usize::BITS < 64 {
            return None;
        }
        let stream = Arc::new(Stream::new());
        let pump = start(Arc::clone(&stream)).ok()?;
        Some(Self {
            pump,
            stream,
            coverage: Mutex::default(),
        })
    }

    pub(super) fn sample(
        &self,
        foreground_on_default: impl Fn() -> bool,
    ) -> Option<(Instant, Option<Instant>)> {
        let mut coverage = self.coverage.try_lock().ok()?;
        let generation = self.stream.coverage_generation();
        let sample = self.on_demand_person_input_heartbeat(foreground_on_default);
        let last = self.stream.last_input();
        let echo = sample
            .filter(|_| self.pump.running() && self.stream.coverage_generation() == generation);
        coverage.read(generation, echo, last)
    }

    fn on_demand_person_input_heartbeat(
        &self,
        foreground_on_default: impl Fn() -> bool,
    ) -> Option<Instant> {
        if !self.pump.running() || !foreground_on_default() {
            return None;
        }
        let marker = next_marker()?;
        ACTIVE_MARKER.store(marker, Release);
        let _pending = PendingMarker;
        let started = Instant::now();
        let key_up = RawInputPost::VirtualKey {
            key: MARKER_KEY,
            up: true,
            extended: false,
        };
        if post_input(marker as usize, &[key_up]) != 1 {
            return None;
        }
        loop {
            let now = Instant::now();
            if now.duration_since(started) > ECHO_WAIT || !self.pump.running() {
                return None;
            }
            if let Some(echo) = self.stream.echoed_at(marker, now) {
                return foreground_on_default().then_some(echo);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
