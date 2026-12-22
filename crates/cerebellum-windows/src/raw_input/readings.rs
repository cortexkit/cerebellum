//! The atomics the Raw Input pump writes and callers read.
//!
//! The pump thread only stores ticks and bumps counters here. Every comparison
//! that turns these readings into "the person touched something" or "coverage
//! has a hole" happens on the caller's side, when an action asks.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};

const MEDIUM_INTEGRITY_RID: u32 = 0x2000;
const HIGH_INTEGRITY_RID: u32 = 0x3000;
const WTS_SESSION_LOCK: usize = 0x7;
const WTS_SESSION_UNLOCK: usize = 0x8;

/// The keys and tags the pump compares each packet against.
#[derive(Clone, Copy)]
pub struct RawInputKeys {
    /// The virtual key whose release carries a heartbeat marker.
    pub marker: u16,
    /// The `ExtraInformation` value on this process's own injected input.
    /// It must be nonzero, so untagged input (extra 0) never matches it.
    pub private_tag: u32,
    /// The heartbeat marker the caller is waiting for, or 0 when none is pending.
    pub active_marker: &'static AtomicU32,
}

/// One copy of the pump's counters and its newest untagged-input tick.
///
/// Ticks are `QueryPerformanceCounter` values. Counters only ever grow while
/// one sink runs, so a caller can compare two copies to see whether anything
/// happened in between.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RawInputReadings {
    /// The tick of the newest keyboard or mouse packet that did not carry the
    /// private tag and was not the pending heartbeat's echo.
    pub last_untagged_tick: Option<u64>,
    /// `GetTickCount` when the pump received that packet. Windows reports the
    /// time of the last input on this clock, so the two can be compared.
    pub last_untagged_ms: Option<u32>,
    /// `WM_INPUT` packets whose contents could not be read.
    pub read_failures: u64,
    pub desktop_switches: u64,
    /// Every `WM_WTSSESSION_CHANGE`, including locks and unlocks.
    pub session_changes: u64,
    pub session_locks: u64,
    pub session_unlocks: u64,
    /// Foreground changes to a window whose process token could not be read.
    pub foreground_unreadable: u64,
    /// Foreground changes to an elevated token, or one above medium integrity
    /// up to high integrity.
    pub foreground_above_medium: u64,
    /// Foreground changes to a token above high integrity (for example System).
    pub foreground_above_high: u64,
    /// Presses of the attended probe key; always 0 outside an attended watch.
    pub probe_key_downs: u64,
}

/// What one keyboard or mouse packet was, judged only by its extra-information
/// tag and whether it released the marker key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Packet {
    /// Carries this process's private tag.
    Ours,
    /// Anything else, including injected input from other programs.
    Untagged,
    /// The release of the marker key carrying the pending heartbeat marker.
    Echo(u32),
}

pub(super) fn sort_packet(extra: u32, marker_release: bool, private: u32, active: u32) -> Packet {
    if marker_release && active != 0 && extra == active {
        Packet::Echo(active)
    } else if extra == private {
        Packet::Ours
    } else {
        Packet::Untagged
    }
}

pub(super) struct Atomics {
    last_untagged: AtomicU64,
    /// One more than the `GetTickCount` value, so that 0 means "never".
    last_untagged_ms: AtomicU64,
    echo_marker: AtomicU32,
    echo_tick: AtomicU64,
    read_failures: AtomicU64,
    desktop_switches: AtomicU64,
    session_changes: AtomicU64,
    session_locks: AtomicU64,
    session_unlocks: AtomicU64,
    foreground_unreadable: AtomicU64,
    foreground_above_medium: AtomicU64,
    foreground_above_high: AtomicU64,
    probe_key_downs: AtomicU64,
}

/// The sole sink's readings. Only one sink exists per process at a time, and a
/// new sink resets these before it registers for input.
pub(super) static READINGS: Atomics = Atomics::new();

impl Atomics {
    pub(super) const fn new() -> Self {
        Self {
            last_untagged: AtomicU64::new(0),
            last_untagged_ms: AtomicU64::new(0),
            echo_marker: AtomicU32::new(0),
            echo_tick: AtomicU64::new(0),
            read_failures: AtomicU64::new(0),
            desktop_switches: AtomicU64::new(0),
            session_changes: AtomicU64::new(0),
            session_locks: AtomicU64::new(0),
            session_unlocks: AtomicU64::new(0),
            foreground_unreadable: AtomicU64::new(0),
            foreground_above_medium: AtomicU64::new(0),
            foreground_above_high: AtomicU64::new(0),
            probe_key_downs: AtomicU64::new(0),
        }
    }

