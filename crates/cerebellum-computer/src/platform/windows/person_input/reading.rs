//! Platform-neutral reading of the Windows Raw Input sink's atomics.
//!
//! The sink only stores `QueryPerformanceCounter` ticks and bumps counters.
//! Here those readings become the times and the coverage generation that the
//! person-input watch reports, so every host can test the decisions.

use super::super::windows_input_coverage::Coverage;
use std::time::{Duration, Instant};

const HIGH_INTEGRITY_RID: u32 = 0x3000;

/// The sink counters whose growth means Raw Input may have missed the person.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct GapCounters {
    pub(super) read_failures: u64,
    pub(super) desktop_switches: u64,
    pub(super) session_changes: u64,
    pub(super) foreground_unreadable: u64,
    pub(super) foreground_above_medium: u64,
    pub(super) foreground_above_high: u64,
}

/// How many recorded foreground changes went to a window that this process's
/// Raw Input may not hear.
///
/// UIPI stops input reaching a lower-integrity reader, never an equal one, so
/// a process at high integrity or above (such as a hosted runner running as
/// administrator) still hears elevated windows. An unreadable own token is
/// treated as medium integrity, and an unreadable foreground token as higher
/// than ours, so both readings err towards missing coverage.
pub(super) fn foreground_gaps(own_integrity_rid: Option<u32>, counters: &GapCounters) -> u64 {
    let always = counters
        .foreground_unreadable
        .wrapping_add(counters.foreground_above_high);
    if own_integrity_rid.is_some_and(|rid| rid >= HIGH_INTEGRITY_RID) {
        always
    } else {
        always.wrapping_add(counters.foreground_above_medium)
    }
}

/// A number that changes whenever Raw Input coverage may have a hole.
///
/// Each part only grows, so any new gap changes the sum. Coverage then
/// restarts from the next heartbeat echoed after the change.
pub(super) fn coverage_generation(
    own_integrity_rid: Option<u32>,
    counters: &GapCounters,
    swallowed_foreign_input: u64,
) -> u64 {
    counters
        .read_failures
        .wrapping_add(counters.desktop_switches)
        .wrapping_add(counters.session_changes)
        .wrapping_add(foreground_gaps(own_integrity_rid, counters))
        .wrapping_add(swallowed_foreign_input)
}

/// Place a sink tick on the `Instant` timeline.
///
/// `now_tick` must be read after `tick` was loaded and before `now`. Both
/// clocks come from the same counter on Windows, so the result is never
/// earlier than the packet's true `Instant`: the gap between the two reads
/// and the rounded-down tick difference both push it later. A later echo
/// claims less coverage, and a later input is more likely to count as seen,
/// so both errors are on the safe side.
///
/// Microsoft documents that counter readings taken on different threads
/// can be out of order by one tick, so a tick slightly ahead of `now_tick`
/// is placed at `now` rather than dropped. Dropping it could hide input.
/// Only an unknown frequency gives no time at all.
pub(super) fn instant_at(
    tick: u64,
    now_tick: u64,
    now: Instant,
    frequency: u64,
) -> Option<Instant> {
    if frequency == 0 {
        return None;
    }
    let behind = now_tick.saturating_sub(tick);
    let nanos = u128::from(behind) * 1_000_000_000 / u128::from(frequency);
    now.checked_sub(Duration::from_nanos(u64::try_from(nanos).ok()?))
}

/// An echo counts only if the sink received it after the heartbeat was
/// posted. Markers are never reused, so this is a second, independent check
/// that the echo answers this post.
pub(super) fn echo_after_post(echo_tick: u64, posted_tick: u64) -> bool {
    posted_tick <= echo_tick
}

