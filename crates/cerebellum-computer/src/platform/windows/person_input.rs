//! Windows foreground guards prove the passive stream with one on-demand marker.
//!
//! The marker shows only that keyboard and mouse input arrives. Touch, pen and
//! the touch keyboard may never reach the stream, so Windows' last-input time is
//! compared with it as well.

use super::super::windows_input_coverage::Coverage;
use super::person_input_reading::{
    coverage_generation, echo_after_post, input_unseen, instant_at, read_coverage, GapCounters,
};
use cerebellum_windows::{
    current_process_token_facts, input_tick, last_input_tick, last_raw_input_tick,
    performance_counter, performance_frequency, post_input, DesktopNotice, RawInputKeys,
    RawInputPost, RawInputReadings, RawInputSink,
};
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[cfg(all(feature = "desk-probe", debug_assertions))]
pub mod attended;

pub(super) const MARKER_KEY: u16 = 0xE8;
const ECHO_WAIT: Duration = Duration::from_millis(50);
const START_WAIT: Duration = Duration::from_millis(150);
/// How far the Raw Input thread may be behind before input it hasn't recorded
/// counts as missing. A heartbeat gives up on the thread after the same time.
pub(super) const PUMP_LAG: Duration = ECHO_WAIT;
static ACTIVE_MARKER: AtomicU32 = AtomicU32::new(0);
/// Input from someone else that Raw Input didn't deliver: the routing hook
/// swallowed it, or it came from a device the sink isn't registered for.
static UNSEEN_INPUT: AtomicU64 = AtomicU64::new(0);
/// Input up to this `GetTickCount` time needs no explanation: this process sent
/// it, or it is counted in `UNSEEN_INPUT`. Stored plus one; 0 means "never".
static ACCOUNTED_INPUT: AtomicU64 = AtomicU64::new(0);

pub(super) fn note_swallowed_foreign_input() {
    UNSEEN_INPUT.fetch_add(1, AcqRel);
}

fn account_for_input_until(tick: u32) {
    ACCOUNTED_INPUT.store(u64::from(tick) + 1, Release);
}

/// Count a coverage gap if Windows has registered input that neither the Raw
/// Input sink recorded nor this process sent. `wait` is how long the sink may
/// take to catch up first.
pub(super) fn note_unseen_input(wait: Duration) {
    let started = Instant::now();
    loop {
        let accounted = ACCOUNTED_INPUT.load(Acquire);
        let last = last_input_tick();
        let seen = last_raw_input_tick();
        let accounted_ms = accounted.checked_sub(1).map(|tick| tick as u32);
        // Read the current tick last, so that no reading lies ahead of it.
        if !input_unseen(last, seen, accounted_ms, input_tick()) {
            return;
        }
        if last.is_none() || started.elapsed() >= wait {
            UNSEEN_INPUT.fetch_add(1, AcqRel);
            if let Some(last) = last {
                // Count it once. A failed exchange means that we have posted
                // since, which accounts for more than this.
                let _ = ACCOUNTED_INPUT.compare_exchange(
                    accounted,
                    u64::from(last) + 1,
                    AcqRel,
                    Acquire,
                );
            }
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Send our own input. It moves Windows' last-input time, so a touch that came
/// before it has to be found now.
pub(super) fn post_own(post: impl FnOnce() -> usize) -> usize {
    note_unseen_input(Duration::ZERO);
    account_for_post(post)
}

fn account_for_post(post: impl FnOnce() -> usize) -> usize {
    account_for_input_until(input_tick());
    let posted = post();
    account_for_input_until(input_tick());
    posted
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

struct PendingMarker;

impl Drop for PendingMarker {
    fn drop(&mut self) {
        ACTIVE_MARKER.store(0, Release);
    }
}

fn gap_counters(readings: &RawInputReadings) -> GapCounters {
    GapCounters {
        read_failures: readings.read_failures,
        desktop_switches: readings.desktop_switches,
        session_changes: readings.session_changes,
        foreground_unreadable: readings.foreground_unreadable,
        foreground_above_medium: readings.foreground_above_medium,
        foreground_above_high: readings.foreground_above_high,
    }
}

pub(super) struct PersonInputWatch {
    pump: RawInputSink,
    /// Ticks per second of the sink's performance counter.
    frequency: u64,
    /// This process's own mandatory integrity RID, or `None` if unreadable.
    own_integrity_rid: Option<u32>,
    coverage: Mutex<Coverage>,
}

impl PersonInputWatch {
    pub(super) fn start(notice: DesktopNotice) -> Option<Self> {
        Self::with_sink(|keys| RawInputSink::start_with_notice(keys, notice, START_WAIT))
    }

    fn with_sink(
        start: impl FnOnce(RawInputKeys) -> std::io::Result<RawInputSink>,
    ) -> Option<Self> {
        // The per-dispatch hooks must keep independent full tags, with the
        // same low word for Raw Input. There is no spare word on 32-bit Windows.
        if usize::BITS < 64 {
            return None;
        }
        let frequency = performance_frequency();
        if frequency == 0 {
            return None;
        }
        let pump = start(RawInputKeys {
            marker: MARKER_KEY,
            private_tag: process_input_tag(),
            active_marker: &ACTIVE_MARKER,
        })
        .ok()?;
        // Coverage begins with a later heartbeat, so older input is no gap in it.
        account_for_input_until(input_tick());
        Some(Self {
            pump,
            frequency,
            own_integrity_rid: current_process_token_facts().map(|facts| facts.integrity_rid),
            coverage: Mutex::default(),
        })
    }

    fn coverage_generation(&self) -> u64 {
        coverage_generation(
            self.own_integrity_rid,
            &gap_counters(&self.pump.readings()),
            UNSEEN_INPUT.load(Acquire),
        )
    }

    /// Place a tick the sink already stored on the `Instant` timeline. Read
    /// the counter before `Instant::now()`, as `instant_at` requires.
    fn instant(&self, tick: u64) -> Option<Instant> {
        let now_tick = performance_counter();
        instant_at(tick, now_tick, Instant::now(), self.frequency)
    }

    fn last_input(&self) -> Option<Instant> {
        self.instant(self.pump.readings().last_untagged_tick?)
    }

    pub(super) fn sample(
        &self,
        foreground_on_default: impl Fn() -> bool,
    ) -> Option<(Instant, Option<Instant>)> {
        let mut coverage = self.coverage.try_lock().ok()?;
        // Ask before the heartbeat, which moves Windows' last-input time itself.
        note_unseen_input(PUMP_LAG);
        let generation = self.coverage_generation();
        let sample = self.on_demand_person_input_heartbeat(foreground_on_default);
        let last = self.last_input();
        let after = if self.pump.running() {
            self.coverage_generation()
        } else {
            generation.wrapping_add(1)
        };
        read_coverage(&mut coverage, generation, after, sample, last)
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
        let posted = performance_counter();
        let key_up = RawInputPost::VirtualKey {
            key: MARKER_KEY,
            up: true,
            extended: false,
        };
        if account_for_post(|| post_input(marker as usize, &[key_up])) != 1 {
            return None;
        }
        loop {
            if started.elapsed() > ECHO_WAIT || !self.pump.running() {
                return None;
            }
            if let Some(tick) = self.pump.echo_tick(marker) {
                if !echo_after_post(tick, posted) {
                    return None;
                }
                let echo = self.instant(tick)?;
                return foreground_on_default().then_some(echo);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
