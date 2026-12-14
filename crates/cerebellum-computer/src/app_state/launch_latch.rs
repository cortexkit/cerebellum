use std::sync::atomic::{AtomicU8, Ordering};

const ARMED: u8 = 0;
const STOPPED: u8 = 1;
const LAUNCHING: u8 = 2;
const LAUNCHED: u8 = 3;

/// A stop and the native launch compete for the same armed state. The winner
/// does not hold a lock across the native request or any readiness checks.
#[derive(Debug, Default)]
pub struct LaunchLatch(AtomicU8);

impl LaunchLatch {
    pub fn start(&self) -> bool {
        self.0
            .compare_exchange(ARMED, LAUNCHING, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// True if the native launch has already been admitted and may happen.
    pub fn stop(&self) -> bool {
        matches!(
            self.0
                .compare_exchange(ARMED, STOPPED, Ordering::AcqRel, Ordering::Acquire),
            Err(LAUNCHING | LAUNCHED)
        )
    }

    pub fn stopped(&self) -> bool {
        self.0.load(Ordering::Acquire) == STOPPED
    }

    pub fn started(&self) -> bool {
        matches!(self.0.load(Ordering::Acquire), LAUNCHING | LAUNCHED)
    }

    pub fn complete(&self) {
        let _ = self
            .0
            .compare_exchange(LAUNCHING, LAUNCHED, Ordering::AcqRel, Ordering::Acquire);
    }
}
