//! Budget, cancellation and refusals shared by Automatic launch services.

use super::resolution::{ResolutionBudget, ResolutionFailure, ResolutionWorkers};
use crate::{browser_config::BrowserConfig, browser_launch_readiness::HandshakeClock};
use serde_json::{json, Value};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

const CANCELLATION_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Clone, Copy)]
pub enum Refusal {
    Cancelled,
    Deadline,
    NotInstalled,
    Unverified,
    LateMismatch,
}

impl Refusal {
    pub fn as_json(self) -> Value {
        match self {
            Self::Cancelled => json!({"outcome": "launch_cancelled"}),
            Self::Deadline => json!({
                "outcome": "identity_unverifiable",
                "reason_code": "deadline_expired",
                "remedy": "Try starting the browser again. If it still times out, ask an operator to check Browser and Computer Use health.",
            }),
            Self::NotInstalled => json!({"outcome": "executable_missing"}),
            Self::Unverified => {
                json!({"outcome": "identity_unverifiable", "reason_code": "executable_probe_failed"})
            }
            Self::LateMismatch => {
                json!({"outcome": "identity_unverifiable", "reason_code": "final_image_mismatch_undisclosed"})
            }
        }
    }
}

impl From<ResolutionFailure> for Refusal {
    fn from(error: ResolutionFailure) -> Self {
        match error {
            ResolutionFailure::NotInstalled => Self::NotInstalled,
            ResolutionFailure::Unverified => Self::Unverified,
            ResolutionFailure::Expired => Self::Deadline,
        }
    }
}

pub struct LaunchAttempt<'a> {
    deadline: Instant,
    cancelled: &'a dyn Fn() -> bool,
    #[cfg(any(test, browser_fixtures))]
    clock: Option<&'a (dyn Fn() -> Instant + Send + Sync)>,
}

impl<'a> LaunchAttempt<'a> {
    pub fn new(
        config: &BrowserConfig,
        cancelled: &'a dyn Fn() -> bool,
        #[cfg(any(test, browser_fixtures))] clock: Option<&'a (dyn Fn() -> Instant + Send + Sync)>,
    ) -> Self {
        let duration = Duration::from_millis(
            config
                .launch_handshake_deadline_ms
                .min(crate::browser::budgets::BROWSER_LAUNCH_MS),
        );
        let now = Instant::now();
        #[cfg(any(test, browser_fixtures))]
        let now = clock.map_or(now, |clock| clock());
        Self {
            deadline: now + duration,
            cancelled,
            #[cfg(any(test, browser_fixtures))]
            clock,
        }
    }

    pub(crate) fn now(&self) -> Instant {
        #[cfg(any(test, browser_fixtures))]
        if let Some(clock) = self.clock {
            return clock();
        }
        Instant::now()
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    pub(crate) fn cancelled(&self) -> bool {
        (self.cancelled)()
    }

    pub(crate) fn budget(&self) -> ResolutionBudget {
        ResolutionBudget::until(self.deadline)
    }

    pub fn remaining(&self) -> Result<Duration, Refusal> {
        if self.cancelled() {
            return Err(Refusal::Cancelled);
        }
        self.budget()
            .remaining_at(self.now(), Duration::MAX)
            .ok_or(Refusal::Deadline)
    }

    pub fn check(&self) -> Result<(), Refusal> {
        self.remaining().map(drop)
    }

    pub fn resolve<T: Send + 'static>(
        &self,
        read: impl FnOnce(ResolutionBudget) -> Result<T, ResolutionFailure> + Send + 'static,
    ) -> Result<T, Refusal> {
        self.check()?;
        let place = ResolutionWorkers::shared()
            .place_blocking(self.budget(), || {
                if self.cancelled() {
                    Err(Refusal::Cancelled)
                } else {
                    Ok(())
                }
            })?
            // Other reads kept every place until the deadline, so this one
            // never began and nothing is known about the browser.
            .ok_or(Refusal::Unverified)?;
        let (reply, result) = mpsc::channel();
        let started = place.start_read(self.budget(), read, move |outcome| {
            let _ = reply.send(outcome);
        });
        self.check()?;
        started?;
        loop {
            match result.recv_timeout(self.remaining()?.min(CANCELLATION_INTERVAL)) {
                Ok(result) => {
                    self.check()?;
                    return result.map_err(Refusal::from);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.check()?;
                    return Err(Refusal::Unverified);
                }
            }
        }
    }

