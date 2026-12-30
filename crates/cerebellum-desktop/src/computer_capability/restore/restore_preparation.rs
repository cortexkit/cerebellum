//! Time from the start of the owner's restore preparation to the first
//! native restore write: the reads and setup the restore makes once it
//! stops waiting, which the restore reserve must cover so that a restore
//! begun at the start of the reserve still makes its request by the
//! deadline. The reserve also covers the time the thread that fronted the
//! target still spends finishing the action or releasing input after the
//! reserve starts, plus the time to start the restore thread.
//!
//! Kept in memory like the restore samples: the largest of the last few
//! measurements, never below `RESTORE_PREPARATION_RESERVE_MS` and never
//! above `RESTORE_PREPARATION_RESERVE_MAX_MS`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use cerebellum_computer::platform::RestoreWriteCheck;

use super::fronting_now;

/// How many recent preparations count.
const SAMPLES: usize = 8;

static SAMPLES_BY_STAGE: Mutex<ReserveSamples> = Mutex::new(ReserveSamples::new());
static EXPIRED_WRITES: AtomicU64 = AtomicU64::new(0);
static EXPIRED_OS_DELAY: AtomicU64 = AtomicU64::new(0);
static EXPIRED_INTERNAL: AtomicU64 = AtomicU64::new(0);
static PREVIOUS_BIND_UNAVAILABLE: AtomicU64 = AtomicU64::new(0);
static HELD_RELEASE_NATIVE_OVERRUN: AtomicU64 = AtomicU64::new(0);
static HELD_RELEASE_NO_NATIVE_OVERRUN: AtomicU64 = AtomicU64::new(0);

pub fn held_release_counts() -> (u64, u64) {
    (
        HELD_RELEASE_NATIVE_OVERRUN.load(Ordering::Relaxed),
        HELD_RELEASE_NO_NATIVE_OVERRUN.load(Ordering::Relaxed),
    )
}

pub(super) fn record_held_release(native_overrun: bool) {
    let count = if native_overrun {
        &HELD_RELEASE_NATIVE_OVERRUN
    } else {
        &HELD_RELEASE_NO_NATIVE_OVERRUN
    };
    count.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn previous_bind_failed() {
    PREVIOUS_BIND_UNAVAILABLE.fetch_add(1, Ordering::Relaxed);
}

pub fn previous_bind_failures() -> u64 {
    PREVIOUS_BIND_UNAVAILABLE.load(Ordering::Relaxed)
}

pub fn expired_writes() -> u64 {
    EXPIRED_WRITES.load(Ordering::Relaxed)
}

pub fn expired_os_delay() -> u64 {
    EXPIRED_OS_DELAY.load(Ordering::Relaxed)
}

pub fn expired_internal() -> u64 {
    EXPIRED_INTERNAL.load(Ordering::Relaxed)
}

/// The last check before a native restore write: the first write must be
/// inside its deadline.
pub(super) struct NativeWriteCheck<'a> {
    pub(super) deadline: Option<&'a mut WriteDeadline>,
    pub(super) late_permit: Option<&'a dyn Fn() -> bool>,
}

impl RestoreWriteCheck for NativeWriteCheck<'_> {
    fn permit(&mut self) -> bool {
        self.deadline.as_mut().is_none_or(|guard| guard.permit())
            && self.late_permit.is_none_or(|permit| permit())
    }

    fn identity_read(&mut self, started: Instant, finished: Instant) {
        if let Some(guard) = &mut self.deadline {
            guard.os_read(started, finished);
        }
    }
}

/// Admission for the first native restore request, after the safety reads
/// and platform preparation. A fallback after a timely primary request is
/// still governed by the ordinary restore confirmation and safety checks.
pub(super) struct WriteDeadline {
    deadline: Instant,
    /// When the restore reserve starts: the decision waits no longer.
    reserve_start: Option<Instant>,
    /// When the owner began this decision's restore preparation.
    started: Instant,
    thread_setup: Duration,
    late_entry: Option<Duration>,
    boundary_at: Option<Instant>,
    /// The first boundary was the native write itself, not a miss found
    /// before it.
    reached_write: bool,
    os_reads: Duration,
    /// A native call, the owner's own before the decision or a read inside
    /// it, was still running when the deadline passed.
    deadline_during_os_read: bool,
    /// The span of the owner's native call before this decision that was
    /// still running at the deadline, if any.
    native_overrun: Option<(Instant, Instant)>,
    pub(super) expired: bool,
}

