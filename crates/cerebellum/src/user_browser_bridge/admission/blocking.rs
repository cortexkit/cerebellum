use super::{Reason, Rejection};
use crate::user_browser_bridge::ConnectionGauges;
use std::sync::Arc;
#[cfg(any(target_os = "linux", windows))]
use std::sync::LazyLock;
use std::time::Duration;
use tokio::sync::{oneshot, Semaphore};
use tokio::time::{sleep_until, Instant};

const VERIFICATION_TIMEOUT: Duration = Duration::from_secs(1);
const VERIFICATION_SLOTS: usize = 4;
const VERIFICATION_THREADS: usize = 8;

// Every peer reaching a worker has the daemon's OS user. Share the hard
// thread ceiling across listeners so rebinding cannot reset it.
#[cfg(any(target_os = "linux", windows))]
static USER_THREADS: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(VERIFICATION_THREADS)));

#[derive(Clone)]
pub(in super::super) struct VerificationWorkers {
    waiting: Arc<Semaphore>,
    threads: Arc<Semaphore>,
    gauges: &'static ConnectionGauges,
}

impl VerificationWorkers {
    #[cfg(any(target_os = "linux", windows))]
    pub(super) fn new(gauges: &'static ConnectionGauges) -> Self {
        Self {
            waiting: Arc::new(Semaphore::new(VERIFICATION_SLOTS)),
            threads: USER_THREADS.clone(),
            gauges,
        }
    }

    #[cfg(test)]
    pub(super) fn isolated(gauges: &'static ConnectionGauges) -> Self {
        Self {
            waiting: Arc::new(Semaphore::new(VERIFICATION_SLOTS)),
            threads: Arc::new(Semaphore::new(VERIFICATION_THREADS)),
            gauges,
        }
    }

    pub(super) async fn run<T: Send + 'static>(
        &self,
        failure: Reason,
        check: impl FnOnce() -> Result<T, Reason> + Send + 'static,
    ) -> Result<T, Rejection> {
        let _waiting = self.waiting.try_acquire().map_err(|_| Rejection::Close)?;
        let thread = self
            .threads
            .clone()
            .try_acquire_owned()
            .map_err(|_| Rejection::Close)?;
        let (send, receive) = oneshot::channel();
        let deadline = Instant::now() + VERIFICATION_TIMEOUT;
        // Tokio waits for its blocking pool at shutdown. Keep the thread
        // permit with the detached worker, even after its caller stops waiting.
        std::thread::Builder::new()
            .name("user-browser-verification".into())
            .spawn(move || {
                #[cfg(windows)]
                subc_os::protect_current_thread().unwrap_or_else(|_| std::process::abort());
                let outcome = check();
                // A late decision has no receiver. Drop the evidence before
                // releasing the hard thread permit in case closing it stalls.
                let _ = send.send((outcome, thread));
            })
            .map_err(|_| Rejection::Refuse(failure))?;
        tokio::select! {
            biased;
            _ = sleep_until(deadline) => {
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
    async fn timeouts_free_wait_slots_without_freeing_thread_slots() {
        static GAUGES: ConnectionGauges = ConnectionGauges::new();
        let workers = VerificationWorkers::isolated(&GAUGES);
        let mut release = Vec::new();
        for remaining_threads in [4, 0] {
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
            assert_eq!(workers.threads.available_permits(), remaining_threads);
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
            assert_eq!(metrics["userBrowserVerificationTimeouts"], 8);
        }
        drop(release);
    }
}
