//! Monotonic clock abstraction.
//!
//! Health derives ages as `now - instant` from a single monotonic clock
//! sample. Production uses [`AwakeClock`] for that and [`SystemClock`] (a thin
//! wrapper over [`std::time::Instant::now`]) for everything else; tests use
//! `FakeClock` for deterministic, driven advancement. All implement
//! [`MonotonicClock`].
//!
//! A [`MonoInstant`] is nanoseconds since the clock's own epoch. The system
//! clock's epoch is its construction; the fake clock starts at zero.
//! Two instants from the *same clock* subtract to a non-negative
//! duration under monotonic ordering; instants from different clocks are not
//! comparable (the dispatch state and health lane always share one clock).
//! Ages saturate at zero if a fake or platform clock violates monotonic
//! ordering (see [`MonotonicClock::age_since`]); a backwards clock never
//! produces a negative (degraded) age.

use std::time::{Duration, Instant};

/// A monotonic instant: nanoseconds since the clock's own epoch. Comparable
/// only to other instants from the same clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MonoInstant(Duration);

impl MonoInstant {
    /// Construct an instant from a duration since the clock's epoch.
    pub fn from_duration(d: Duration) -> Self {
        Self(d)
    }

    /// The raw nanoseconds since the clock's epoch.
    pub fn as_nanos(&self) -> u64 {
        // A saturated deadline must not wrap back to the start of the clock.
        u64::try_from(self.0.as_nanos()).unwrap_or(u64::MAX)
    }

    /// Reconstruct a [`MonoInstant`] from nanoseconds since the clock epoch.
    pub fn from_nanos(nanos: u64) -> Self {
        Self::from_duration(Duration::from_nanos(nanos))
    }

    /// The instant `after` later than this one, on the same clock.
    ///
    /// Saturating, so a deadline far enough ahead to overflow becomes the
    /// furthest representable instant rather than wrapping to the past. Wrapping
    /// would turn a long grant into one that had already expired, which reads as
    /// a revocation nobody performed.
    pub fn saturating_add(&self, after: Duration) -> Self {
        Self(self.0.saturating_add(after))
    }
}

/// A monotonic clock that can be sampled for the current instant and can
/// compute an age (duration since a previously sampled instant).
pub trait MonotonicClock {
    /// Sample the clock's current instant.
    fn now(&self) -> MonoInstant;

    /// Sample a clock that keeps running across system suspend. Its epoch may
    /// differ from [`Self::now`]; use the same reading to set and check a deadline.
    /// A fake clock with no distinct suspend state can reuse its normal reading.
    fn suspend_inclusive_now(&self) -> MonoInstant {
        self.now()
    }

    /// Compute `now - instant`, saturating at zero if the clock has not
    /// advanced past `instant` (e.g. a fake clock driven backwards, or a
    /// platform monotonicity violation). A non-advancing or backwards clock
    /// never produces a degraded age.
    fn age_since(&self, instant: MonoInstant) -> Duration {
        let now = self.now();
        now.0.saturating_sub(instant.0)
    }
}

/// The platform monotonic clock. Its epoch is the moment [`SystemClock::new`]
/// is first called (lazily, per clock instance); instants are durations since
/// that epoch.
#[derive(Debug, Clone)]
pub struct SystemClock {
    epoch: Instant,
    #[cfg(feature = "test-support")]
    paused: std::sync::Arc<std::sync::OnceLock<PausedClock>>,
}

#[cfg(feature = "test-support")]
#[derive(Debug)]
struct PausedClock {
    awake: MonoInstant,
    including_suspend: MonoInstant,
    advanced_ns: std::sync::atomic::AtomicU64,
}