    pub(crate) fn handshake_clock(&self) -> impl HandshakeClock + '_ {
        AttemptClock(self)
    }
}

struct AttemptClock<'a>(&'a LaunchAttempt<'a>);

impl HandshakeClock for AttemptClock<'_> {
    fn now(&mut self) -> Instant {
        self.0.now()
    }

    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser_choice::{resolution::TEST_LOCK, BrowserTiming};
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        Barrier,
    };

    fn start<T: Send + 'static>(
        limit: Duration,
        cancelled: &dyn Fn() -> bool,
        read: impl FnOnce(ResolutionBudget) -> Result<T, ResolutionFailure> + Send + 'static,
    ) -> Result<T, Value> {
        let config = BrowserConfig {
            launch_handshake_deadline_ms: limit.as_millis() as u64,
            ..BrowserTiming::default().into_pathless_config()
        };
        LaunchAttempt::new(&config, cancelled, None)
            .resolve(read)
            .map_err(Refusal::as_json)
    }

    #[test]
    fn four_starts_at_once_all_get_an_answer() {
        static RUNNING: AtomicUsize = AtomicUsize::new(0);
        static MOST: AtomicUsize = AtomicUsize::new(0);
        let _serial = TEST_LOCK.blocking_lock();
        let together = Barrier::new(4);
        std::thread::scope(|scope| {
            let starts: Vec<_> = (0..4)
                .map(|number| {
                    let together = &together;
                    scope.spawn(move || {
                        together.wait();
                        start(Duration::from_secs(20), &|| false, move |_| {
                            MOST.fetch_max(RUNNING.fetch_add(1, SeqCst) + 1, SeqCst);
                            // Long enough for the other starts to arrive.
                            std::thread::sleep(Duration::from_millis(200));
                            RUNNING.fetch_sub(1, SeqCst);
                            Ok(number)
                        })
                    })
                })
                .collect();
            for (number, start) in starts.into_iter().enumerate() {
                assert_eq!(start.join().unwrap(), Ok(number));
            }
        });
        assert!(MOST.load(SeqCst) <= 2, "more than two reads ran at once");
    }

    #[test]
    fn a_start_without_a_place_is_refused_at_its_limit_and_a_cancelled_one_at_once() {
        let _serial = TEST_LOCK.blocking_lock();
        let held: Vec<_> = (0..2)
            .map(|_| {
                ResolutionWorkers::shared()
                    .place_blocking(
                        ResolutionBudget::until(Instant::now() + Duration::from_secs(20)),
                        || Ok::<_, ()>(()),
                    )
                    .unwrap()
                    .expect("no other test holds a place")
            })
            .collect();
        let read = |_| -> Result<(), ResolutionFailure> { panic!("a read ran without a place") };

        let limit = Duration::from_millis(300);
        let began = Instant::now();
        assert_eq!(
            start(limit, &|| false, read),
            Err(json!({
                "outcome": "identity_unverifiable",
                "reason_code": "executable_probe_failed",
            }))
        );
        let waited = began.elapsed();
        assert!(waited >= limit, "refused after {waited:?}");
        assert!(
            waited < Duration::from_secs(5),
            "refused only after {waited:?}"
        );

        let cancelled = AtomicBool::new(false);
        let began = Instant::now();
        std::thread::scope(|scope| {
            let cancelled = &cancelled;
            let waiting = scope
                .spawn(move || start(Duration::from_secs(20), &|| cancelled.load(SeqCst), read));
            std::thread::sleep(Duration::from_millis(50));
            cancelled.store(true, SeqCst);
            assert_eq!(
                waiting.join().unwrap(),
                Err(json!({"outcome": "launch_cancelled"}))
            );
        });
        assert!(began.elapsed() < Duration::from_secs(10));
        drop(held);
    }
}
