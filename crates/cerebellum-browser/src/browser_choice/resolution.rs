//! Shared worker boundary for Automatic launch and read-only detection.

use super::BrowserProduct;
use std::thread;
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, SemaphorePermit};

// Leave room for another attempt even when one platform reader is stalled.
const MAX_ACTIVE_READERS: usize = 2;

/// How often a blocked caller checks whether it was cancelled.
#[cfg(any(
    test,
    target_os = "linux",
    target_os = "macos",
    all(windows, windows_agent_browser_reviewed)
))]
const CANCELLATION_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Clone, Copy)]
pub(crate) struct ResolutionBudget {
    deadline: Instant,
}

impl ResolutionBudget {
    pub(crate) fn until(deadline: Instant) -> Self {
        Self { deadline }
    }

    /// Use the same `now` to compute a bounded helper's absolute deadline.
    pub(crate) fn remaining_at(self, now: Instant, limit: Duration) -> Option<Duration> {
        let remaining = self.deadline.checked_duration_since(now)?.min(limit);
        (!remaining.is_zero()).then_some(remaining)
    }

    fn expired(self) -> bool {
        self.remaining_at(Instant::now(), Duration::MAX).is_none()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResolutionFailure {
    /// Every supported source for the selected product confirmed absence.
    #[cfg_attr(
        not(any(
            test,
            target_os = "linux",
            target_os = "macos",
            all(windows, windows_agent_browser_reviewed)
        )),
        expect(dead_code, reason = "settings cutover")
    )]
    NotInstalled,
    Unverified,
    Expired,
}

pub(crate) struct ResolutionWorkers(Semaphore);

#[cfg(test)]
pub(crate) static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

impl ResolutionWorkers {
    pub(super) const fn new() -> Self {
        Self(Semaphore::const_new(MAX_ACTIVE_READERS))
    }

    pub(crate) fn shared() -> &'static Self {
        static WORKERS: ResolutionWorkers = ResolutionWorkers::new();
        &WORKERS
    }

    #[cfg(test)]
    pub(crate) async fn wait_until_idle(&self) {
        let _all = self
            .0
            .acquire_many(MAX_ACTIVE_READERS as u32)
            .await
            .unwrap();
    }

    /// Wait for a place, first come, first served. The caller limits the wait.
    pub(crate) async fn place(&'static self) -> ReadingPlace {
        ReadingPlace(self.0.acquire().await.expect("the places are never closed"))
    }

    /// [`Self::place`] for a caller that blocks its thread. `None` means that
    /// no place became free before the budget ran out. An error from `go_on`
    /// ends the wait early.
    #[cfg(any(
        test,
        target_os = "linux",
        target_os = "macos",
        all(windows, windows_agent_browser_reviewed)
    ))]
    pub(crate) fn place_blocking<E>(
        &'static self,
        budget: ResolutionBudget,
        go_on: impl Fn() -> Result<(), E>,
    ) -> Result<Option<ReadingPlace>, E> {
        use std::{
            future::Future,
            pin::pin,
            sync::Arc,
            task::{Context, Poll, Waker},
        };

        let waker = Waker::from(Arc::new(WakeThread(thread::current())));
        // This loop polls without returning to the runtime, so the runtime's
        // limit on polls must not hold the place back.
        let mut place = pin!(tokio::task::unconstrained(self.place()));
        loop {
            go_on()?;
            if let Poll::Ready(place) = place.as_mut().poll(&mut Context::from_waker(&waker)) {
                return Ok(Some(place));
            }
            let Some(pause) = budget.remaining_at(Instant::now(), CANCELLATION_INTERVAL) else {
                return Ok(None);
            };
            thread::park_timeout(pause);
        }
    }
}

#[cfg(any(
    test,
    target_os = "linux",
    target_os = "macos",
    all(windows, windows_agent_browser_reviewed)
))]
struct WakeThread(thread::Thread);

#[cfg(any(
    test,
    target_os = "linux",
    target_os = "macos",
    all(windows, windows_agent_browser_reviewed)
))]
impl std::task::Wake for WakeThread {
    fn wake(self: std::sync::Arc<Self>) {
        self.0.unpark();
    }
}

