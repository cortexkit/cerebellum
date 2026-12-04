use std::time::{Duration, Instant};

use crate::dispatch::UnitPostCosts;

// Floor estimates leave room for the first tree walk and ancestry read, then
// distinguish bounded state/role reads from repeated walks on older registries.
const FIRST_WITH_HISTORY: u64 = 35;
const LATER_WITH_HISTORY: u64 = 8;
const FIRST_WITH_WALK: u64 = 55;
const LATER_WITH_WALK: u64 = 30;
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
    history: WorkCosts,
    walk: WorkCosts,
    transition: UnitPostCosts,
}

impl Default for TypingCosts {
    fn default() -> Self {
        Self {
            history: WorkCosts::new(),
            walk: WorkCosts::new(),
            transition: UnitPostCosts::new(),
        }
    }
}

impl TypingCosts {
    fn work(&mut self, history: bool) -> &mut WorkCosts {
        if history {
            &mut self.history
        } else {
            &mut self.walk
        }
    }

    pub(super) fn capacity(
        &mut self,
        bound: u64,
        interval: Duration,
        history: bool,
        now: Instant,
    ) -> u64 {
        let transition = reserve(&self.transition, FRONT_AND_RESTORE, now);
        let work = self.work(history);
        let (first, later) = if history {
            (FIRST_WITH_HISTORY, LATER_WITH_HISTORY)
        } else {
            (FIRST_WITH_WALK, LATER_WITH_WALK)
        };
        let base = transition.saturating_add(reserve(&work.first, first, now));
        let additional = round_up_ms(interval).saturating_add(reserve(&work.later, later, now));
        bound
            .checked_sub(base)
            .map_or(0, |left| 1 + left / additional)
    }

    pub(super) fn record_unit(&mut self, began: Instant, history: bool, first: bool) {
        let now = Instant::now();
        let work = self.work(history);
        let costs = if first {
            &mut work.first
        } else {
            &mut work.later
        };
        costs.record(round_up_ms(now.duration_since(began)), now);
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
    fn capacity_counts_the_first_walk_all_pacing_and_recent_slow_units() {
        let now = Instant::now();
        let interval = Duration::from_millis(20);
        let mut costs = TypingCosts::default();
        // 40 ms to front and restore, 35 for the first unit, and 28 for each
        // later unit (including its 20 ms pause).
        assert_eq!(costs.capacity(158, interval, true, now), 3);
        assert_eq!(costs.capacity(159, interval, true, now), 4);
        assert_eq!(costs.capacity(159, interval, false, now), 2);
        costs.history.later.record(55, now);
        assert_eq!(costs.capacity(200, interval, true, now), 2);
        let aged = now + crate::dispatch::UNIT_POST_COST_MAX_AGE;
        assert_eq!(costs.capacity(200, interval, true, aged), 5);
    }
}