impl WriteDeadline {
    pub(super) fn new(
        deadline: Instant,
        reserve_start: Option<Instant>,
        started: Instant,
        native_overrun: Option<(Instant, Instant)>,
    ) -> Self {
        Self {
            deadline,
            reserve_start,
            started,
            thread_setup: Duration::ZERO,
            late_entry: None,
            boundary_at: None,
            reached_write: false,
            os_reads: Duration::ZERO,
            deadline_during_os_read: native_overrun.is_some(),
            native_overrun,
            expired: false,
        }
    }

    pub(super) fn with_tail_from(mut self, entered: Instant) -> Self {
        self.thread_setup = self.started.saturating_duration_since(entered);
        if let Some(reserve) = self.reserve_start.filter(|reserve| entered > *reserve) {
            let late_entry = entered.duration_since(reserve);
            // Train on wind-down work, not the part of a native stall that
            // overlapped the reserve before the owner entered the decision.
            let native_delay = self.native_overrun.map_or(Duration::ZERO, |(start, end)| {
                end.min(entered)
                    .saturating_duration_since(start.max(reserve))
            });
            self.late_entry = Some(late_entry.saturating_sub(native_delay));
        }
        self
    }

    /// How long the decision may still wait before it must prepare its
    /// request: zero once the reserve has started.
    pub(super) fn wait_left(&self) -> Option<Duration> {
        self.reserve_start
            .map(|at| at.saturating_duration_since(fronting_now()))
    }

    /// The decision stopped waiting: what follows is its preparation.
    pub(super) fn preparation_started(&mut self) {
        if self.boundary_at.is_none() {
            self.started = fronting_now();
            self.os_reads = Duration::ZERO;
        }
    }

    /// At the first native restore write: admitted only by the deadline,
    /// and the outcome is fixed at this first boundary.
    pub(super) fn permit(&mut self) -> bool {
        if self.boundary_at.is_some() {
            return !self.expired;
        }
        let now = fronting_now();
        self.boundary_at = Some(now);
        self.reached_write = true;
        if now > self.deadline {
            self.expire(now);
            return false;
        }
        true
    }

    /// Before a native call that precedes the first write: once the deadline
    /// has passed, that write can no longer be made in time, and the miss is
    /// counted here as it would be at the write.
    pub(super) fn missed(&mut self) -> bool {
        if self.boundary_at.is_some() {
            return self.expired;
        }
        let now = fronting_now();
        if now > self.deadline {
            self.boundary_at = Some(now);
            self.expire(now);
        }
        self.expired
    }

    fn expire(&mut self, at: Instant) {
        self.expired = true;
        EXPIRED_WRITES.fetch_add(1, Ordering::Relaxed);
        if self.expiry_during_os(at) {
            EXPIRED_OS_DELAY.fetch_add(1, Ordering::Relaxed);
        } else {
            EXPIRED_INTERNAL.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn os_read(&mut self, started: Instant, finished: Instant) {
        if self.boundary_at.is_none() {
            self.os_reads += finished.saturating_duration_since(started);
            self.deadline_during_os_read |= started <= self.deadline && finished > self.deadline;
        }
    }

    fn expiry_during_os(&self, at: Instant) -> bool {
        // Our own work is what ran since the owner's stalled call returned,
        // or since the decision began, less its native reads.
        let running_since = self
            .native_overrun
            .map_or(self.started, |(_, until)| until.min(self.started));
        let own_work = at
            .saturating_duration_since(running_since)
            .saturating_sub(self.os_reads);
        // Attribute the expiry to a native call only if one was still running
        // at the deadline and our own work stayed inside its allowance.
        // Preemption elsewhere is indistinguishable from internal waiting; do
        // not count that as a native stall.
        self.deadline_during_os_read
            && own_work
                <= Duration::from_millis(
                    crate::computer_capability::budgets::RESTORE_PREPARATION_SLACK_MS,
                )
    }

    fn sample_ms(&self) -> Option<u64> {
        if !self.reached_write {
            return None;
        }
        Some(ceil_ms(
            self.boundary_at?.saturating_duration_since(self.started),
        ))
    }

    /// Keep this decision's preparation, when it reached a native write.
    pub(super) fn record_sample(&self) {
        if self.reached_write || self.expired {
            SAMPLES_BY_STAGE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record(self);
            #[cfg(any(test, desktop_fixtures))]
            if self.reached_write {
                RECORDED_ON_THIS_THREAD.with(|count| count.set(count.get() + 1));
            }
        }
    }
}

fn ceil_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos().div_ceil(1_000_000)).unwrap_or(u64::MAX)
}