    pub(super) fn reset(&self) {
        for counter in [
            &self.last_untagged,
            &self.last_untagged_ms,
            &self.echo_tick,
            &self.read_failures,
            &self.desktop_switches,
            &self.session_changes,
            &self.session_locks,
            &self.session_unlocks,
            &self.foreground_unreadable,
            &self.foreground_above_medium,
            &self.foreground_above_high,
            &self.probe_key_downs,
        ] {
            counter.store(0, Release);
        }
        self.echo_marker.store(0, Release);
    }

    /// Record one sorted packet received at `tick`, which is `ms` on the
    /// `GetTickCount` clock.
    pub(super) fn record(&self, packet: Packet, tick: u64, ms: u32) {
        match packet {
            Packet::Echo(marker) => self.store_echo(marker, tick),
            Packet::Untagged => {
                // 0 means "never", so a tick of 0 is recorded one tick later.
                self.last_untagged.store(tick.max(1), Release);
                self.last_untagged_ms.store(u64::from(ms) + 1, Release);
            }
            Packet::Ours => {}
        }
    }

    pub(super) fn record_read_failure(&self) {
        self.read_failures.fetch_add(1, Release);
    }

    pub(super) fn record_probe_key_down(&self) {
        self.probe_key_downs.fetch_add(1, Release);
    }

    pub(super) fn record_desktop_switch(&self) {
        self.desktop_switches.fetch_add(1, Release);
    }

    pub(super) fn record_session_change(&self, code: usize) {
        match code {
            WTS_SESSION_LOCK => self.session_locks.fetch_add(1, Release),
            WTS_SESSION_UNLOCK => self.session_unlocks.fetch_add(1, Release),
            _ => 0,
        };
        self.session_changes.fetch_add(1, Release);
    }

    /// Count a foreground change by the integrity band of its process token:
    /// `None` when the token could not be read, else (elevated, integrity RID).
    pub(super) fn record_foreground(&self, token: Option<(bool, u32)>) {
        let counter = match token {
            None => &self.foreground_unreadable,
            Some((_, rid)) if rid > HIGH_INTEGRITY_RID => &self.foreground_above_high,
            Some((elevated, rid)) if elevated || rid > MEDIUM_INTEGRITY_RID => {
                &self.foreground_above_medium
            }
            Some(_) => return,
        };
        counter.fetch_add(1, Release);
    }

    /// Publish the echo tick and its marker in a fixed order.
    ///
    /// The marker is cleared before the tick changes and set again after it,
    /// so a reader that sees the same marker on both sides of its tick load
    /// knows that tick was written together with that marker. A tick from an
    /// earlier or later echo can never be paired with it.
    fn store_echo(&self, marker: u32, tick: u64) {
        self.echo_marker.store(0, Release);
        self.echo_tick.store(tick, Release);
        self.echo_marker.store(marker, Release);
    }

    /// The tick recorded with `marker`'s echo, if that echo is the newest one.
    pub(super) fn echo_tick(&self, marker: u32) -> Option<u64> {
        if marker == 0 {
            return None;
        }
        let before = self.echo_marker.load(Acquire);
        let tick = self.echo_tick.load(Acquire);
        let after = self.echo_marker.load(Acquire);
        (before == marker && after == marker).then_some(tick)
    }

    pub(super) fn last_untagged_ms(&self) -> Option<u32> {
        let stored = self.last_untagged_ms.load(Acquire).checked_sub(1)?;
        u32::try_from(stored).ok()
    }

