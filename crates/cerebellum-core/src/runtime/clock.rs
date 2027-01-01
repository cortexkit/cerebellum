//! Wall-clock readings and time spent parked for consent.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

tokio::task_local! {
    static PARKED: Arc<Mutex<Duration>>;
}

pub fn scope_park_clock<T>(
    parked: Arc<Mutex<Duration>>,
    future: impl std::future::Future<Output = T>,
) -> impl std::future::Future<Output = T> {
    PARKED.scope(parked, future)
}

/// Adds the time a call spends waiting on a person to its work deadline.
/// Taken on the async side where a consent wait begins; dropped when it ends.
pub struct ParkClock {
    parked: Arc<Mutex<Duration>>,
    since: Instant,
}

impl Drop for ParkClock {
    fn drop(&mut self) {
        *self.parked.lock().unwrap() += self.since.elapsed();
    }
}

/// Start counting a consent wait against the current call, if it has a work
/// context.
pub fn park_clock() -> Option<ParkClock> {
    PARKED
        .try_with(|parked| ParkClock {
            parked: Arc::clone(parked),
            since: Instant::now(),
        })
        .ok()
}

/// The wall clock the handle fixtures read, so their clock matches the one
/// minting used.
#[cfg(any(test, feature = "test-support"))]
pub fn wall_clock_ms_for_test() -> u64 {
    wall_clock_ms()
}

pub fn wall_clock_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or_default()
}

pub mod nonzero {
    //! Wall-clock readings that reserve zero for missing observations.

    /// Wall-clock Unix milliseconds, never 0 so that 0 can mean "never".
    pub fn wall_clock_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| {
                u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
            })
            .max(1)
    }
}