struct ReserveSamples {
    preparation: VecDeque<u64>,
    thread_setup: VecDeque<u64>,
    late_entry: VecDeque<u64>,
}

impl ReserveSamples {
    const fn new() -> Self {
        Self {
            preparation: VecDeque::new(),
            thread_setup: VecDeque::new(),
            late_entry: VecDeque::new(),
        }
    }

    fn record(&mut self, decision: &WriteDeadline) {
        // A miss before the write can measure time lost before preparation,
        // but not how long preparation to the write would have taken.
        if let Some(ms) = decision.sample_ms() {
            record_in(&mut self.preparation, ms);
        }
        record_in(&mut self.thread_setup, ceil_ms(decision.thread_setup));
        // An early decision measures no wind-down in the reserve; it must
        // not age out an actual measurement of that interval.
        if let Some(late_entry) = decision.late_entry {
            record_in(&mut self.late_entry, ceil_ms(late_entry));
        }
    }

    fn reserve_ms(&self) -> u64 {
        slowest(&self.preparation)
            .saturating_add(slowest(&self.thread_setup))
            .saturating_add(slowest(&self.late_entry))
            .saturating_add(crate::computer_capability::budgets::RESTORE_PREPARATION_SLACK_MS)
            .clamp(
                crate::computer_capability::budgets::RESTORE_PREPARATION_RESERVE_MS,
                crate::computer_capability::budgets::RESTORE_PREPARATION_RESERVE_MAX_MS,
            )
    }
}

fn record_in(samples: &mut VecDeque<u64>, milliseconds: u64) {
    if samples.len() == SAMPLES {
        samples.pop_front();
    }
    samples.push_back(milliseconds);
}

