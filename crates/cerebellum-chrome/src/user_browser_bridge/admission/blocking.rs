use super::{Reason, Rejection};
use crate::user_browser_bridge::ConnectionGauges;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(any(target_os = "linux", windows))]
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{oneshot, Semaphore};
use tokio::time::{sleep_until, Instant};

/// On Linux, longer than the check's own `PACKAGE_CHECK_LIMIT`.
const VERIFICATION_TIMEOUT: Duration = Duration::from_secs(1);
const VERIFICATION_SLOTS: usize = 4;
const ORDINARY_CHECKS: usize = 4;
const ABANDONED_CHECKS: usize = 8;

// Every peer reaching a worker has the daemon's OS user. A listener rebind
// must not reset either pool while detached workers still hold permits.
#[cfg(any(target_os = "linux", windows))]
static USER_CHECKS: OnceLock<Arc<CheckBudget>> = OnceLock::new();

#[cfg(any(target_os = "linux", windows))]
pub(in super::super) fn insert_pool_metrics(
    metrics: &mut serde_json::Map<String, serde_json::Value>,
) {
    if let Some(budget) = USER_CHECKS.get() {
        budget.insert_metrics(metrics);
    }
}

#[derive(Clone, Copy, Default)]
struct CheckCounts {
    awaited: usize,
    detached: usize,
}

impl CheckCounts {
    #[cfg(any(target_os = "linux", windows, test))]
    fn abandoned(self) -> usize {
        self.detached.min(ABANDONED_CHECKS)
    }

    fn stuck_ordinary(self) -> usize {
        self.detached.saturating_sub(ABANDONED_CHECKS)
    }

    fn ordinary(self) -> usize {
        // The reserve belongs to detached checks as a group. When one ends,
        // another can take its place without retaining an ordinary slot.
        self.awaited + self.stuck_ordinary()
    }
}

#[derive(Default)]
struct CheckBudget(Mutex<CheckCounts>);

impl CheckBudget {
    fn try_acquire(self: &Arc<Self>) -> Option<Arc<CheckPermit>> {
        let mut counts = self.0.lock().unwrap();
        if counts.ordinary() >= ORDINARY_CHECKS {
            return None;
        }
        counts.awaited += 1;
        Some(Arc::new(CheckPermit {
            budget: self.clone(),
            detached: AtomicBool::new(false),
        }))
    }

    #[cfg(any(target_os = "linux", windows))]
    fn insert_metrics(&self, metrics: &mut serde_json::Map<String, serde_json::Value>) {
        let counts = *self.0.lock().unwrap();
        let abandoned = counts.abandoned();
        // Keep the existing field names; they report check permits, not threads.
        metrics.insert(
            "userBrowserVerificationAbandonedThreads".into(),
            abandoned.into(),
        );
        metrics.insert(
            "userBrowserVerificationAbandonedPoolFull".into(),
            (abandoned == ABANDONED_CHECKS).into(),
        );
        metrics.insert(
            "userBrowserVerificationStuckOrdinaryThreads".into(),
            counts.stuck_ordinary().into(),
        );
    }
}

struct CheckPermit {
    budget: Arc<CheckBudget>,
    detached: AtomicBool,
}

impl Drop for CheckPermit {
    fn drop(&mut self) {
        let mut counts = self.budget.0.lock().unwrap();
        if *self.detached.get_mut() {
            counts.detached -= 1;
        } else {
            counts.awaited -= 1;
        }
    }
}

struct CheckWaiter {
    permit: Arc<CheckPermit>,
    received: bool,
}

impl Drop for CheckWaiter {
    fn drop(&mut self) {
        if !self.received {
            // Both the deadline and listener teardown stop waiting without
            // cancelling the check. The worker keeps its share of the permit.
            let mut counts = self.permit.budget.0.lock().unwrap();
            self.permit.detached.store(true, Ordering::Relaxed);
            counts.awaited -= 1;
            counts.detached += 1;
        }
    }
}