/// Combine one heartbeat attempt with the coverage so far.
///
/// `before` and `after` are the generations read around the heartbeat. A
/// change between them, or a missing echo, leaves coverage missing until a
/// later heartbeat echoes with no change around it.
pub(super) fn read_coverage(
    coverage: &mut Coverage,
    before: u64,
    after: u64,
    echo: Option<Instant>,
    last_input: Option<Instant>,
) -> Option<(Instant, Option<Instant>)> {
    coverage.read(before, echo.filter(|_| before == after), last_input)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::person::{person_change, PersonChange, Reading, SeenMarks};

    const FREQUENCY: u64 = 10_000_000;
    const MEDIUM: Option<u32> = Some(0x2000);

    /// A sink tick clock that starts at `now` and runs at 10 MHz.
    struct Clock {
        origin: Instant,
    }

    impl Clock {
        fn tick(ms: u64) -> u64 {
            1_000 + ms * FREQUENCY / 1_000
        }

        fn at(&self, ms: u64) -> Instant {
            self.origin + Duration::from_millis(ms)
        }

        /// Read `tick` as if the reader ran at `now_ms`.
        fn read(&self, tick: u64, now_ms: u64) -> Option<Instant> {
            instant_at(tick, Self::tick(now_ms), self.at(now_ms), FREQUENCY)
        }
    }

    fn seen(at: Instant) -> SeenMarks {
        SeenMarks {
            focused: Reading::Read(None),
            window: Reading::Read(None),
            windows: Reading::Read(Vec::new()),
            press_reply_windows: None,
            after_agent_input: false,
            at,
        }
    }

    #[test]
    fn windows_sink_ticks_land_on_the_instant_timeline_and_never_earlier() {
        let clock = Clock {
            origin: Instant::now(),
        };
        assert_eq!(clock.read(Clock::tick(3), 10), Some(clock.at(3)));
        // One tick at 3 Hz is 333,333,333.3 ns. Dropping the fraction places
        // the tick a third of a nanosecond later, never earlier.
        assert_eq!(
            instant_at(9, 10, clock.at(10), 3),
            Some(clock.at(10) - Duration::from_nanos(333_333_333))
        );
        // A tick one step ahead of the reader's own reading is still input.
        assert_eq!(clock.read(Clock::tick(10) + 1, 10), Some(clock.at(10)));
        assert_eq!(instant_at(1, 2, clock.at(1), 0), None);
    }

    #[test]
    fn windows_echo_must_follow_its_post() {
        assert!(echo_after_post(10, 10));
        assert!(echo_after_post(12, 10));
        assert!(!echo_after_post(9, 10));
    }

    #[test]
    fn windows_elevated_foreground_is_missing_coverage_unless_we_match_its_integrity() {
        let above_medium = GapCounters {
            foreground_above_medium: 1,
            ..GapCounters::default()
        };
        assert_eq!(foreground_gaps(MEDIUM, &above_medium), 1);
        // An unreadable own token counts as medium integrity.
        assert_eq!(foreground_gaps(None, &above_medium), 1);
        // A process already at high integrity still hears elevated windows.
        assert_eq!(foreground_gaps(Some(0x3000), &above_medium), 0);
        for counters in [
            GapCounters {
                foreground_unreadable: 1,
                ..GapCounters::default()
            },
            GapCounters {
                foreground_above_high: 1,
                ..GapCounters::default()
            },
        ] {
            for own in [MEDIUM, None, Some(0x3000)] {
                assert_eq!(foreground_gaps(own, &counters), 1);
            }
        }
        assert_eq!(foreground_gaps(MEDIUM, &GapCounters::default()), 0);
    }

    #[test]
    fn windows_every_gap_counter_moves_the_coverage_generation() {
        let base = GapCounters::default();
        let generation = coverage_generation(MEDIUM, &base, 0);
        for counters in [
            GapCounters {
                read_failures: 1,
                ..base
            },
            GapCounters {
                desktop_switches: 1,
                ..base
            },
            GapCounters {
                session_changes: 1,
                ..base
            },
            GapCounters {
                foreground_unreadable: 1,
                ..base
            },
            GapCounters {
                foreground_above_medium: 1,
                ..base
            },
            GapCounters {
                foreground_above_high: 1,
                ..base
            },
        ] {
            assert_ne!(coverage_generation(MEDIUM, &counters, 0), generation);
        }
        assert_ne!(coverage_generation(MEDIUM, &base, 1), generation);
    }

    #[test]
    fn windows_elevated_window_in_between_heartbeats_restarts_coverage() {
        let clock = Clock {
            origin: Instant::now(),
        };
        let mut coverage = Coverage::default();
        let mut counters = GapCounters::default();
        let mut sample = |counters: &GapCounters, echo_ms: Option<u64>, now_ms| {
            let generation = coverage_generation(MEDIUM, counters, 0);
            let echo = echo_ms.and_then(|ms| clock.read(Clock::tick(ms), now_ms));
            read_coverage(&mut coverage, generation, generation, echo, None)
        };
        assert_eq!(sample(&counters, Some(1), 1), Some((clock.at(1), None)));
        assert_eq!(sample(&counters, Some(2), 2), Some((clock.at(1), None)));
        // An elevated window came to the front and left again between two
        // heartbeats. Its time is a hole, so coverage starts again at 4 ms.
        counters.foreground_above_medium += 1;
        assert_eq!(sample(&counters, Some(4), 4), Some((clock.at(4), None)));
        // Silence while the heartbeat cannot be echoed is not "no person".
        assert_eq!(sample(&counters, None, 5), None);
        assert_eq!(sample(&counters, Some(6), 6), Some((clock.at(6), None)));
    }

    #[test]
    fn windows_gap_during_the_heartbeat_withholds_its_echo() {
        let clock = Clock {
            origin: Instant::now(),
        };
        let mut coverage = Coverage::default();
        let echo = clock.read(Clock::tick(1), 1);
        assert_eq!(read_coverage(&mut coverage, 0, 1, echo, None), None);
        assert_eq!(
            read_coverage(&mut coverage, 1, 1, echo, None),
            Some((clock.at(1), None))
        );
    }

    #[test]
    fn windows_untagged_tick_after_the_read_stops_a_foreground_action() {
        let clock = Clock {
            origin: Instant::now(),
        };
        let (seen, now) = (seen(clock.at(2)), seen(clock.at(5)));
        let mut coverage = Coverage::default();
        let mut check = |last_tick: Option<u64>, echo_ms: u64| {
            let echo = clock.read(Clock::tick(echo_ms), echo_ms);
            let last = last_tick.and_then(|tick| clock.read(tick, echo_ms));
            let (start, last) = read_coverage(&mut coverage, 0, 0, echo, last)
                .expect("continuous Raw Input coverage");
            assert!(start <= seen.at);
            person_change(&seen, &now, true, last)
        };
        assert_eq!(check(None, 1), None);
        // Untagged input the sink stamped before the read is not a change.
        assert_eq!(check(Some(Clock::tick(1)), 4), None);
        assert_eq!(
            check(Some(Clock::tick(3)), 4),
            Some(PersonChange::InputSeen)
        );
    }
}