#[cfg(any(test, desktop_fixtures))]
thread_local! {
    static RECORDED_ON_THIS_THREAD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many preparations this thread recorded, so a test can tell its own
/// sample from those of tests running beside it.
#[cfg(any(test, desktop_fixtures))]
pub fn samples_recorded_on_this_thread() -> usize {
    RECORDED_ON_THIS_THREAD.with(std::cell::Cell::get)
}

/// How far before the deadline the restore reserve starts, in milliseconds.
pub(crate) fn reserve_ms() -> u64 {
    SAMPLES_BY_STAGE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .reserve_ms()
}

fn slowest(samples: &VecDeque<u64>) -> u64 {
    samples.iter().copied().max().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cerebellum_computer::fronting_clock::{advance, FakeClock};

    #[test]
    fn the_reserve_tail_counts_thread_setup_and_only_the_late_part_of_owner_work() {
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        for (entered, started, late) in [(1, 4, None), (6, 9, None), (9, 12, Some(2))] {
            let guard = WriteDeadline::new(at(30), Some(at(7)), at(started), None)
                .with_tail_from(at(entered));
            assert_eq!(guard.thread_setup, Duration::from_millis(3));
            assert_eq!(guard.late_entry, late.map(Duration::from_millis));
        }
    }

    #[test]
    fn a_native_overrun_does_not_train_the_reserve_on_the_stall() {
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        for (native_started, late_entry) in [(40, 5), (60, 15)] {
            let guard = WriteDeadline::new(
                at(100),
                Some(at(50)),
                at(193),
                Some((at(native_started), at(185))),
            )
            .with_tail_from(at(190));
            assert_eq!(guard.thread_setup, Duration::from_millis(3));
            assert_eq!(guard.late_entry, Some(Duration::from_millis(late_entry)));
        }
    }

    #[test]
    fn early_decisions_age_out_thread_setup_but_not_late_entry() {
        let base = Instant::now();
        let at = |ms| base + Duration::from_millis(ms);
        let mut samples = ReserveSamples::new();
        let late =
            WriteDeadline::new(at(200), Some(at(100)), at(180), None).with_tail_from(at(170));
        let early = WriteDeadline::new(at(200), Some(at(100)), at(41), None).with_tail_from(at(40));
        samples.record(&late);
        for _ in 0..SAMPLES {
            samples.record(&early);
        }
        assert_eq!(slowest(&samples.thread_setup), 1);
        assert_eq!(slowest(&samples.late_entry), 70);
        assert_eq!(
            samples.reserve_ms(),
            71 + crate::computer_capability::budgets::RESTORE_PREPARATION_SLACK_MS
        );
    }

    #[test]
    fn a_sample_covers_the_preparation_but_not_the_wait_before_it() {
        let clock = FakeClock::frozen();
        clock.run(|| {
            let entered = clock.now();
            let deadline = entered + Duration::from_secs(60);
            let mut guard = WriteDeadline::new(deadline, Some(deadline), entered, None);
            // Waiting for an unconfirmed activation is not the restore's
            // cost. Its own reads and setup are.
            assert!(advance(Duration::from_millis(30)));
            guard.preparation_started();
            assert!(advance(Duration::from_millis(15)));
            assert!(guard.permit(), "inside the deadline");
            assert_eq!(guard.sample_ms(), Some(15), "only preparation counts");
        });
    }

    #[test]
    fn a_miss_found_before_the_write_counts_once_and_supplies_no_sample() {
        let clock = FakeClock::frozen();
        clock.run(|| {
            let started = clock.now();
            let mut guard = WriteDeadline::new(started, Some(started), started, None);
            assert!(advance(Duration::from_millis(2)));
            let before = expired_writes();
            assert!(guard.missed(), "the deadline is behind the clock");
            assert!(guard.missed(), "and stays missed");
            assert!(!guard.permit(), "no write follows a miss");
            assert!(expired_writes() > before);
            assert_eq!(guard.sample_ms(), None, "no write was reached");
        });
    }

    #[test]
    fn expiry_attribution_requires_os_evidence_within_the_internal_allowance() {
        let started = Instant::now();
        let plus = |ms| started + Duration::from_millis(ms);
        let mut guard = WriteDeadline::new(plus(50), Some(plus(30)), plus(1), None);
        assert!(
            !guard.expiry_during_os(plus(55)),
            "internal work alone is not an OS stall"
        );
        guard.os_read(plus(5), plus(53));
        assert!(
            guard.expiry_during_os(plus(55)),
            "known OS read straddled the deadline"
        );
        assert!(
            !guard.expiry_during_os(plus(75)),
            "unaccounted time exceeded our allowance"
        );
        // The owner's own native call, before the decision, ran past the
        // deadline: the owner reached its restore only once it returned.
        let stalled = WriteDeadline::new(
            plus(50),
            Some(plus(30)),
            plus(55),
            Some((plus(40), plus(54))),
        );
        assert!(
            stalled.expiry_during_os(plus(56)),
            "a native call before the decision was still running at the deadline"
        );
        assert!(
            !stalled.expiry_during_os(plus(80)),
            "our own work after that call returned outran the allowance"
        );
    }

    #[test]
    fn the_reserve_stays_within_its_floor_and_cap() {
        let floor = crate::computer_capability::budgets::RESTORE_PREPARATION_RESERVE_MS;
        let cap = crate::computer_capability::budgets::RESTORE_PREPARATION_RESERVE_MAX_MS;
        assert!(reserve_ms() >= floor && reserve_ms() <= cap);
        assert_eq!(
            [0, floor - 1, floor, floor + 1, cap, cap + 1, u64::MAX]
                .map(|slowest| slowest.clamp(floor, cap)),
            [floor, floor, floor, floor + 1, cap, cap, cap]
        );
    }
}
