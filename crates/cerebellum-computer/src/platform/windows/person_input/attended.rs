//! Instrument the actual sink and coverage path without adding diagnostics to release builds.

use super::*;
use crate::platform::windows::fronting::{native_preflight, PreflightRefusal};
use crate::platform::windows::identity::IDENTITY_BOUND;
use cerebellum_windows::{
    foreground_window_number, input_desktop_name, window_owner, InputHooks, RawInputEvent,
    SampledPacket,
};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

const PROBE_SPACE: u16 = 0x20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preflight {
    UnsafeDesktop,
    UnreadableForeground,
    /// The binding is still foreground and its owner or target has elevated or higher integrity.
    Elevated,
    Changed,
    Allowed,
}

/// Return only the initial admission result, even if the foreground is safe.
/// This does not start an observer, post a heartbeat, or dispatch input.
pub fn preflight() -> Preflight {
    match native_preflight::<true>(Instant::now() + IDENTITY_BOUND) {
        Err(PreflightRefusal::UnsafeDesktop) => Preflight::UnsafeDesktop,
        Err(PreflightRefusal::UnboundForeground | PreflightRefusal::UnreadableIntegrity) => {
            Preflight::UnreadableForeground
        }
        Err(PreflightRefusal::Elevated) => Preflight::Elevated,
        Err(PreflightRefusal::Changed) => Preflight::Changed,
        Ok(_) => Preflight::Allowed,
    }
}

/// Packets the sink timed while the person used the fixture. The durations
/// run from the sink's first tick for a `WM_INPUT` until its default cleanup
/// returned and every atomic store was done, measured inside the sink.
pub struct ManualReading {
    pub keys: u64,
    pub mouse: u64,
    pub tagged: u64,
    pub mean_us: f64,
    pub p50_us: f64,
    pub p95_us: f64,
    pub max_us: f64,
    pub errors: u64,
}

#[derive(Clone, Copy)]
pub struct Transitions {
    pub desktop_switches: u64,
    pub locks: u64,
    pub unlocks: u64,
}

/// Available only to the attended debug desk probe, never the serving layer.
pub struct AttendedWatch {
    watch: PersonInputWatch,
}

impl AttendedWatch {
    pub fn start() -> Option<Self> {
        let watch = PersonInputWatch::with_sink(|keys| {
            RawInputSink::start_attended(keys, PROBE_SPACE, START_WAIT)
        })?;
        Some(Self { watch })
    }

    pub fn measure_manual_input(&self, duration: Duration) -> ManualReading {
        self.watch.pump.arm_meter();
        std::thread::sleep(duration);
        let meter = self.watch.pump.take_meter();
        let read = meter
            .samples
            .iter()
            .filter(|sample| sample.packet != SampledPacket::Unread);
        let count = |mouse| read.clone().filter(|sample| sample.mouse == mouse).count() as u64;
        let micros = |ticks: u32| f64::from(ticks) * 1e6 / self.watch.frequency as f64;
        let mut handled: Vec<u32> = read.clone().map(|sample| sample.handled_ticks).collect();
        handled.sort_unstable();
        let rank = |share: usize| {
            handled
                .len()
                .checked_sub(1)
                .map_or(0.0, |last| micros(handled[last * share / 100]))
        };
        ManualReading {
            keys: count(false),
            mouse: count(true),
            tagged: read
                .clone()
                .filter(|sample| sample.packet == SampledPacket::Ours)
                .count() as u64,
            mean_us: handled.iter().map(|ticks| micros(*ticks)).sum::<f64>()
                / handled.len().max(1) as f64,
            p50_us: rank(50),
            p95_us: rank(95),
            max_us: rank(100),
            errors: self.watch.pump.readings().read_failures,
        }
    }

    pub fn transitions(&self) -> Transitions {
        let readings = self.watch.pump.readings();
        Transitions {
            desktop_switches: readings.desktop_switches,
            locks: readings.session_locks,
            unlocks: readings.session_unlocks,
        }
    }

    /// Ask the low-level hook to swallow exactly one space press in the owned
    /// foreground fixture. Observe whether Raw Input still delivers that press.
    pub fn measure_swallowed_key(
        &self,
        hwnd: u32,
        pid: u32,
        ready: impl FnOnce() -> std::io::Result<()>,
    ) -> std::io::Result<(bool, bool, u64)> {
        let swallowed = Arc::new(AtomicBool::new(false));
        let handled = Arc::clone(&swallowed);
        let before = self.watch.pump.readings();
        let _hooks = InputHooks::start(None, START_WAIT, move |event| {
            matches!(event, RawInputEvent::Keyboard { key, up: false, .. } if key == u32::from(PROBE_SPACE))
                && foreground_window_number() == Some(hwnd)
                && window_owner(hwnd).is_ok_and(|(owner, _)| owner == pid)
                && !handled.swap(true, AcqRel)
        })?;
        ready()?;
        let end = Instant::now() + Duration::from_secs(30);
        while !swallowed.load(Acquire) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        // The hook can run before the sink dispatches its queued WM_INPUT.
        std::thread::sleep(Duration::from_millis(200));
        let after = self.watch.pump.readings();
        Ok((
            swallowed.load(Acquire),
            after.probe_key_downs > before.probe_key_downs,
            after.read_failures - before.read_failures,
        ))
    }

    /// Only probe while the owned fixture is the actual foreground recipient.
    pub fn echo_in_fixture(&self, hwnd: u32, pid: u32) -> Option<Instant> {
        self.watch
            .sample(|| {
                input_desktop_name().is_ok_and(|desktop| desktop == "Default")
                    && foreground_window_number() == Some(hwnd)
                    && window_owner(hwnd).is_ok_and(|(owner, _)| owner == pid)
            })
            .map(|(start, _)| start)
    }
}
