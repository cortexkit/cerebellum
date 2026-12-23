//! How long the parts of noticing the person may take.
//!
//! The person's key or mouse move has to stop us within
//! [`FRONT_SEIZE_LATENCY_MS`], which every action also records in the journal.
//! Two things can use that time up one after the other: the hook callback that
//! hears the event, and the wait after which the acting thread looks again.

use crate::dispatch::FRONT_SEIZE_LATENCY_MS;
use std::time::Duration;

/// How long our own events may take to show at the hooks. It is the longest
/// wait without a look at the person while our input is on its way.
pub(super) const ECHO_MS: u64 = 30;

/// The time a hook callback may take before the watch counts as lost. A callback
/// only sets a few flags, so what takes longer is a machine that stopped the
/// thread in the middle. Windows itself gives up on a hook only after about
/// 300 ms.
pub(super) const CALLBACK_LIMIT: Duration =
    Duration::from_millis(FRONT_SEIZE_LATENCY_MS as u64 - ECHO_MS);

const _: () = assert!(
    !CALLBACK_LIMIT.is_zero()
        && CALLBACK_LIMIT.as_millis() as u64 + ECHO_MS <= FRONT_SEIZE_LATENCY_MS as u64
);

/// The callbacks of one observer. The desk check reports the slow ones.
#[derive(Debug, Default)]
pub(super) struct CallbackPace {
    #[cfg(any(test, all(feature = "desk-probe", debug_assertions)))]
    longest_us: std::sync::atomic::AtomicU64,
    #[cfg(any(test, all(feature = "desk-probe", debug_assertions)))]
    slow: std::sync::atomic::AtomicU64,
}

impl CallbackPace {
    /// Note one callback. Returns whether it stayed within the limit.
    pub(super) fn note(&self, took: Duration) -> bool {
        #[cfg(any(test, all(feature = "desk-probe", debug_assertions)))]
        {
            use std::sync::atomic::Ordering::Relaxed;
            self.longest_us.fetch_max(took.as_micros() as u64, Relaxed);
            if took > Duration::from_millis(2) {
                self.slow.fetch_add(1, Relaxed);
            }
        }
        took <= CALLBACK_LIMIT
    }

    /// The longest callback, and how many took over 2 ms.
    #[cfg(any(test, all(feature = "desk-probe", debug_assertions)))]
    pub(super) fn slowest(&self) -> (Duration, u64) {
        use std::sync::atomic::Ordering::Relaxed;
        (
            Duration::from_micros(self.longest_us.load(Relaxed)),
            self.slow.load(Relaxed),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_callback_that_a_busy_machine_stopped_for_a_moment_is_not_a_lost_watch() {
        let pace = CallbackPace::default();
        let ms = Duration::from_millis;
        assert!(pace.note(Duration::from_micros(40)));
        assert!(pace.note(ms(3)));
        assert!(pace.note(CALLBACK_LIMIT));
        assert!(!pace.note(CALLBACK_LIMIT + ms(1)));
        assert_eq!(pace.slowest(), (CALLBACK_LIMIT + ms(1), 3));
    }
}
