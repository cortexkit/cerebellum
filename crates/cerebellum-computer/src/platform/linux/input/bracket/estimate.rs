use std::time::{Duration, Instant};

use crate::dispatch::UnitPostCosts;

// With a confirmed history, classification and the window snapshot run once,
// separately from the identical checks on each posting unit.
const CLASSIFICATION: u64 = 27 + 2;
const FIRST_WITH_HISTORY: u64 = 8;
// Every later unit still waits for the toolkit to handle the preceding key.
const APP_ROUND_TRIP: u64 = 2;
const LATER_WITH_HISTORY: u64 = FIRST_WITH_HISTORY + APP_ROUND_TRIP;
const FIRST_WITH_WALK: u64 = 55;
const LATER_WITH_WALK: u64 = 30 + APP_ROUND_TRIP;
const FRONT_AND_RESTORE: u64 = 40;

struct WorkCosts {
    first: UnitPostCosts,
    later: UnitPostCosts,
}

impl WorkCosts {
    const fn new() -> Self {
        Self {
            first: UnitPostCosts::new(),
            later: UnitPostCosts::new(),
        }
    }
}

pub(in crate::platform::linux::input) struct TypingCosts {
    classification: UnitPostCosts,
    history: WorkCosts,
    walk: WorkCosts,
    transition: UnitPostCosts,
}

impl Default for TypingCosts {
    fn default() -> Self {
        Self {
            classification: UnitPostCosts::new(),
            history: WorkCosts::new(),
            walk: WorkCosts::new(),
            transition: UnitPostCosts::new(),
        }
    }
}

impl TypingCosts {
    fn work(&self, history: bool) -> (&WorkCosts, u64, u64) {
        if history {
            (&self.history, FIRST_WITH_HISTORY, LATER_WITH_HISTORY)
        } else {
            (&self.walk, FIRST_WITH_WALK, LATER_WITH_WALK)
        }
    }

    pub(super) fn unit_reserve(&self, history: bool, first: bool, now: Instant) -> Duration {
        let (costs, first_floor, later_floor) = self.work(history);
        Duration::from_millis(if first {
            typical(&costs.first, first_floor, now)
        } else {
            typical(&costs.later, later_floor, now)
        })
    }

    pub(super) fn capacity(
        &self,
        bound: u64,
        interval: Duration,
        history: bool,
        restore_request_reserve: Duration,
        now: Instant,
    ) -> u64 {
        let transition_floor = FRONT_AND_RESTORE.max(round_up_ms(restore_request_reserve));
        let transition = reserve(&self.transition, transition_floor, now);
        let (costs, first_floor, later_floor) = self.work(history);
        let classification = if history {
            reserve(&self.classification, CLASSIFICATION, now)
        } else {
            0
        };
        let first = typical(&costs.first, first_floor, now);
        let later = typical(&costs.later, later_floor, now);
        let first_worst = reserve(&costs.first, first_floor, now);
        let later_worst = reserve(&costs.later, later_floor, now);
        // Budget one toolkit stall, not one on every unit. Use the larger
        // excess over usual work, since the stall can occur on either kind
        // of unit. The cutoff still applies to every post.
        let outlier = (first_worst - first).max(later_worst - later);
        let pacing = round_up_ms(interval);
        #[cfg(feature = "desk-probe")]
        cerebellum_linux::desk_trace::note(
            "bracket",
            "typing reserves",
            format_args!("front_and_restore={transition} ms; pre_grab_classification_and_snapshot={classification} ms; first_unit={first} ms (worst {first_worst} ms); later_unit={later} ms (worst {later_worst} ms); outlier={outlier} ms once; pacing={pacing} ms per gap"),
        );
        let base = transition.saturating_add(classification);
        if bound < base.saturating_add(first_worst) {
            return 0;
        }
        let additional = pacing.saturating_add(later);
        let remaining = bound.saturating_sub(base.saturating_add(first).saturating_add(outlier));
        1 + remaining / additional
    }

    pub(super) fn record_unit(&mut self, began: Instant, now: Instant, history: bool, first: bool) {
        let work = if history {
            &mut self.history
        } else {
            &mut self.walk
        };
        let costs = if first {
            &mut work.first
        } else {
            &mut work.later
        };
        costs.record(round_up_ms(now.duration_since(began)), now);
    }

    pub(super) fn record_classification(&mut self, began: Instant) {
        let now = Instant::now();
        self.classification
            .record(round_up_ms(now.duration_since(began)), now);
    }

    pub(super) fn record_transition(&mut self, front: Duration, restore_ms: u64) {
        self.transition.record(
            round_up_ms(front)
                .saturating_add(restore_ms)
                .saturating_add(1),
            Instant::now(),
        );
    }
}

fn reserve(costs: &UnitPostCosts, floor: u64, now: Instant) -> u64 {
    costs.maximum(now).unwrap_or_default().max(floor)
}

fn typical(costs: &UnitPostCosts, floor: u64, now: Instant) -> u64 {
    costs
        .upper_quartile_without_max(now)
        .unwrap_or_default()
        .max(floor)
}

