//! Process-memory confirmation for settings that widen computer access.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

use super::operator_confirm::{self, Cause, Failure, CONFIRM_LIMIT};

const DECLINE_HOLD: Duration = Duration::from_secs(30);

fn failure(cause: Cause, decline_hold: DeclineHold) -> Failure {
    match cause {
        // The daemon reports withdrawal as a decline. App use keeps treating
        // that reply as a decline, distinct from the tool call's own Cancel.
        Cause::Cancelled if decline_hold == DeclineHold::UntilSettingChanges => Failure::Cancelled,
        Cause::Declined | Cause::Cancelled => Failure::Declined,
        Cause::Backoff { retry_after_ms } => Failure::Backoff { retry_after_ms },
        Cause::PresenceUnavailable | Cause::NotConfirmed | Cause::Timeout | Cause::RouteClosed => {
            Failure::PresenceUnavailable
        }
        Cause::SummaryInvalid => Failure::SummaryInvalid,
        Cause::NotPermitted => Failure::NotPermitted,
        Cause::Unsupported | Cause::NoChannel => Failure::Unsupported,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeclineHold {
    Timed,
    UntilSettingChanges,
}

pub(crate) struct Approval<T> {
    state: Mutex<State<T>>,
    decline_hold: DeclineHold,
}

struct State<T> {
    observed: Option<T>,
    approved: bool,
    generation: u64,
    attempt: Option<Arc<Attempt>>,
    backoff: Option<Instant>,
    declined: bool,
}

impl<T> Default for State<T> {
    fn default() -> Self {
        Self {
            observed: None,
            approved: false,
            generation: 0,
            attempt: None,
            backoff: None,
            declined: false,
        }
    }
}

impl<T> Default for Approval<T> {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            decline_hold: DeclineHold::Timed,
        }
    }
}

struct Attempt {
    generation: u64,
    result: watch::Sender<Option<Result<(), Failure>>>,
    stop: watch::Sender<bool>,
}

