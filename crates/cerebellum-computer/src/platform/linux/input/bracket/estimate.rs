use std::time::{Duration, Instant};

use crate::dispatch::UnitPostCosts;

// With a confirmed history, reserve the once-per-bracket classification
// separately from the identical checks on each posting unit.
const CLASSIFICATION: u64 = 27;
// Measured units already include the pre-grab app round trip. Reserve for it
// in the floors as well, so cold estimates count it on every unit.
const APP_ROUND_TRIP: u64 = 2;
const UNIT_WITH_HISTORY: u64 = 8 + APP_ROUND_TRIP;
const FIRST_WITH_WALK: u64 = 55 + APP_ROUND_TRIP;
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
    history_unit: UnitPostCosts,
    walk: WorkCosts,
    transition: UnitPostCosts,
}

impl Default for TypingCosts {
    fn default() -> Self {
        Self {
            classification: UnitPostCosts::new(),
            history_unit: UnitPostCosts::new(),
            walk: WorkCosts::new(),
            transition: UnitPostCosts::new(),
        }
    }
}

impl TypingCosts {
    pub(super) fn capacity(
        &self,
        bound: u64,
        interval: Duration,
        history: bool,
        now: Instant,
    ) -> u64 {
        let transition = reserve(&self.transition, FRONT_AND_RESTORE, now);
        let (classification, first, later) = if history {
            let unit = reserve(&self.history_unit, UNIT_WITH_HISTORY, now);
            (
                reserve(&self.classification, CLASSIFICATION, now),
                unit,
                unit,
            )
        } else {
            (
                0,
                reserve(&self.walk.first, FIRST_WITH_WALK, now),
                reserve(&self.walk.later, LATER_WITH_WALK, now),
            )
        };
        let pacing = round_up_ms(interval);
        #[cfg(feature = "desk-probe")]
        cerebellum_linux::desk_trace::note(
            "bracket",
            "typing reserves",
            format_args!("front_and_restore={transition} ms; pre_grab_classification={classification} ms; first_unit={first} ms; later_unit={later} ms; pacing={pacing} ms per gap"),
        );
        let base = transition
            .saturating_add(classification)
            .saturating_add(first);
        let additional = pacing.saturating_add(later);
        bound
            .checked_sub(base)
            .map_or(0, |left| 1 + left / additional)
    }

    pub(super) fn record_unit(&mut self, began: Instant, now: Instant, history: bool, first: bool) {
        let costs = if history {
            &mut self.history_unit
        } else if first {
            &mut self.walk.first
        } else {
            &mut self.walk.later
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
        // 40 ms to front and restore, 27 to classify, 10 per unit (including
        // the app round trip) and 20 per gap.
        assert_eq!(costs.capacity(166, interval, true, now), 3);
        assert_eq!(costs.capacity(167, interval, true, now), 4);
        assert_eq!(costs.capacity(167, interval, false, now), 2);
        costs.history_unit.record(55, now);
        assert_eq!(costs.capacity(200, interval, true, now), 2);
        let aged = now + crate::dispatch::UNIT_POST_COST_MAX_AGE;
        assert_eq!(costs.capacity(200, interval, true, aged), 5);
    }

    #[test]
    fn later_history_units_evict_a_slow_first_unit_without_waiting_for_its_age() {
        let now = Instant::now();
        let interval = Duration::from_millis(20);
        let mut costs = TypingCosts::default();
        costs.record_unit(now - Duration::from_millis(55), now, true, true);
        assert_eq!(costs.capacity(200, interval, true, now), 2);
        for _ in 0..8 {
            costs.record_unit(now - Duration::from_millis(5), now, true, false);
        }
        assert_eq!(costs.capacity(200, interval, true, now), 5);
    }
}
