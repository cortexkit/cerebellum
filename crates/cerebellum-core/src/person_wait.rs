//! Time spent waiting for a person during a call.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;

#[derive(Default)]
pub struct PersonWaitCounter(Mutex<(Duration, Option<Instant>)>);

impl PersonWaitCounter {
    pub fn elapsed(&self) -> Duration {
        let waits = self.0.lock().unwrap();
        waits.0 + waits.1.map_or(Duration::ZERO, |start| start.elapsed())
    }
}

tokio::task_local! { static CURRENT: Option<Arc<PersonWaitCounter>>; }

pub fn scope<F: Future>(
    counter: Option<Arc<PersonWaitCounter>>,
    future: F,
) -> impl Future<Output = F::Output> {
    CURRENT.scope(counter, future)
}

pub struct PersonWait(Option<Arc<PersonWaitCounter>>);

impl PersonWait {
    pub fn start() -> Self {
        let counter = CURRENT.try_with(Clone::clone).ok().flatten();
        if let Some(counter) = &counter {
            counter.0.lock().unwrap().1 = Some(Instant::now());
        }
        Self(counter)
    }
}

impl Drop for PersonWait {
    fn drop(&mut self) {
        if let Some(counter) = &self.0 {
            let mut waits = counter.0.lock().unwrap();
            if let Some(start) = waits.1.take() {
                waits.0 += start.elapsed();
            }
        }
    }
}