fn round_up_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos().div_ceil(1_000_000)).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_counts_classification_all_pacing_and_recent_slow_units() {
        let now = Instant::now();
        let interval = Duration::from_millis(20);
        let mut costs = TypingCosts::default();
        // 40 ms to front and restore, 29 to classify and take the window
        // snapshot, 8 for the first unit, and 10 + 20 per repeat.
        assert_eq!(costs.capacity(166, interval, true, Duration::ZERO, now), 3);
        assert_eq!(costs.capacity(167, interval, true, Duration::ZERO, now), 4);
        assert_eq!(costs.capacity(167, interval, false, Duration::ZERO, now), 2);
        costs.history.first.record(55, now);
        assert_eq!(costs.capacity(123, interval, true, Duration::ZERO, now), 0);
        assert_eq!(costs.capacity(124, interval, true, Duration::ZERO, now), 1);
        assert_eq!(costs.capacity(200, interval, true, Duration::ZERO, now), 3);
        let aged = now + crate::dispatch::UNIT_POST_COST_MAX_AGE;
        assert_eq!(costs.capacity(200, interval, true, Duration::ZERO, aged), 5);
    }

    #[test]
    fn one_second_fronted_typing_capacity_counts_the_restore_request_reserve() {
        let now = Instant::now();
        let interval = Duration::ZERO;
        let restore_reserve = Duration::from_millis(50);
        let mut costs = TypingCosts::default();
        assert_eq!(
            costs.capacity(1_000, interval, true, restore_reserve, now),
            92
        );
        // A larger minimum reserve for fronting and restoring leaves time for one less tap.
        assert_eq!(costs.capacity(977, interval, true, Duration::ZERO, now), 91);
        assert_eq!(
            costs.capacity(977, interval, true, restore_reserve, now),
            90
        );
        costs.record_transition(Duration::from_millis(200), 30);
        assert_eq!(
            costs.capacity(1_000, interval, true, restore_reserve, Instant::now()),
            74
        );
    }

    #[test]
    fn history_reserves_one_slow_unit_then_the_recent_upper_quartile() {
        let now = Instant::now();
        let interval = Duration::from_millis(20);
        let mut costs = TypingCosts::default();
        for sample in [5, 8, 9, 13, 16, 19, 21, 53] {
            costs.history.later.record(sample, now);
        }
        // 40 + 29 + 8 for the first unit, 53 + 20 for the second, and
        // 19 + 20 for the third. The later spike cannot block a single unit.
        assert_eq!(costs.capacity(77, interval, true, Duration::ZERO, now), 1);
        assert_eq!(costs.capacity(188, interval, true, Duration::ZERO, now), 2);
        assert_eq!(costs.capacity(189, interval, true, Duration::ZERO, now), 3);
    }

    #[test]
    fn history_sets_aside_the_spike_even_with_only_three_later_samples() {
        let now = Instant::now();
        let mut costs = TypingCosts::default();
        costs.history.first.record(13, now);
        costs.history.later.record(50, now);
        assert_eq!(
            costs.capacity(200, Duration::ZERO, true, Duration::ZERO, now),
            3
        );
        costs.history.later.record(11, now);
        costs.history.later.record(8, now);
        // 40 + 29 + 13, then 50 once and 11 per repeat. In a short sample
        // window, including 50 in the upper quartile would count it on every repeat.
        assert_eq!(
            costs.capacity(200, Duration::ZERO, true, Duration::ZERO, now),
            8
        );
        assert_eq!(
            costs.capacity(200, Duration::from_millis(20), true, Duration::ZERO, now),
            3
        );
    }

    #[test]
    fn fallback_reserves_the_later_outlier_only_if_a_later_unit_fits() {
        let now = Instant::now();
        let interval = Duration::from_millis(20);
        let mut costs = TypingCosts::default();
        for sample in [32, 32, 60, 32] {
            costs.walk.later.record(sample, now);
        }
        // First walk costs 40 + 55, first repeat costs 60 + 20, and a
        // second repeat costs 32 + 20, not another 60 + 20.
        assert_eq!(costs.capacity(95, interval, false, Duration::ZERO, now), 1);
        assert_eq!(costs.capacity(174, interval, false, Duration::ZERO, now), 1);
        assert_eq!(costs.capacity(175, interval, false, Duration::ZERO, now), 2);
        assert_eq!(costs.capacity(226, interval, false, Duration::ZERO, now), 2);
        assert_eq!(costs.capacity(227, interval, false, Duration::ZERO, now), 3);
    }

    #[test]
    fn new_history_samples_evict_a_slow_sample_of_the_same_kind() {
        let now = Instant::now();
        let interval = Duration::from_millis(20);
        let mut costs = TypingCosts::default();
        costs.record_unit(now - Duration::from_millis(55), now, true, false);
        assert_eq!(costs.capacity(200, interval, true, Duration::ZERO, now), 2);
        for _ in 0..8 {
            costs.record_unit(now - Duration::from_millis(5), now, true, false);
        }
        assert_eq!(costs.capacity(200, interval, true, Duration::ZERO, now), 5);
    }
}
