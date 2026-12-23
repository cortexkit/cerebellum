//! Platform-neutral reading of the Windows Raw Input sink's atomics.
//!
//! The sink only stores `QueryPerformanceCounter` ticks and bumps counters.
//! Here those readings become the times and the coverage generation that the
//! person-input watch reports, so every host can test the decisions.

use super::super::windows_input_coverage::Coverage;
use std::sync::atomic::{AtomicU64, Ordering::*};
use std::time::{Duration, Instant};

const HIGH_INTEGRITY_RID: u32 = 0x3000;

/// `GetTickCount` moves in steps of about 16 ms, and Windows may set its
/// last-input time a little after it sent out the event. Two steps cover both.
/// A touch this soon after an event we know of can't be told from that event.
const TICK_SLACK_MS: u32 = 32;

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

/// Whether Windows registered input that the watch didn't see.
///
/// The sink hears keyboards and mice only. Touch, pen and the touch keyboard
/// may never reach it, but they move Windows' last-input time. That time must
/// therefore be explained by the last event the sink recorded (`seen`), or by
/// `accounted`: our own last post, which moves it too, or input already counted
/// as missing. All values are on the `GetTickCount` clock, which wraps every
/// 49.7 days, so their ages at `now` are compared; read `now` after the others.
///
/// The sink stamps an event when it receives it, never before Windows
/// registered it, so an event it recorded explains the last-input time however
/// late it was. An event still in the sink's queue looks unseen: ask again
/// before believing it.
pub(super) fn input_unseen(
    last_input: Option<u32>,
    seen: Option<u32>,
    accounted: Option<u32>,
    now: u32,
) -> bool {
    let Some(last_input) = last_input else {
        // Without the time, a touch would stay unnoticed.
        return true;
    };
    let age = now.wrapping_sub(last_input);
    // Half the clock's range is far more than any real gap between inputs here,
    // so it is a time ahead of `now`.
    let age = if age < 1 << 31 { age } else { 0 };
    let newer_than = |known: Option<u32>| {
        known.is_none_or(|known| age.saturating_add(TICK_SLACK_MS) < now.wrapping_sub(known))
    };
    newer_than(seen) && newer_than(accounted)
}

/// The readings that [`input_unseen`] compares, all in `GetTickCount` time.
pub(super) trait InputTimes {
    /// When Windows last registered input.
    fn last_input(&self) -> Option<u32>;
    /// When the sink last recorded input that isn't ours.
    fn last_seen(&self) -> Option<u32>;
    fn now(&self) -> u32;
}

/// Input from someone else that Raw Input didn't deliver.
pub(super) struct UnseenInput {
    /// Input that the routing hook swallowed.
    swallowed: AtomicU64,
    /// Input that only Windows' last-input time shows: from a touch screen, a
    /// pen, or any other device the sink isn't registered for.
    touches: AtomicU64,
    /// Input up to this `GetTickCount` time needs no explanation: this process
    /// sent it, or it is counted already. Stored plus one; 0 means "never".
    accounted: AtomicU64,
}

impl UnseenInput {
    pub(super) const fn new() -> Self {
        Self {
            swallowed: AtomicU64::new(0),
            touches: AtomicU64::new(0),
            accounted: AtomicU64::new(0),
        }
    }

    pub(super) fn note_swallowed(&self) {
        self.swallowed.fetch_add(1, AcqRel);
    }

    /// Everything counted so far.
    pub(super) fn count(&self) -> u64 {
        self.swallowed
            .load(Acquire)
            .wrapping_add(self.touches.load(Acquire))
    }

    /// The touches among them. The hook also swallows the echo of our own
    /// heartbeat when another program took our tag off it, so what it swallowed
    /// doesn't show that someone else did anything.
    pub(super) fn touches(&self) -> u64 {
        self.touches.load(Acquire)
    }

    pub(super) fn account_until(&self, tick: u32) {
        self.accounted.store(u64::from(tick) + 1, Release);
    }

    /// Count a touch if Windows has registered input that neither the sink
    /// recorded nor this process sent. `wait` lets some time pass for the sink
    /// to catch up, and is false once it has had enough.
    pub(super) fn look(&self, times: &impl InputTimes, mut wait: impl FnMut() -> bool) {
        loop {
            let accounted = self.accounted.load(Acquire);
            let last = times.last_input();
            let seen = times.last_seen();
            let accounted_ms = accounted.checked_sub(1).map(|tick| tick as u32);
            // Read the current tick last, so that no reading lies ahead of it.
            if !input_unseen(last, seen, accounted_ms, times.now()) {
                return;
            }
            if last.is_none() || !wait() {
                self.touches.fetch_add(1, AcqRel);
                if let Some(last) = last {
                    // Count it once. A failed exchange means that we have posted
                    // since, which accounts for more than this.
                    let _ = self.accounted.compare_exchange(
                        accounted,
                        u64::from(last) + 1,
                        AcqRel,
                        Acquire,
                    );
                }
                return;
            }
        }
    }