#[cfg(feature = "test-support")]
impl PausedClock {
    fn advance_from(&self, instant: MonoInstant) -> MonoInstant {
        instant.saturating_add(Duration::from_nanos(
            self.advanced_ns.load(std::sync::atomic::Ordering::Relaxed),
        ))
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemClock {
    /// Create a system clock. The epoch is captured now.
    pub fn new() -> Self {
        Self {
            epoch: Instant::now(),
            #[cfg(feature = "test-support")]
            paused: Default::default(),
        }
    }

    /// Freeze this clock and its clones so a test can drive lease boundaries.
    #[cfg(feature = "test-support")]
    pub fn pause_for_test(&self) {
        assert!(self
            .paused
            .set(PausedClock {
                awake: self.now(),
                including_suspend: self.suspend_inclusive_now(),
                advanced_ns: Default::default(),
            })
            .is_ok());
    }

    /// Advance a paused clock without a wall-clock wait.
    #[cfg(feature = "test-support")]
    pub fn advance_for_test(&self, delta: Duration) {
        self.paused
            .get()
            .expect("clock is not paused")
            .advanced_ns
            .fetch_add(
                MonoInstant::from_duration(delta).as_nanos(),
                std::sync::atomic::Ordering::Relaxed,
            );
    }
}

impl MonotonicClock for SystemClock {
    fn now(&self) -> MonoInstant {
        #[cfg(feature = "test-support")]
        if let Some(paused) = self.paused.get() {
            return paused.advance_from(paused.awake);
        }
        MonoInstant(self.epoch.elapsed())
    }

    fn suspend_inclusive_now(&self) -> MonoInstant {
        #[cfg(feature = "test-support")]
        if let Some(paused) = self.paused.get() {
            return paused.advance_from(paused.including_suspend);
        }
        MonoInstant::from_duration(subc_uptime::suspend_inclusive_now())
    }
}

/// Counts only the time in which the computer was awake, on every system.
///
/// [`SystemClock::now`] does that on macOS and Linux. On Windows the clock behind
/// [`Instant`] goes on while the computer sleeps, so after a night an action that
/// was running before would look hours old.
///
/// Only the ages in health use this clock. A lease must not: it says how long a
/// person's permission lasts, and a sleep would lengthen it on Windows, where the
/// clock of a lease goes on during a sleep.
#[derive(Debug, Clone)]
pub struct AwakeClock {
    #[cfg(not(windows))]
    epoch: Instant,
    #[cfg(windows)]
    epoch: Duration,
}

impl Default for AwakeClock {
    fn default() -> Self {
        Self::new()
    }
}

impl AwakeClock {
    pub fn new() -> Self {
        Self {
            #[cfg(not(windows))]
            epoch: Instant::now(),
            #[cfg(windows)]
            epoch: cerebellum_windows::unbiased_interrupt_time(),
        }
    }
}

impl MonotonicClock for AwakeClock {
    fn now(&self) -> MonoInstant {
        #[cfg(not(windows))]
        let awake = self.epoch.elapsed();
        #[cfg(windows)]
        let awake = cerebellum_windows::unbiased_interrupt_time().saturating_sub(self.epoch);
        MonoInstant(awake)
    }

    fn suspend_inclusive_now(&self) -> MonoInstant {
        MonoInstant::from_duration(subc_uptime::suspend_inclusive_now())
    }
}

/// How long the computer has slept since this program first asked. Two clocks are
/// compared, so two readings can differ by some milliseconds without a sleep.
pub fn slept() -> Duration {
    static START: std::sync::OnceLock<(AwakeClock, Duration)> = std::sync::OnceLock::new();
    let (awake, start) =
        START.get_or_init(|| (AwakeClock::new(), subc_uptime::suspend_inclusive_now()));
    subc_uptime::suspend_inclusive_now()
        .saturating_sub(*start)
        .saturating_sub(awake.now().0)
}

/// A deterministic fake monotonic clock for tests. The clock starts at an
/// arbitrary epoch (zero) and advances only when [`FakeClock::advance`] is
/// called, so tests drive health boundaries exactly without sleeping.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone, Default)]
pub struct FakeClock {
    offset: Duration,
}

#[cfg(any(test, feature = "test-support"))]
impl FakeClock {
    /// Create a fake clock at epoch zero.
    pub fn new() -> Self {
        Self::default()
    }

    /// Advance the fake clock by `delta`. The clock is monotonic by
    /// construction; pass a positive [`Duration`].
    pub fn advance(&mut self, delta: Duration) {
        self.offset += delta;
    }

    /// The current fake instant.
    pub fn instant(&self) -> MonoInstant {
        MonoInstant(self.offset)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl MonotonicClock for FakeClock {
    fn now(&self) -> MonoInstant {
        self.instant()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn nanoseconds_clamp_instead_of_wrapping_to_the_clock_epoch() {
        let last = MonoInstant::from_nanos(u64::MAX);
        assert_eq!(last.as_nanos(), u64::MAX);
        let later = last.saturating_add(Duration::from_nanos(1));
        assert!(later > last);
        assert_eq!(later.as_nanos(), u64::MAX);
        assert_eq!(MonoInstant::from_nanos(1).as_nanos(), 1);
    }

    #[test]
    fn the_awake_clock_advances_with_the_time_that_passes() {
        let clock = AwakeClock::new();
        let start = clock.now();
        std::thread::sleep(Duration::from_millis(60));
        let age = clock.age_since(start);
        // Windows reads this clock in steps of up to 16 ms.
        assert!(age >= Duration::from_millis(40), "{age:?}");
        // Nobody sends the computer to sleep during this test.
        assert!(slept() < Duration::from_secs(1), "{:?}", slept());
    }

    /// Two clocks never agree about one lease, so a module must keep ONE.
    ///
    /// `SystemClock`'s epoch is fixed per instance, so instants from two of them
    /// are not comparable even though the type system says they are: a lease
    /// stamped by one reads as long expired to the other. That was the mechanism
    /// behind a live defect where `computer.open_target` answered `already_held`
    /// with ten minutes remaining while every computer action refused
    /// `no_lease` -- a remedy loop, because the refusal's remedy was the call
    /// that had just succeeded. It stayed invisible while the module's uptime was
    /// under the grant window and was total past it, which is why every live
    /// probe had passed: each ran minutes after a restart.
    #[test]
    fn two_system_clocks_disagree_about_the_same_moment() {
        let first = SystemClock::new();
        std::thread::sleep(Duration::from_millis(20));
        let second = SystemClock::new();

        let from_first = first.now();
        let from_second = second.now();
        assert!(
            from_second < from_first,
            "the later clock must read a smaller instant for the same moment: \
             {from_second:?} against {from_first:?}"
        );
        // The gap is the size of the error: a lease minted on `second` and
        // checked against `first` loses exactly this much of its life, and a
        // module up longer than the grant loses all of it.
        let gap = Duration::from_nanos(from_first.as_nanos() - from_second.as_nanos());
        assert!(
            gap >= Duration::from_millis(15),
            "the epochs must differ by roughly the delay between them, not {gap:?}"
        );
    }
}
