use super::{Reason, Rejection};
use crate::user_browser_bridge::ConnectionGauges;
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(any(target_os = "linux", windows))]
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{oneshot, OwnedSemaphorePermit, Semaphore};
use tokio::time::{sleep_until, Instant};

const VERIFICATION_TIMEOUT: Duration = Duration::from_secs(1);
const VERIFICATION_SLOTS: usize = 4;
const VERIFICATION_THREADS: usize = 4;
const ABANDONED_THREADS: usize = 8;

// Every peer reaching a worker has the daemon's OS user. A listener rebind
// must not reset either pool while detached workers still hold permits.
#[cfg(any(target_os = "linux", windows))]
static USER_THREADS: OnceLock<Arc<ThreadBudget>> = OnceLock::new();

#[cfg(any(target_os = "linux", windows))]
pub(in super::super) fn insert_pool_metrics(
    metrics: &mut serde_json::Map<String, serde_json::Value>,
) {
    if let Some(budget) = USER_THREADS.get() {
        budget.insert_metrics(metrics);
    }
}

struct ThreadBudget {
    ordinary: Arc<Semaphore>,
    abandoned: Arc<Semaphore>,
    stuck_ordinary: AtomicUsize,
}

impl ThreadBudget {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            ordinary: Arc::new(Semaphore::new(VERIFICATION_THREADS)),
            abandoned: Arc::new(Semaphore::new(ABANDONED_THREADS)),
            stuck_ordinary: AtomicUsize::new(0),
        })
    }

    #[cfg(any(target_os = "linux", windows))]
    fn insert_metrics(&self, metrics: &mut serde_json::Map<String, serde_json::Value>) {
        let abandoned = ABANDONED_THREADS - self.abandoned.available_permits();
        metrics.insert(
            "userBrowserVerificationAbandonedThreads".into(),
            abandoned.into(),
        );
        metrics.insert(
            "userBrowserVerificationAbandonedPoolFull".into(),
            (abandoned == ABANDONED_THREADS).into(),
        );
        metrics.insert(
            "userBrowserVerificationStuckOrdinaryThreads".into(),
            self.stuck_ordinary.load(Ordering::Relaxed).into(),
        );
    }
}

struct ThreadSlot {
    budget: Arc<ThreadBudget>,
    state: Mutex<SlotState>,
}

struct SlotState {
    permit: OwnedSemaphorePermit,
    stuck_ordinary: bool,
}

impl ThreadSlot {
    fn mark_timed_out(&self) {
        let mut state = self.state.lock().unwrap();
        if let Ok(abandoned) = self.budget.abandoned.clone().try_acquire_owned() {
            // Acquire the replacement first: there must never be an interval
            // when the live verifier owns neither permit.
            state.permit = abandoned;
        } else {
            self.budget.stuck_ordinary.fetch_add(1, Ordering::Relaxed);
            state.stuck_ordinary = true;
        }
    }
}

impl Drop for ThreadSlot {
    fn drop(&mut self) {
        if self.state.get_mut().unwrap().stuck_ordinary {
            self.budget.stuck_ordinary.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

#[derive(Clone)]
pub(in super::super) struct VerificationWorkers {
    waiting: Arc<Semaphore>,
    threads: Arc<ThreadBudget>,
    gauges: &'static ConnectionGauges,
}

impl VerificationWorkers {
    #[cfg(any(target_os = "linux", windows))]
    pub(super) fn new(gauges: &'static ConnectionGauges) -> Self {
        Self {
            waiting: Arc::new(Semaphore::new(VERIFICATION_SLOTS)),
            threads: USER_THREADS.get_or_init(ThreadBudget::new).clone(),
            gauges,
        }
    }

    #[cfg(test)]
    pub(super) fn isolated(gauges: &'static ConnectionGauges) -> Self {
        Self {
            waiting: Arc::new(Semaphore::new(VERIFICATION_SLOTS)),
            threads: ThreadBudget::new(),
            gauges,
        }
    }

    pub(super) async fn run<T: Send + 'static>(
        &self,
        failure: Reason,
        check: impl FnOnce() -> Result<T, Reason> + Send + 'static,
    ) -> Result<T, Rejection> {
        let _waiting = self.waiting.try_acquire().map_err(|_| Rejection::Close)?;
        let permit = self
            .threads
            .ordinary
            .clone()
            .try_acquire_owned()
            .map_err(|_| Rejection::Close)?;
        let thread = Arc::new(ThreadSlot {
            budget: self.threads.clone(),
            state: Mutex::new(SlotState {
                permit,
                stuck_ordinary: false,
            }),
        });
        let worker_slot = thread.clone();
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
                // A late decision has no receiver. Drop the evidence before
                // releasing the hard thread permit in case closing it stalls.
                let _ = send.send((outcome, worker_slot));
            })
            .map_err(|_| Rejection::Refuse(failure))?;
        tokio::select! {
            biased;
            _ = sleep_until(deadline) => {
                thread.mark_timed_out();
                self.gauges.record_verification_timeout();
                Err(failure.into())
            },
            verdict = receive => {
                let (outcome, _thread) = verdict.map_err(|_| Rejection::Refuse(failure))?;
                outcome.map_err(Into::into)
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            assert_eq!(workers.threads.ordinary.available_permits(), 4 - overflow);
            assert_eq!(workers.threads.abandoned.available_permits(), 8 - abandoned);
            assert_eq!(
                workers.threads.stuck_ordinary.load(Ordering::Relaxed),
                overflow
            );
            #[cfg(any(target_os = "linux", windows))]
            {
                let mut metrics = serde_json::Map::new();
                workers.threads.insert_metrics(&mut metrics);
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
        drop(release);
        tokio::time::resume();
        tokio::time::timeout(Duration::from_secs(2), async {
            while workers.threads.ordinary.available_permits() != 4
                || workers.threads.abandoned.available_permits() != 8
            {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("permits should return after the checks unblock");
        assert_eq!(workers.threads.stuck_ordinary.load(Ordering::Relaxed), 0);
    }
}