    /// Send our own input. It moves Windows' last-input time, so a touch that
    /// came before it has to be found now.
    pub(super) fn post_own(&self, times: &impl InputTimes, post: impl FnOnce() -> usize) -> usize {
        self.look(times, || false);
        self.account_for_post(times, post)
    }

    /// A touch that ends while `post` runs is hidden by it. One that lasts
    /// longer moves the last-input time again and is found by the next look.
    pub(super) fn account_for_post(
        &self,
        times: &impl InputTimes,
        post: impl FnOnce() -> usize,
    ) -> usize {
        self.account_until(times.now());
        let posted = post();
        self.account_until(times.now());
        posted
    }
}

/// A number that changes whenever Raw Input coverage may have a hole.
///
/// Each part only grows, so any new gap changes the sum. Coverage then
/// restarts from the next heartbeat echoed after the change.
pub(super) fn coverage_generation(
    own_integrity_rid: Option<u32>,
    counters: &GapCounters,
    unseen_input: u64,
) -> u64 {
    counters
        .read_failures
        .wrapping_add(counters.desktop_switches)
        .wrapping_add(counters.session_changes)
        .wrapping_add(foreground_gaps(own_integrity_rid, counters))
        .wrapping_add(unseen_input)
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
    use std::cell::Cell;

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
    fn windows_touch_that_only_the_last_input_time_shows_is_unseen() {
        // Last raw event at 1,000 ms, our last heartbeat at 2,000 ms.
        assert!(input_unseen(Some(3_000), Some(1_000), Some(2_000), 3_500));
        assert!(input_unseen(Some(3_000), Some(1_000), Some(2_000), 90_000));
        // A tablet without a keyboard or mouse never gives a raw event.
        assert!(input_unseen(Some(3_000), None, Some(2_000), 3_500));
        // An unreadable last-input time can't rule a touch out.
        assert!(input_unseen(None, Some(3_000), Some(3_000), 3_000));
    }

    #[test]
    fn windows_key_press_and_mouse_move_are_seen_however_late_the_sink_ran() {
        let own = Some(2_000);
        // Windows registered the event at 3,000 ms.
        for received in [3_000, 3_001, 3_040, 3_400] {
            assert!(!input_unseen(Some(3_000), Some(received), own, 3_500));
        }
        // Both readings step by 16 ms, and Windows' own can be one step later.
        assert!(!input_unseen(Some(3_016), Some(3_000), own, 3_500));
        assert!(!input_unseen(Some(3_032), Some(3_000), own, 3_500));
        assert!(input_unseen(Some(3_047), Some(3_000), own, 3_500));
        // It is the same event for as long as nothing else happens.
        assert!(!input_unseen(Some(3_000), Some(3_010), own, 90_000_000));
    }

    #[test]
    fn windows_event_still_in_the_sinks_queue_is_seen_once_it_was_received() {
        let own = Some(2_000);
        assert!(input_unseen(Some(3_000), Some(1_000), own, 3_002));
        assert!(!input_unseen(Some(3_000), Some(3_004), own, 3_005));
    }

    #[test]
    fn windows_our_own_input_does_not_count_as_someone_elses() {
        // We stamp before and after the post; Windows' time lies in between.
        assert!(!input_unseen(Some(3_000), Some(1_000), Some(3_000), 3_500));
        assert!(!input_unseen(Some(3_016), None, Some(3_000), 3_500));
        // A touch after our own event is still found.
        assert!(input_unseen(Some(3_200), Some(1_000), Some(3_000), 3_500));
    }

    #[test]
    fn windows_last_input_comparison_survives_the_clock_wrapping() {
        let before = u32::MAX - 99;
        // Pressed just before the wrap, received after it.
        assert!(!input_unseen(Some(before), Some(5), None, 400));
        // Touched after the wrap, with every known event before it.
        assert!(input_unseen(Some(200), Some(before), Some(before), 400));
        assert!(!input_unseen(Some(before), Some(before), Some(before), 400));
        // A time ahead of `now` is the newest input there can be.
        assert!(input_unseen(Some(500), Some(100), Some(100), 400));
    }

    #[test]
    fn windows_touch_restarts_coverage_so_only_an_action_from_an_older_read_stops() {
        let clock = Clock {
            origin: Instant::now(),
        };
        let mut coverage = Coverage::default();
        let mut unseen = 0;
        // Each reading asks about unseen input first, then sends its heartbeat.
        let mut since = |last_input: u32, own: u32, now_ms: u32| {
            unseen += u64::from(input_unseen(Some(last_input), None, Some(own), now_ms));
            let generation = coverage_generation(MEDIUM, &GapCounters::default(), unseen);
            let echo = clock.read(Clock::tick(now_ms.into()), now_ms.into());
            read_coverage(&mut coverage, generation, generation, echo, None)
                .expect("the heartbeat came back")
                .0
        };
        assert_eq!(since(0, 0, 100), clock.at(100));
        assert_eq!(since(100, 100, 1_000), clock.at(100));
        // Touched at 1,500 ms: a read at 1,000 ms no longer has cover.
        assert_eq!(since(1_500, 1_000, 2_000), clock.at(2_000));
        // A read at 2,000 ms has it, and the action after it goes ahead.
        assert_eq!(since(2_000, 2_000, 3_000), clock.at(2_000));
    }

    /// A desk with a keyboard, a mouse and a touch screen.
    #[derive(Default)]
    struct Desk {
        now: Cell<u32>,
        last_input: Cell<u32>,
        last_seen: Cell<u32>,
    }

    impl InputTimes for Desk {
        fn last_input(&self) -> Option<u32> {
            Some(self.last_input.get())
        }
        fn last_seen(&self) -> Option<u32> {
            Some(self.last_seen.get())
        }
        fn now(&self) -> u32 {
            self.now.get()
        }
    }

    impl Desk {
        fn pass(&self, ms: u32) {
            self.now.set(self.now.get() + ms);
        }
        /// Input that Windows registers now and the sink doesn't hear.
        fn touch(&self) {
            self.last_input.set(self.now.get());
        }
    }

    /// Type three pieces as the bracket does, with `at` run at each step, and
    /// return how many were sent before a touch stopped the sequence.
    fn pieces_sent(unseen: &UnseenInput, at: impl Fn(&Desk, &str)) -> usize {
        let desk = Desk::default();
        desk.now.set(10_000);
        unseen.account_until(10_000);
        desk.touch();
        desk.pass(1_000);
        at(&desk, "before the sequence");
        unseen.look(&desk, || false);
        let start = unseen.touches();
        for (sent, piece) in ["first", "second", "third"].iter().enumerate() {
            at(&desk, &format!("before the {piece} piece"));
            desk.pass(40);
            unseen.look(&desk, || false);
            if unseen.touches() != start {
                return sent;
            }
            unseen.post_own(&desk, || {
                // Our own events move the last-input time like anyone's.
                desk.pass(5);
                desk.touch();
                at(&desk, &format!("during the {piece} piece"));
                desk.pass(5);
                desk.touch();
                128
            });
            desk.pass(40);
            at(&desk, &format!("after the {piece} piece"));
        }
        3
    }

    #[test]
    fn windows_our_own_pieces_never_stop_their_sequence() {
        let unseen = UnseenInput::new();
        assert_eq!(pieces_sent(&unseen, |_, _| {}), 3);
        assert_eq!(unseen.count(), 0);
        // The echo of our heartbeat came back without its tag.
        let sent = pieces_sent(&unseen, |_, step| {
            if step == "before the second piece" {
                unseen.note_swallowed();
            }
        });
        assert_eq!((sent, unseen.count()), (3, 1));
        // A mouse move reached the sink. The hook reports it as the person.
        let sent = pieces_sent(&UnseenInput::new(), |desk, step| {
            if step == "before the second piece" {
                desk.touch();
                desk.last_seen.set(desk.now());
            }
        });
        assert_eq!(sent, 3);
    }

    #[test]
    fn windows_touch_stops_the_sequence_before_its_next_piece() {
        for (touched, sent) in [
            // The checks before the sequence deal with an earlier touch.
            ("before the sequence", 3),
            ("before the first piece", 0),
            ("before the second piece", 1),
            ("after the first piece", 1),
            ("after the second piece", 2),
            // Nothing is left to stop.
            ("after the third piece", 3),
        ] {
            let stopped = pieces_sent(&UnseenInput::new(), |desk, step| {
                if step == touched {
                    desk.touch();
                }
            });
            assert_eq!(stopped, sent, "touched {touched}");
        }
    }

    #[test]
    fn windows_touch_that_began_during_a_piece_stops_the_next_one() {
        let finger_down = Cell::new(false);
        let sent = pieces_sent(&UnseenInput::new(), |desk, step| {
            match step {
                "during the first piece" => finger_down.set(true),
                // The finger lifts, which is input of its own.
                "after the first piece" if finger_down.get() => desk.touch(),
                _ => {}
            }
        });
        assert_eq!(sent, 1);
    }

    #[test]
    fn windows_sink_gets_its_time_to_catch_up_before_a_touch_is_counted() {
        let (unseen, desk) = (UnseenInput::new(), Desk::default());
        unseen.account_until(0);
        desk.pass(5_000);
        desk.touch();
        let mut waits = 0;
        unseen.look(&desk, || {
            waits += 1;
            desk.pass(1);
            if waits == 3 {
                desk.last_seen.set(desk.now());
            }
            true
        });
        assert_eq!((waits, unseen.count()), (3, 0));
        desk.pass(1_000);
        desk.touch();
        for _ in 0..2 {
            unseen.look(&desk, || false);
        }
        assert_eq!(unseen.touches(), 1, "one touch counts once");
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