    pub(super) fn snapshot(&self) -> RawInputReadings {
        let read = |counter: &AtomicU64| counter.load(Acquire);
        // Load the counters before the input tick. A caller that compares
        // counters around a heartbeat then reads this tick never misses input
        // that arrived before a counter it already saw.
        let mut readings = RawInputReadings {
            last_untagged_tick: None,
            last_untagged_ms: self.last_untagged_ms(),
            read_failures: read(&self.read_failures),
            desktop_switches: read(&self.desktop_switches),
            session_changes: read(&self.session_changes),
            session_locks: read(&self.session_locks),
            session_unlocks: read(&self.session_unlocks),
            foreground_unreadable: read(&self.foreground_unreadable),
            foreground_above_medium: read(&self.foreground_above_medium),
            foreground_above_high: read(&self.foreground_above_high),
            probe_key_downs: read(&self.probe_key_downs),
        };
        readings.last_untagged_tick = Some(read(&self.last_untagged)).filter(|tick| *tick != 0);
        readings
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_input_packets_with_the_private_tag_never_count_as_the_person() {
        let (private, active) = (0x51, 0x77);
        assert_eq!(sort_packet(private, false, private, active), Packet::Ours);
        assert_eq!(sort_packet(private, true, private, 0), Packet::Ours);
        // Untagged input, and input tagged by anyone else, is the person.
        assert_eq!(sort_packet(0, false, private, active), Packet::Untagged);
        assert_eq!(sort_packet(0x52, false, private, active), Packet::Untagged);
        // Only the pending marker's own release is an echo.
        assert_eq!(
            sort_packet(active, true, private, active),
            Packet::Echo(active)
        );
        assert_eq!(
            sort_packet(active, false, private, active),
            Packet::Untagged
        );
        assert_eq!(sort_packet(active, true, private, 0), Packet::Untagged);
        assert_eq!(sort_packet(0, true, private, 0), Packet::Untagged);
    }

    #[test]
    fn raw_input_echo_tick_pairs_only_with_the_marker_written_alongside_it() {
        let atomics = Atomics::new();
        assert_eq!(atomics.echo_tick(0), None);
        atomics.record(Packet::Echo(5), 100, 1);
        assert_eq!(atomics.echo_tick(5), Some(100));
        atomics.record(Packet::Echo(6), 200, 2);
        assert_eq!(atomics.echo_tick(5), None);
        assert_eq!(atomics.echo_tick(6), Some(200));
        // A writer interrupted between its stores leaves no marker to match.
        atomics.echo_marker.store(0, Release);
        atomics.echo_tick.store(300, Release);
        assert_eq!(atomics.echo_tick(6), None);
        assert_eq!(atomics.echo_tick(0), None);
    }

    #[test]
    fn raw_input_readings_keep_untagged_ticks_and_count_every_gap_signal() {
        let atomics = Atomics::new();
        assert_eq!(atomics.snapshot(), RawInputReadings::default());
        atomics.record(Packet::Ours, 10, 1);
        assert_eq!(atomics.snapshot().last_untagged_tick, None);
        assert_eq!(atomics.last_untagged_ms(), None);
        atomics.record(Packet::Untagged, 0, 0);
        assert_eq!(atomics.snapshot().last_untagged_tick, Some(1));
        assert_eq!(atomics.last_untagged_ms(), Some(0));
        atomics.record(Packet::Untagged, 20, u32::MAX);
        atomics.record(Packet::Echo(9), 30, 3);
        atomics.record_read_failure();
        atomics.record_desktop_switch();
        atomics.record_session_change(WTS_SESSION_LOCK);
        atomics.record_session_change(WTS_SESSION_UNLOCK);
        atomics.record_session_change(0x5);
        atomics.record_foreground(Some((false, MEDIUM_INTEGRITY_RID)));
        atomics.record_foreground(Some((true, MEDIUM_INTEGRITY_RID)));
        atomics.record_foreground(Some((false, HIGH_INTEGRITY_RID)));
        atomics.record_foreground(Some((false, 0x4000)));
        atomics.record_foreground(None);
        atomics.record_probe_key_down();
        assert_eq!(
            atomics.snapshot(),
            RawInputReadings {
                last_untagged_tick: Some(20),
                last_untagged_ms: Some(u32::MAX),
                read_failures: 1,
                desktop_switches: 1,
                session_changes: 3,
                session_locks: 1,
                session_unlocks: 1,
                foreground_unreadable: 1,
                foreground_above_medium: 2,
                foreground_above_high: 1,
                probe_key_downs: 1,
            }
        );
        atomics.reset();
        assert_eq!(atomics.snapshot(), RawInputReadings::default());
        assert_eq!(atomics.echo_tick(9), None);
    }
}
