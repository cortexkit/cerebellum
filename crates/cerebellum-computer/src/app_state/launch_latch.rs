use std::sync::atomic::{AtomicU8, Ordering};

use super::source::WindowsResumeFailure;

const STOPPED: u8 = 1;
const LAUNCHING: u8 = 2;
const LAUNCHED: u8 = 4;
const FRONT_ADMITTED: u8 = 8;
const CREATION_COMMITTED: u8 = 16;
const LAUNCH_ADMITTED: u8 = LAUNCHING | LAUNCHED;

/// A stop closes admission to daemon creation, native resume and the separate
/// foreground write. A create request alone is not evidence that the app ran.
#[derive(Debug, Default)]
pub struct LaunchLatch(AtomicU8);

/// A native resume result is evidence only for the latch that admitted it.
/// Borrowing that latch also keeps its address from being reused.
pub struct ResumeCompletion<'a> {
    latch: &'a LaunchLatch,
    result: Result<(), WindowsResumeFailure>,
}

impl ResumeCompletion<'_> {
    pub fn for_latch(self, latch: &LaunchLatch) -> Option<Result<(), WindowsResumeFailure>> {
        std::ptr::eq(self.latch, latch).then_some(self.result)
    }
}

impl LaunchLatch {
    /// The grant locks cover the race with a stop, but must be released before
    /// the native call. Only this path can return a completed resume.
    pub fn resume<G, Leave>(
        &self,
        admit: impl FnOnce() -> Option<(G, Leave)>,
        native: impl FnOnce(Leave) -> Result<(), WindowsResumeFailure>,
    ) -> Option<ResumeCompletion<'_>> {
        let (held, leave) = admit()?;
        if !self.start() {
            return None;
        }
        drop(held);
        let result = native(leave);
        self.complete();
        Some(ResumeCompletion {
            latch: self,
            result,
        })
    }

    pub fn start(&self) -> bool {
        self.0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                (state & !CREATION_COMMITTED == 0).then_some(state | LAUNCHING)
            })
            .is_ok()
    }

    /// Commits the daemon create handoff, without admitting native resume.
    pub fn commit_creation(&self) -> bool {
        self.0
            .compare_exchange(0, CREATION_COMMITTED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn creation_committed(&self) -> bool {
        self.0.load(Ordering::Acquire) & CREATION_COMMITTED != 0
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
    fn only_a_completed_resume_of_this_latch_supplies_its_result() {
        let stopped = LaunchLatch::default();
        stopped.stop();
        assert!(stopped
            .resume(|| Some(((), ())), |()| panic!("stop won"))
            .is_none());

        let latch = LaunchLatch::default();
        let held = std::sync::Mutex::new(());
        let receipt = latch
            .resume(
                || Some((held.lock().unwrap(), ())),
                |()| {
                    assert!(latch.started());
                    assert!(held.try_lock().is_ok());
                    Err(WindowsResumeFailure::NotResumed)
                },
            )
            .unwrap();
        assert_eq!(latch.0.load(Ordering::Acquire), LAUNCHED);
        assert_eq!(
            receipt.for_latch(&latch),
            Some(Err(WindowsResumeFailure::NotResumed))
        );
        assert!(latch
            .resume(|| Some(((), ())), |()| panic!("twice"))
            .is_none());
    }

    #[test]
    fn daemon_creation_orders_against_stop_without_admitting_resume() {
        let stopped = LaunchLatch::default();
        assert!(!stopped.stop());
        assert!(!stopped.commit_creation());
        assert!(!stopped.creation_committed());

        let committed = LaunchLatch::default();
        assert!(committed.commit_creation());
        assert!(!committed.commit_creation());
        assert!(committed.creation_committed());
        assert!(!committed.started());
        assert!(!committed.may_have_acted());
        assert!(!committed.stop());
        assert!(!committed.start());

        let resumed = LaunchLatch::default();
        assert!(resumed.commit_creation());
        assert!(resumed.start());
        resumed.complete();
        assert!(resumed.creation_committed());
        assert!(!resumed.start());
        assert!(resumed.stop());
    }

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