impl<T: Copy + Eq> Approval<T> {
    pub(crate) fn new(decline_hold: DeclineHold) -> Self {
        Self {
            decline_hold,
            ..Self::default()
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State<T>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn observe(&self, value: Option<T>) {
        self.observe_with(value, || {});
    }

    /// Publish the value dispatch checks under the same lock as observation
    /// and confirmation, so a late reply cannot put a withdrawn setting back.
    pub(crate) fn observe_with(&self, value: Option<T>, changed: impl FnOnce()) -> bool {
        let mut state = self.lock();
        if state.observed == value {
            return false;
        }
        state.observed = value;
        state.approved = false;
        state.generation += 1;
        changed();
        if let Some(attempt) = &state.attempt {
            attempt.stop.send_replace(true);
        }
        if self.decline_hold == DeclineHold::UntilSettingChanges {
            state.declined = false;
            state.backoff = None;
            // A new setting need not wait for the withdrawn question to unwind.
            state.attempt = None;
        }
        true
    }

    /// Explicit desk fixtures have no operator route and never read live config.
    pub(super) fn approved_fixture(value: T) -> Self {
        Self {
            state: Mutex::new(State {
                observed: Some(value),
                approved: true,
                ..State::default()
            }),
            ..Self::default()
        }
    }

    pub(crate) async fn confirm(
        &self,
        value: T,
        summary: &str,
        cancel: &crate::CancelHandle,
        approved: impl FnOnce(),
    ) -> Result<(), Failure> {
        let deadline = crate::call_context::CALL_DEADLINE.try_with(|end| *end).ok();
        let (attempt, leader) = {
            let mut state = self.lock();
            if state.observed != Some(value) {
                return Err(Failure::SettingChanged);
            }
            if state.approved {
                return Ok(());
            }
            if state.declined {
                return Err(Failure::Declined);
            }
            if let Some(until) = state.backoff.filter(|until| *until > Instant::now()) {
                return Err(Failure::Backoff {
                    retry_after_ms: remaining_ms(until),
                });
            }
            // A prompt may take almost five minutes. Do not start one the caller cannot
            // wait for, or spend the action's much shorter platform-work budget.
            if let Some(end) =
                deadline.filter(|end| end.saturating_duration_since(Instant::now()) < CONFIRM_LIMIT)
            {
                return Err(Failure::TimeLimit {
                    remaining_ms: remaining_ms(end),
                });
            }
            match &state.attempt {
                Some(attempt) => (Arc::clone(attempt), false),
                None => {
                    let attempt = Arc::new(Attempt {
                        generation: state.generation,
                        result: watch::channel(None).0,
                        stop: watch::channel(false).0,
                    });
                    state.attempt = Some(Arc::clone(&attempt));
                    (attempt, true)
                }
            }
        };
        let end = deadline.unwrap_or_else(|| Instant::now() + CONFIRM_LIMIT);
        let mut stopped = attempt.stop.subscribe();
        let result = if leader {
            let guard = Leader {
                approval: self,
                attempt: Arc::clone(&attempt),
                finished: false,
            };
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(Failure::Cancelled),
                _ = async { if !*stopped.borrow_and_update() { let _ = stopped.changed().await; } } => Err(Failure::SettingChanged),
                _ = tokio::time::sleep_until(end) => Err(Failure::TimeLimit { remaining_ms: 0 }),
                result = async {
                    let call = operator_confirm::CALL.try_with(Clone::clone).ok();
                    operator_confirm::confirm(call.as_ref(), summary)
                        .await
                        .map_err(|cause| failure(cause, self.decline_hold))
                } => result,
            };
            guard.finish(result, approved)
        } else {
            let mut receiver = attempt.result.subscribe();
            loop {
                if let Some(result) = receiver.borrow_and_update().clone() {
                    break result;
                }
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => break Err(Failure::Cancelled),
                    _ = tokio::time::sleep_until(end) => break Err(Failure::TimeLimit { remaining_ms: 0 }),
                    _ = receiver.changed() => {},
                }
            }
        };
        let state = self.lock();
        if state.generation != attempt.generation {
            return Err(Failure::SettingChanged);
        }
        result
    }
}

fn remaining_ms(end: Instant) -> u64 {
    end.saturating_duration_since(Instant::now())
        .as_millis()
        .min(u64::MAX as u128) as u64
}

// The initiating call owns the confirm future. Dropping it publishes a result
// to waiters and drops the wire guard, which withdraws the person's prompt.
struct Leader<'a, T: Copy + Eq> {
    approval: &'a Approval<T>,
    attempt: Arc<Attempt>,
    finished: bool,
}

impl<T: Copy + Eq> Leader<'_, T> {
    fn remove_attempt(&self, state: &mut State<T>) {
        if state
            .attempt
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, &self.attempt))
        {
            state.attempt = None;
        }
    }

    fn finish(
        mut self,
        mut result: Result<(), Failure>,
        approved: impl FnOnce(),
    ) -> Result<(), Failure> {
        let mut state = self.approval.lock();
        if state.generation != self.attempt.generation {
            result = Err(Failure::SettingChanged);
        }
        if result.is_ok() {
            state.approved = true;
            approved();
        }
        match &result {
            Err(Failure::Declined) => match self.approval.decline_hold {
                DeclineHold::Timed => state.backoff = Some(Instant::now() + DECLINE_HOLD),
                DeclineHold::UntilSettingChanges => state.declined = true,
            },
            Err(Failure::Backoff { retry_after_ms }) => {
                state.backoff = Some(Instant::now() + Duration::from_millis(*retry_after_ms))
            }
            _ => {}
        }
        self.remove_attempt(&mut state);
        self.attempt.result.send_replace(Some(result.clone()));
        self.finished = true;
        result
    }
}

impl<T: Copy + Eq> Drop for Leader<'_, T> {
    fn drop(&mut self) {
        if !self.finished {
            self.remove_attempt(&mut self.approval.lock());
            self.attempt
                .result
                .send_replace(Some(Err(Failure::Cancelled)));
        }
    }
}
