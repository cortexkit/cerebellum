//! Budget, cancellation and refusals shared by Automatic launch services.

use super::resolution::{ResolutionBudget, ResolutionFailure, ResolutionWorkers};
use crate::{browser_launch_readiness::HandshakeClock, BrowserConfig};
use serde_json::{json, Value};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

const CANCELLATION_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Clone, Copy)]
pub(crate) enum Refusal {
    Cancelled,
    Deadline,
    NotInstalled,
    Unverified,
    LateMismatch,
}

impl Refusal {
    pub(crate) fn as_json(self) -> Value {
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

pub(crate) struct LaunchAttempt<'a> {
    deadline: Instant,
    cancelled: &'a dyn Fn() -> bool,
    #[cfg(test)]
    clock: Option<&'a (dyn Fn() -> Instant + Send + Sync)>,
}

impl<'a> LaunchAttempt<'a> {
    pub(crate) fn new(
        config: &BrowserConfig,
        cancelled: &'a dyn Fn() -> bool,
        #[cfg(test)] clock: Option<&'a (dyn Fn() -> Instant + Send + Sync)>,
    ) -> Self {
        let duration = Duration::from_millis(
            config
                .launch_handshake_deadline_ms
                .min(crate::budgets::BROWSER_LAUNCH_MS),
        );
        let now = Instant::now();
        #[cfg(test)]
        let now = clock.map_or(now, |clock| clock());
        Self {
            deadline: now + duration,
            cancelled,
            #[cfg(test)]
            clock,
        }
    }

    pub(crate) fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(clock) = self.clock {
            return clock();
        }
        Instant::now()
    }

    pub(crate) fn deadline(&self) -> Instant {
        self.deadline
    }

    pub(crate) fn cancelled(&self) -> bool {
        (self.cancelled)()
    }

    pub(crate) fn budget(&self) -> ResolutionBudget {
        ResolutionBudget::until(self.deadline)
    }

    pub(crate) fn remaining(&self) -> Result<Duration, Refusal> {
        if self.cancelled() {
            return Err(Refusal::Cancelled);
        }
        self.budget()
            .remaining_at(self.now(), Duration::MAX)
            .ok_or(Refusal::Deadline)
    }

    pub(crate) fn check(&self) -> Result<(), Refusal> {
        self.remaining().map(drop)
    }

    pub(crate) fn resolve<T: Send + 'static>(
        &self,
        read: impl FnOnce(ResolutionBudget) -> Result<T, ResolutionFailure> + Send + 'static,
    ) -> Result<T, Refusal> {
        self.check()?;
        let (reply, result) = mpsc::channel();
        let started = ResolutionWorkers::shared().start_read(self.budget(), read, move |outcome| {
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
