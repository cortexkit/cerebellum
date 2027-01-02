//! Gives memory that finished calls freed back to the system.
//!
//! Only for glibc. macOS has a call for it, too, but on macOS 27 it returned
//! nothing in every case we measured.

use std::{sync::Arc, time::Duration};

use crate::HealthState;

/// How long no call may have ended before the memory is given back. A program
/// of a Fonso makes many calls in a row, and giving memory back between them
/// would only make the next one ask for it again.
const QUIET: Duration = Duration::from_secs(5);

/// Ends the work when dropped.
pub(crate) struct Returner(tokio::task::JoinHandle<()>);

impl Drop for Returner {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Call `give_back` once after the start, and after calls each time it has
/// been quiet. Without calls, no timer runs.
pub(crate) fn start(health: Arc<HealthState>, give_back: fn()) -> Returner {
    Returner(tokio::spawn(async move {
        loop {
            quiet(&health).await;
            if tokio::task::spawn_blocking(give_back).await.is_err() {
                return;
            }
            health.request_ended().await;
        }
    }))
}

async fn quiet(health: &HealthState) {
    while tokio::time::timeout(QUIET, health.request_ended())
        .await
        .is_ok()
        || health.running_requests() > 0
    {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static GIVEN: AtomicUsize = AtomicUsize::new(0);

    async fn given_after(wait: Duration) -> usize {
        tokio::time::sleep(wait).await;
        // The count changes on a blocking thread, which the paused clock
        // doesn't wait for.
        for _ in 0..50 {
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_millis(1));
        }
        GIVEN.load(Ordering::SeqCst)
    }

    #[tokio::test(start_paused = true)]
    async fn memory_goes_back_after_the_start_and_after_the_last_call() {
        let health = Arc::new(HealthState::new());
        let _returner = start(Arc::clone(&health), || {
            GIVEN.fetch_add(1, Ordering::SeqCst);
        });
        let second = Duration::from_secs(1);
        assert_eq!(given_after(QUIET + second).await, 1);
        // Nothing ran, so there's nothing new to give back.
        assert_eq!(given_after(QUIET * 10).await, 1);

        let long = health.enter_request();
        drop(health.enter_request());
        assert_eq!(given_after(QUIET * 3).await, 1, "a call still runs");
        drop(long);
        assert_eq!(given_after(second).await, 1);
        drop(health.enter_request());
        assert_eq!(given_after(QUIET - second).await, 1, "a call just ended");
        assert_eq!(given_after(second * 2).await, 2);
    }
}