#[derive(Clone)]
pub(in super::super) struct VerificationWorkers {
    waiting: Arc<Semaphore>,
    budget: Arc<CheckBudget>,
    gauges: &'static ConnectionGauges,
}

impl VerificationWorkers {
    #[cfg(any(target_os = "linux", windows))]
    pub(super) fn new(gauges: &'static ConnectionGauges) -> Self {
        Self {
            waiting: Arc::new(Semaphore::new(VERIFICATION_SLOTS)),
            budget: USER_CHECKS.get_or_init(Arc::default).clone(),
            gauges,
        }
    }

    #[cfg(any(test, all(unix, chrome_fixtures)))]
    pub(super) fn isolated(gauges: &'static ConnectionGauges) -> Self {
        Self {
            waiting: Arc::new(Semaphore::new(VERIFICATION_SLOTS)),
            budget: Arc::default(),
            gauges,
        }
    }

    pub(super) async fn run<T: Send + 'static>(
        &self,
        failure: Reason,
        check: impl FnOnce() -> Result<T, Reason> + Send + 'static,
    ) -> Result<T, Rejection> {
        let _waiting = self.waiting.try_acquire().map_err(|_| Rejection::Close)?;
        let permit = self.budget.try_acquire().ok_or(Rejection::Close)?;
        let worker_permit = permit.clone();
        let (send, receive) = oneshot::channel();
        let deadline = Instant::now() + VERIFICATION_TIMEOUT;
        // Tokio waits for its blocking pool at shutdown. The detached worker
        // keeps a permit even after its caller stops waiting.
        std::thread::Builder::new()
            .name("user-browser-verification".into())
            .spawn(move || {
                #[cfg(windows)]
                subc_os::protect_current_thread().unwrap_or_else(|_| std::process::abort());
                let outcome = check();
                // With no receiver, drop the check result before releasing the
                // check permit in case closing a handle stalls.
                let _ = send.send((outcome, worker_permit));
            })
            .map_err(|_| Rejection::Refuse(failure))?;
        let mut waiter = CheckWaiter {
            permit,
            received: false,
        };
        tokio::select! {
            biased;
            _ = sleep_until(deadline) => {
                self.gauges.record_verification_timeout();
                Err(failure.into())
            },
            verdict = receive => {
                waiter.received = true;
                let (outcome, _permit) = verdict.map_err(|_| Rejection::Refuse(failure))?;
                outcome.map_err(Into::into)
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A check that nobody waits for any more still occupies its slot, so a hung
    /// rpm has to be stopped before.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_hung_rpm_is_stopped_before_the_check_is_abandoned() {
        use cerebellum_bridge_protocol::linux::PACKAGE_CHECK_LIMIT;
        assert!(PACKAGE_CHECK_LIMIT + Duration::from_millis(200) <= VERIFICATION_TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn timed_out_checks_free_ordinary_slots_until_the_abandoned_pool_is_full() {
        static GAUGES: ConnectionGauges = ConnectionGauges::new();
        let workers = VerificationWorkers::isolated(&GAUGES);
        let mut release = Vec::new();
        // The channel waits have no deadline of their own; holding the senders
        // keeps the verifier threads stuck after the callers time out.
        for (abandoned, overflow) in [(4, 0), (8, 0), (8, 4)] {
            let mut checking = tokio::task::JoinSet::new();
            for _ in 0..4 {
                let workers = workers.clone();
                let (send, receive) = std::sync::mpsc::channel::<()>();
                release.push(send);
                checking.spawn(async move {
                    workers
                        .run(Reason::UnsignedPeer, move || {
                            let _ = receive.recv();
                            Ok(())
                        })
                        .await
                });
            }
            while let Some(outcome) = checking.join_next().await {
                assert!(matches!(
                    outcome.unwrap(),
                    Err(Rejection::Refuse(Reason::UnsignedPeer))
                ));
            }
            assert_eq!(workers.waiting.available_permits(), 4);
            let counts = counts(&workers);
            assert_eq!(counts.ordinary(), overflow);
            assert_eq!(counts.abandoned(), abandoned);
            assert_eq!(counts.stuck_ordinary(), overflow);
            #[cfg(any(target_os = "linux", windows))]
            {
                let mut metrics = serde_json::Map::new();
                workers.budget.insert_metrics(&mut metrics);
                assert_eq!(
                    metrics["userBrowserVerificationAbandonedThreads"],
                    abandoned
                );
                assert_eq!(
                    metrics["userBrowserVerificationAbandonedPoolFull"],
                    abandoned == 8
                );
                assert_eq!(
                    metrics["userBrowserVerificationStuckOrdinaryThreads"],
                    overflow
                );
            }
        }
        assert!(matches!(
            workers
                .run::<()>(Reason::UnsignedPeer, || panic!("thread cap exceeded"))
                .await,
            Err(Rejection::Close)
        ));
        #[cfg(any(target_os = "linux", windows))]
        {
            let mut metrics = serde_json::Map::new();
            GAUGES.insert_into(&mut metrics);
            assert_eq!(metrics["userBrowserVerificationTimeouts"], 12);
        }
        // Keep all four overflow checks blocked and let only one of the first
        // eight checks return. Its place in the reserve should free ordinary capacity.
        drop(release.remove(0));
        tokio::time::resume();
        wait_for_permits(|| counts(&workers).detached == 11).await;
        assert!(workers.run(Reason::UnsignedPeer, || Ok(())).await.is_ok());
        assert_eq!(counts(&workers).abandoned(), 8);
        assert_eq!(counts(&workers).stuck_ordinary(), 3);

        drop(release);
        wait_for_permits(|| counts(&workers).detached == 0).await;
        assert_eq!(counts(&workers).ordinary(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_the_waiter_counts_a_check_until_it_returns() {
        use std::{future::Future, task::Poll};

        static GAUGES: ConnectionGauges = ConnectionGauges::new();
        let workers = VerificationWorkers::isolated(&GAUGES);
        let reserve: Vec<_> = (0..8)
            .map(|_| {
                let permit = workers.budget.try_acquire().unwrap();
                drop(CheckWaiter {
                    permit: permit.clone(),
                    received: false,
                });
                permit
            })
            .collect();
        let (entered, started) = std::sync::mpsc::channel();
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let mut caller = Box::pin(workers.run(Reason::UnsignedPeer, move || {
            let _ = entered.send(());
            let _ = blocked.recv();
            Ok(())
        }));
        // Poll once to start verification without letting Tokio advance to its deadline.
        assert!(
            std::future::poll_fn(|cx| Poll::Ready(caller.as_mut().poll(cx)))
                .await
                .is_pending()
        );
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(caller);

        assert_eq!(workers.waiting.available_permits(), 4);
        assert_eq!(counts(&workers).abandoned(), 8);
        assert_eq!(counts(&workers).stuck_ordinary(), 1);
        #[cfg(any(target_os = "linux", windows))]
        {
            let mut metrics = serde_json::Map::new();
            GAUGES.insert_into(&mut metrics);
            workers.budget.insert_metrics(&mut metrics);
            assert_eq!(metrics["userBrowserVerificationTimeouts"], 0);
            assert_eq!(metrics["userBrowserVerificationStuckOrdinaryThreads"], 1);
        }

        drop(release);
        tokio::time::resume();
        wait_for_permits(|| counts(&workers).stuck_ordinary() == 0).await;
        assert_eq!(counts(&workers).abandoned(), 8);
        drop(reserve);
    }

    fn counts(workers: &VerificationWorkers) -> CheckCounts {
        *workers.budget.0.lock().unwrap()
    }

    async fn wait_for_permits(ready: impl Fn() -> bool) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while !ready() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("permit counts should change after the checks unblock");
    }
}