/// A place for one read. The read keeps it until it is over, even when its
/// caller has stopped waiting.
pub(crate) struct ReadingPlace(SemaphorePermit<'static>);

impl ReadingPlace {
    /// Start one read of the selected product.
    /// `resolve` owns its reader state and may return a held executable. The
    /// reply only delivers that result to the waiting caller; it does not act
    /// on the result. A caller that stops waiting drops its receiver.
    pub(crate) fn start<T: Send + 'static>(
        self,
        product: BrowserProduct,
        budget: ResolutionBudget,
        resolve: impl FnOnce(BrowserProduct, ResolutionBudget) -> Result<T, ResolutionFailure>
            + Send
            + 'static,
        reply: impl FnOnce(Result<T, ResolutionFailure>) + Send + 'static,
    ) -> Result<(), ResolutionFailure> {
        self.start_read(budget, move |budget| resolve(product, budget), reply)
    }

    pub(crate) fn start_read<T: Send + 'static>(
        self,
        budget: ResolutionBudget,
        read: impl FnOnce(ResolutionBudget) -> Result<T, ResolutionFailure> + Send + 'static,
        reply: impl FnOnce(Result<T, ResolutionFailure>) + Send + 'static,
    ) -> Result<(), ResolutionFailure> {
        if budget.expired() {
            return Err(ResolutionFailure::Expired);
        }
        let Self(permit) = self;
        // A detached reader can outlive its caller and the runtime. Keep the
        // permit until the platform read finishes.
        thread::Builder::new()
            .name("browser-resolution".into())
            .spawn(cerebellum_core::thread_entry::protect(move || {
                if budget.expired() {
                    drop(permit);
                    reply(Err(ResolutionFailure::Expired));
                    return;
                }
                let outcome = read(budget);
                if budget.expired() {
                    drop(outcome);
                    drop(permit);
                    reply(Err(ResolutionFailure::Expired));
                } else {
                    // A successful verifier can be followed by another read
                    // as soon as the caller receives its result.
                    drop(permit);
                    reply(outcome);
                }
            }))
            .map(drop)
            .map_err(|_| ResolutionFailure::Unverified)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[tokio::test]
    async fn running_code_read_keeps_permit_after_waiter_timeout() {
        static WORKERS: ResolutionWorkers = ResolutionWorkers::new();
        let bound = Duration::from_secs(5);
        let budget = ResolutionBudget::until(Instant::now() + bound * 4);
        let place = |limit| {
            WORKERS
                .place_blocking(ResolutionBudget::until(Instant::now() + limit), || {
                    Ok::<_, std::convert::Infallible>(())
                })
                .unwrap()
        };
        let start_blocked_read = || {
            let (entered, running) = mpsc::channel();
            let (unblock, gate) = mpsc::channel();
            let (reply, result) = mpsc::channel();
            place(bound)
                .unwrap()
                .start_read(
                    budget,
                    move |_| {
                        entered.send(()).unwrap();
                        gate.recv().map_err(|_| ResolutionFailure::Unverified)
                    },
                    move |reading| {
                        let _ = reply.send(reading);
                    },
                )
                .unwrap();
            running.recv_timeout(bound).unwrap();
            (unblock, result)
        };

        let (unblock_first, first) = start_blocked_read();
        let (unblock_second, second) = start_blocked_read();
        // The waiter can time out independently of either read. Dropping its
        // receiver must not admit another platform call while both are running.
        assert_eq!(
            first.recv_timeout(Duration::ZERO),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        drop(first);
        let limit = Duration::from_millis(100);
        let started = Instant::now();
        assert!(place(limit).is_none(), "a third read ran beside two others");
        assert!(started.elapsed() >= limit, "the caller gave up too early");

        // The next caller gets the place as soon as one read is over.
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| place(bound).is_some());
            unblock_first.send(()).unwrap();
            assert!(waiting.join().unwrap());
        });
        unblock_second.send(()).unwrap();
        assert_eq!(second.recv_timeout(bound).unwrap(), Ok(()));
        tokio::time::timeout(bound, WORKERS.wait_until_idle())
            .await
            .unwrap();
    }

    #[test]
    fn helper_limits_never_exceed_the_positive_remainder() {
        let start = Instant::now();
        let deadline = start + Duration::from_secs(4);
        let budget = ResolutionBudget::until(deadline);
        let limit = Duration::from_secs(2);

        assert_eq!(budget.remaining_at(start, limit), Some(limit));
        assert_eq!(
            budget.remaining_at(start + Duration::from_secs(3), limit),
            Some(Duration::from_secs(1))
        );
        assert_eq!(budget.remaining_at(start, Duration::ZERO), None);
        assert_eq!(budget.remaining_at(deadline, limit), None);
        assert_eq!(
            budget.remaining_at(deadline + Duration::from_nanos(1), limit),
            None
        );
    }
}
