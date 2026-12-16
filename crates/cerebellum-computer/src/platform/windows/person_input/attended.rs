//! Instrument the actual sink and coverage path without adding diagnostics to release builds.

use super::*;
use crate::platform::windows::fronting::{native_preflight, PreflightRefusal};
use cerebellum_windows::{
    foreground_window_number, input_desktop_name, window_owner, InputHooks, RawInputEvent,
};
use std::sync::atomic::AtomicBool;

const WTS_SESSION_LOCK: usize = 7;
const WTS_SESSION_UNLOCK: usize = 8;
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
    match native_preflight::<true>() {
        Err(PreflightRefusal::UnsafeDesktop) => Preflight::UnsafeDesktop,
        Err(PreflightRefusal::UnboundForeground | PreflightRefusal::UnreadableIntegrity) => {
            Preflight::UnreadableForeground
        }
        Err(PreflightRefusal::Elevated) => Preflight::Elevated,
        Err(PreflightRefusal::Changed) => Preflight::Changed,
        Ok(_) => Preflight::Allowed,
    }
}

#[derive(Default)]
struct Readings {
    measuring: AtomicBool,
    keys: AtomicU64,
    mouse: AtomicU64,
    tagged: AtomicU64,
    total_ns: AtomicU64,
    max_ns: AtomicU64,
    errors: AtomicU64,
    desktop_switches: AtomicU64,
    locks: AtomicU64,
    unlocks: AtomicU64,
    probe_down: AtomicU64,
}

pub struct ManualReading {
    pub keys: u64,
    pub mouse: u64,
    pub tagged: u64,
    pub mean_us: f64,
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
    readings: Arc<Readings>,
}

impl AttendedWatch {
    pub fn start() -> Option<Self> {
        let readings = Arc::new(Readings::default());
        let meter = Arc::clone(&readings);
        let watch = PersonInputWatch::with_sink(move |stream| {
            RawInputSink::start_attended(MARKER_KEY, PROBE_SPACE, START_WAIT, move |signal| {
                match signal {
                    RawInputSignal::Input(input) => {
                        let RawInputReading {
                            received,
                            mouse,
                            extra,
                            probe_key_down,
                            ..
                        } = input;
                        stream.observe_input(input);
                        let elapsed = received.elapsed().as_nanos() as u64;
                        // Measure packet read, default window cleanup and the timestamp
                        // store before doing any probe bookkeeping.
                        if meter.measuring.load(Acquire) {
                            meter.total_ns.fetch_add(elapsed, Relaxed);
                            meter.max_ns.fetch_max(elapsed, Relaxed);
                            if extra == stream.private {
                                meter.tagged.fetch_add(1, Relaxed);
                            }
                            if mouse { &meter.mouse } else { &meter.keys }.fetch_add(1, Release);
                        }
                        if probe_key_down {
                            meter.probe_down.fetch_add(1, Release);
                        }
                    }
                    signal => {
                        let counter = match &signal {
                            RawInputSignal::DesktopSwitch => Some(&meter.desktop_switches),
                            RawInputSignal::SessionChange(WTS_SESSION_LOCK) => Some(&meter.locks),
                            RawInputSignal::SessionChange(WTS_SESSION_UNLOCK) => {
                                Some(&meter.unlocks)
                            }
                            RawInputSignal::ReadFailed => Some(&meter.errors),
                            _ => None,
                        };
                        stream.observe(signal);
                        if let Some(counter) = counter {
                            counter.fetch_add(1, Release);
                        }
                    }
                }
            })
        })?;
        Some(Self { watch, readings })
    }

    pub fn measure_manual_input(&self, duration: Duration) -> ManualReading {
        self.readings.measuring.store(true, Release);
        std::thread::sleep(duration);
        self.readings.measuring.store(false, Release);
        let keys = self.readings.keys.load(Acquire);
        let mouse = self.readings.mouse.load(Acquire);
        ManualReading {
            keys,
            mouse,
            tagged: self.readings.tagged.load(Acquire),
            mean_us: self.readings.total_ns.load(Acquire) as f64
                / (keys + mouse).max(1) as f64
                / 1000.0,
            max_us: self.readings.max_ns.load(Acquire) as f64 / 1000.0,
            errors: self.readings.errors.load(Acquire),
        }
    }

    pub fn transitions(&self) -> Transitions {
        Transitions {
            desktop_switches: self.readings.desktop_switches.load(Acquire),
            locks: self.readings.locks.load(Acquire),
            unlocks: self.readings.unlocks.load(Acquire),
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
        let down_before = self.readings.probe_down.load(Acquire);
        let errors_before = self.readings.errors.load(Acquire);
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
        Ok((
            swallowed.load(Acquire),
            self.readings.probe_down.load(Acquire) > down_before,
            self.readings.errors.load(Acquire) - errors_before,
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
