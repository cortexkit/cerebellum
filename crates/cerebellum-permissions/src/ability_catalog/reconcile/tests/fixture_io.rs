use std::{future::Future, sync::mpsc, thread};

use tokio::{sync::Semaphore, time};

use crate::{ability_catalog::module_load::TEST_COMPILE_SLOT, test_support::HANG_GUARD};

#[doc(hidden)]
#[macro_export]
macro_rules! catalog_io {
    ($work:expr) => {
        $crate::ability_catalog::reconcile::tests::fixture_io::with_catalog_io($work)
    };
}

pub use catalog_io;

pub async fn with_catalog_io<T>(work: impl Future<Output = T>) -> T {
    struct ResumeClock;

    impl Drop for ResumeClock {
        fn drop(&mut self) {
            time::resume();
        }
    }

    // A slot of its own for each call. Waiting for one that another test holds leaves this
    // runtime idle, and its paused clock then jumps past the deadline of the work.
    let slot: &'static Semaphore = Box::leak(Box::new(Semaphore::new(1)));
    // Filesystem work still runs against the real copy and record stores. Tokio
    // does not auto-advance its paused clock while blocking work is in flight.
    time::pause();
    let _resume = ResumeClock;
    let (finished, running) = mpsc::channel::<()>();
    let (expire, expired) = tokio::sync::oneshot::channel();
    // Watchdog time must keep passing even while Tokio waits on blocking work.
    let watchdog = thread::spawn(move || {
        if running.recv_timeout(HANG_GUARD) == Err(mpsc::RecvTimeoutError::Timeout) {
            let _ = expire.send(());
        }
    });
    let result = tokio::select! {
        biased;
        _ = expired => None,
        result = TEST_COMPILE_SLOT.scope(slot, work) => Some(result),
    };
    drop(finished);
    watchdog.join().unwrap();
    result.expect("catalog fixture timed out in real time")
}
