use std::sync::atomic::{AtomicU8, Ordering};

const ARMED: u8 = 0;
const STOPPED: u8 = 1;
const LAUNCHING: u8 = 2;
const LAUNCHED: u8 = 4;
const FRONT_ADMITTED: u8 = 8;
const LAUNCH_ADMITTED: u8 = LAUNCHING | LAUNCHED;

/// A stop closes admission to both the launch and the separate foreground
/// write. The launch's admission stays recorded, even if stop prevents the
/// later foreground write.
#[derive(Debug, Default)]
pub struct LaunchLatch(AtomicU8);

impl LaunchLatch {
    pub fn start(&self) -> bool {
        self.0
            .compare_exchange(ARMED, LAUNCHING, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// True if a native launch or a foreground write was already admitted.
    pub fn stop(&self) -> bool {
        self.0.fetch_or(STOPPED, Ordering::AcqRel) & (LAUNCH_ADMITTED | FRONT_ADMITTED) != 0
    }

    /// The launch itself was stopped before it could be admitted.
    pub fn stopped(&self) -> bool {
        self.0.load(Ordering::Acquire) & (STOPPED | LAUNCH_ADMITTED) == STOPPED
    }

    pub fn started(&self) -> bool {
        self.0.load(Ordering::Acquire) & LAUNCH_ADMITTED != 0
    }

    pub fn admit_foreground(&self) -> bool {
        self.0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                (state & (STOPPED | FRONT_ADMITTED) == 0).then_some(state | FRONT_ADMITTED)
            })
            .is_ok()
    }

    pub fn may_have_acted(&self) -> bool {
        self.0.load(Ordering::Acquire) & (LAUNCH_ADMITTED | FRONT_ADMITTED) != 0
    }

    pub fn complete(&self) {
        let _ = self
            .0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                (state & LAUNCHING != 0).then_some((state & !LAUNCHING) | LAUNCHED)
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopping_closes_foreground_admission_with_or_without_a_launch() {
        for started in [false, true] {
            let latch = LaunchLatch::default();
            if started {
                assert!(latch.start());
                latch.complete();
            }
            assert_eq!(latch.stop(), started);
            assert!(!latch.admit_foreground());
            assert_eq!(latch.may_have_acted(), started);
        }
    }
}
