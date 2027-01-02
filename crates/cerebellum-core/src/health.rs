//! The insulated `health.check` execution lane.
//!
//! Health checks read dispatch timing atomics and the detached-worker count,
//! never enqueue work or perform a live browser or platform probe. Callers may
//! attach cached gauges, but those gauges never change dispatch health status.
//!
//! Status ladder:
//! - **healthy** when no detached worker remains and every applicable age is
//!   below or exactly equal to its configured threshold.
//! - **degraded** while a detached worker is still running, or one tick after
//!   an age exceeds its threshold.
//!
//! [`HealthState`] combines the frozen [`crate::config::HealthConfig`], the
//! monotonic clock and [`crate::dispatch::DispatchTimingState`]. The wire
//! handler stamps the heartbeat and consumes [`HealthState::report`]; it adds
//! no live probes to this path. The report preserves the established
//! `ModuleControlResponse::HealthCheck { status, detail, metrics }` envelope
//! and timing metric keys used by health-check clients.

use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::time::Duration;

use subc_protocol::session::{HealthStatus, ModuleControlResponse};

use crate::clock::{AwakeClock, MonotonicClock};
use crate::config::HealthConfig;
use crate::dispatch::DispatchTimingState;

/// For a person: a call was given up, and what it started in an app or a browser still runs.
/// The conversation or the app may be blocked until it ends.
pub const ACTION_DOESNT_END: &str = "An action in an app or a browser doesn't end, so the next ones may have to wait. If this lasts longer than a few minutes, restart Browser and Computer Use: `ck module restart cerebellum`";

/// For a person: an action waits in line or runs for longer than half a minute. Some do that
/// and still end well.
pub const ACTION_TAKES_LONG: &str = "An action of a Fonso in an app or a browser is taking unusually long, so others may have to wait. If it doesn't end, restart Browser and Computer Use: `ck module restart cerebellum`";

/// For a person: the heartbeat is late. It can't mean that nothing answers any more, because
/// the loop that is late has just answered this health check.
pub const ANSWERS_SLOWLY: &str = "Browser and Computer Use is answering slowly at the moment, so your Fonsos may have to wait. If this lasts longer than a few minutes, restart it: `ck module restart cerebellum`";

/// The insulated health state: a clock, a frozen config, and the dispatch
/// timing atomics. The health lane reads only the atomics (via one clock
/// sample) and performs no browser probe, CDP round trip, dispatch enqueue,
/// gauge read, or lock acquisition that can wait behind an action.
///
/// `HealthState` is the single integration point the wire handler consumes.
/// Construction stamps the initial heartbeat so it is set before registration
/// completes (the caller constructs this before making the module externally
/// visible).
#[derive(Debug)]
pub struct HealthState {
    /// The monotonic clock shared by the dispatch path and the health lane. It
    /// stands still while the computer sleeps: nothing here is stuck only
    /// because the lid was closed for a night.
    clock: AwakeClock,
    /// The frozen health configuration (thresholds).
    config: HealthConfig,
    /// The dispatch timing atomics: heartbeat, oldest queued, oldest
    /// in-flight.
    timing: std::sync::Arc<DispatchTimingState>,
    /// Whether the dispatch loop has ever stamped a heartbeat (0 = no, 1 =
    /// yes). A module that has never ticked is healthy (it just started and
    /// the heartbeat was initialized at construction).
    heartbeat_stamped: AtomicU8,
    detached_workers: std::sync::Arc<AtomicUsize>,
}

impl HealthState {
    /// Create the health state with default thresholds and the platform
    /// monotonic clock. The heartbeat is stamped at construction so it is set
    /// before registration completes.
    pub fn new() -> Self {
        Self::with_config(HealthConfig::DEFAULT)
    }

    /// Create the health state with a custom [`HealthConfig`] (parsed from the
    /// config file at boot). The heartbeat is stamped at construction.
    pub fn with_config(config: HealthConfig) -> Self {
        let clock = AwakeClock::new();
        let timing = std::sync::Arc::new(DispatchTimingState::new(&clock));
        Self {
            clock,
            config,
            timing,
            heartbeat_stamped: AtomicU8::new(0),
            detached_workers: std::sync::Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Create a health state with custom thresholds (convenience for tests
    /// that predate the config surface). Equivalent to
    /// `with_config(HealthConfig { ... })`.
    pub fn with_thresholds(
        heartbeat_threshold: Duration,
        oldest_action_threshold: Duration,
    ) -> Self {
        Self::with_config(HealthConfig {
            dispatch_heartbeat_stale_ms: heartbeat_threshold.as_millis() as u64,
            queue_age_stale_ms: oldest_action_threshold.as_millis() as u64,
            in_flight_age_stale_ms: oldest_action_threshold.as_millis() as u64,
        })
    }

    /// The frozen health configuration.
    pub fn config(&self) -> HealthConfig {
        self.config
    }

    /// The monotonic clock this state uses internally to age the heartbeat.
    /// Exposed so the dispatch loop can stamp the heartbeat with the SAME clock
    /// the insulated health lane reads, keeping stamped instants and computed
    /// ages on a single epoch (instants from different clock epochs are not
    /// comparable).
    pub fn clock(&self) -> &AwakeClock {
        &self.clock
    }

    /// Hold this guard for the entire route request, including writing its reply.
    pub fn enter_request(&self) -> crate::dispatch::InFlightGuard {
        self.timing.enter(&self.clock)
    }

    /// Requests that run now, without those waiting for a person's answer.
    pub fn running_requests(&self) -> u64 {
        self.timing.in_flight()
    }

    /// Wait until a request ends. For one waiting task at a time.
    pub async fn request_ended(&self) {
        self.timing.request_ended().await;
    }

    /// Count detached workers until they really end, without keeping an
    /// in-flight request alive.
    pub fn enter_detached_worker(&self) -> DetachedWorkerGuard {
        self.detached_workers.fetch_add(1, Ordering::SeqCst);
        DetachedWorkerGuard(std::sync::Arc::clone(&self.detached_workers))
    }

    pub fn detached_workers(&self) -> usize {
        self.detached_workers.load(Ordering::SeqCst)
    }

    /// Stamp the dispatch heartbeat. Called at the top of every loop turn so a
    /// wedged dispatch (frozen loop) surfaces as a stale heartbeat.
    pub fn stamp_heartbeat(&self) {
        self.timing.refresh_heartbeat(&self.clock);
        self.heartbeat_stamped.store(1, Ordering::SeqCst);
    }

    /// Publish the enqueue instant of the oldest queued action. Pass `None`
    /// when the queue becomes empty. The dispatch path records the instant the
    /// oldest action was enqueued; the health lane computes the age from one
    /// clock sample.
    pub fn stamp_oldest_queued(&self, instant: Option<crate::clock::MonoInstant>) {
        self.timing.set_oldest_queued(instant);
    }

    /// Publish the start instant of the oldest in-flight action. Pass `None`
    /// when nothing is in-flight.
    pub fn stamp_oldest_in_flight(&self, instant: Option<crate::clock::MonoInstant>) {
        self.timing.set_oldest_in_flight(instant);
    }

    /// Read the current heartbeat instant. Exposed for the deterministic test
    /// harness and for dispatch-path introspection; the wire handler uses
    /// [`Self::report`] which reads this internally.
    pub fn heartbeat_instant(&self) -> crate::clock::MonoInstant {
        self.timing.heartbeat()
    }

    /// Read the oldest queued-action enqueue instant, or `None` if the queue
    /// is empty. Exposed for the deterministic test harness.
    pub fn oldest_queued_instant(&self) -> Option<crate::clock::MonoInstant> {
        self.timing.oldest_queued()
    }

    /// Read the oldest in-flight action start instant, or `None` if nothing
    /// is in-flight. Exposed for the deterministic test harness.
    pub fn oldest_in_flight_instant(&self) -> Option<crate::clock::MonoInstant> {
        self.timing.oldest_in_flight()
    }

    /// Refresh the heartbeat using a custom monotonic clock (for the
    /// deterministic test harness). The wire handler uses
    /// [`Self::stamp_heartbeat`] which uses the internal clock.
    pub fn stamp_heartbeat_with_clock(&self, clock: &impl crate::clock::MonotonicClock) {
        self.timing.refresh_heartbeat(clock);
        self.heartbeat_stamped.store(1, Ordering::SeqCst);
    }

    /// Build the insulated health report: a mechanical mapper over the stamped
    /// atomics. This never blocks on a lock and never forms its own opinion.
    /// The wire-visible response is `ModuleControlResponse::HealthCheck {
    /// status, detail, metrics, summary }`. `summary` is the one sentence for a
    /// person, and `metrics` retains the established keys
    /// (`heartbeatAgeSecs`, `oldestQueuedAgeSecs`, `oldestInFlightAgeSecs`,
    /// `heartbeatThresholdSecs`, `queueAgeThresholdSecs`, `inFlightAgeThresholdSecs`) expected by
    /// health-check clients.
    pub fn report(&self) -> ModuleControlResponse {
        self.report_with_sentences().0
    }

    /// The report, and every sentence for a person that is true now, the most important
    /// first. The report's `summary` is the first of them.
    pub fn report_with_sentences(&self) -> (ModuleControlResponse, Vec<&'static str>) {
        self.report_ages(self.compute_ages())
    }

    fn report_ages(&self, ages: HealthAges) -> (ModuleControlResponse, Vec<&'static str>) {
        let detached = self.detached_workers();
        let status = if detached > 0 {
            HealthStatus::Degraded
        } else {
            classify(&ages, &self.config)
        };

        let detail = if status == HealthStatus::Degraded {
            let mut reasons = Vec::new();
            if detached > 0 {
                reasons.push(format!("{detached} detached workers still running"));
            }
            if ages.heartbeat_age > self.config.heartbeat_threshold() {
                reasons.push(format!(
                    "dispatch heartbeat {}s stale",
                    ages.heartbeat_age.as_secs()
                ));
            }
            if let Some(q) = ages.oldest_queued_age {
                if q > self.config.queue_age_threshold() {
                    reasons.push(format!("oldest queued action {}s stale", q.as_secs()));
                }
            }
            if let Some(f) = ages.oldest_in_flight_age {
                if f > self.config.in_flight_age_threshold() {
                    reasons.push(format!("oldest in-flight action {}s stale", f.as_secs()));
                }
            }
            if reasons.is_empty() {
                None
            } else {
                Some(reasons.join("; "))
            }
        } else {
            None
        };

        // What was given up and still runs can block the next actions, so it comes first.
        // The module that embeds this has the same order in its own list.
        let too_old = |age: Option<Duration>, limit| age.is_some_and(|age| age > limit);
        let takes_long = too_old(ages.oldest_queued_age, self.config.queue_age_threshold())
            || too_old(
                ages.oldest_in_flight_age,
                self.config.in_flight_age_threshold(),
            );
        let slow = ages.heartbeat_age > self.config.heartbeat_threshold();
        let sentences: Vec<_> = [
            (detached > 0, ACTION_DOESNT_END),
            (takes_long, ACTION_TAKES_LONG),
            (slow, ANSWERS_SLOWLY),
        ]
        .into_iter()
        .filter_map(|(holds, sentence)| holds.then_some(sentence))
        .collect();
        let summary = sentences.first();

        let metrics = serde_json::json!({
            "inFlightActions": self.timing.in_flight(),
            "awaitingConsent": self.timing.awaiting_consent(),
            "detachedWorkers": detached,
            "heartbeatAgeSecs": ages.heartbeat_age.as_secs(),
            "oldestQueuedAgeSecs": ages.oldest_queued_age.map(|d| d.as_secs()).unwrap_or(0),
            "oldestInFlightAgeSecs": ages.oldest_in_flight_age.map(|d| d.as_secs()).unwrap_or(0),
            "heartbeatThresholdSecs": self.config.heartbeat_threshold().as_secs(),
            "queueAgeThresholdSecs": self.config.queue_age_threshold().as_secs(),
            "inFlightAgeThresholdSecs": self.config.in_flight_age_threshold().as_secs(),
        });

        let response = ModuleControlResponse::HealthCheck {
            status,
            detail,
            metrics: Some(metrics),
            summary: summary.map(|sentence| (*sentence).to_owned()),
        };
        (response, sentences)
    }

    /// Compute the per-gauge ages at the moment of the health check, from one
    /// monotonic clock sample. Each age is `Some(duration)` when the gauge is
    /// present, or `None` when the set is empty (and so contributes no stale
    /// age). Ages saturate at zero if the clock has not advanced past the
    /// instant.
    fn compute_ages(&self) -> HealthAges {
        let heartbeat_age = if self.heartbeat_stamped.load(Ordering::SeqCst) == 0 {
            // Never explicitly stamped: a freshly-started module is healthy.
            // The heartbeat was initialized at construction, so the age is
            // ~0; treat it as zero to avoid racing construction vs first
            // stamp.
            Duration::ZERO
        } else {
            self.clock.age_since(self.timing.heartbeat())
        };
        let oldest_queued_age = self.timing.oldest_queued().map(|i| self.clock.age_since(i));
        let oldest_in_flight_age = self
            .timing
            .oldest_in_flight()
            .map(|i| self.clock.age_since(i));

        HealthAges {
            heartbeat_age,
            oldest_queued_age,
            oldest_in_flight_age,
        }
    }
}

impl Default for HealthState {
    fn default() -> Self {
        Self::new()
    }
}

/// Owns one detached-worker count independently of route request accounting.
pub struct DetachedWorkerGuard(std::sync::Arc<AtomicUsize>);

impl Drop for DetachedWorkerGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The per-gauge ages at the moment of the health check, for observability.
/// Each age is `Some(duration)` when the gauge is present, or `None` when the
/// set is empty (and so contributes no stale age).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealthAges {
    pub heartbeat_age: Duration,
    pub oldest_queued_age: Option<Duration>,
    pub oldest_in_flight_age: Option<Duration>,
}

/// The result of an insulated health check against a custom clock: the status
/// and the ages it was derived from. Used by the deterministic test harness
/// ([`health_check_with_clock`]) which drives the lane with a fake clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealthReport {
    pub status: HealthStatus,
    pub ages: HealthAges,
}

/// Run an insulated health check against a [`HealthState`] using a custom
/// monotonic clock (for deterministic tests). Takes one clock sample and
/// computes each applicable age as `now - instant`, saturating at zero if the
/// clock has not advanced past the instant. Reads only the three published
/// instants from the state's timing; performs no browser probe, CDP round
/// trip, dispatch enqueue, gauge read, or lock acquisition that can wait
/// behind an action.
///
/// A blocked dispatch future cannot prevent this from completing: the
/// dispatch loop's only contribution to health is the three atomics, which
/// are read without waiting.
pub fn health_check_with_clock(state: &HealthState, clock: &impl MonotonicClock) -> HealthReport {
    let heartbeat_age = if state.heartbeat_stamped.load(Ordering::SeqCst) == 0 {
        Duration::ZERO
    } else {
        clock.age_since(state.timing.heartbeat())
    };
    let oldest_queued_age = state.timing.oldest_queued().map(|i| clock.age_since(i));
    let oldest_in_flight_age = state.timing.oldest_in_flight().map(|i| clock.age_since(i));

    let ages = HealthAges {
        heartbeat_age,
        oldest_queued_age,
        oldest_in_flight_age,
    };
    let status = if state.detached_workers() > 0 {
        HealthStatus::Degraded
    } else {
        classify(&ages, &state.config)
    };
    HealthReport { status, ages }
}

/// Classify health from the computed ages and the configured thresholds.
///
/// Healthy exactly when every applicable age is `<=` its threshold; degraded
/// when any applicable age is `>` its threshold. Absent queued/in-flight ages
/// are not applicable and never degrade health.
pub fn classify(ages: &HealthAges, config: &HealthConfig) -> HealthStatus {
    let heartbeat_threshold = config.heartbeat_threshold();
    let action_threshold = config.queue_age_threshold();

    if ages.heartbeat_age > heartbeat_threshold {
        return HealthStatus::Degraded;
    }
    if let Some(q) = ages.oldest_queued_age {
        if q > action_threshold {
            return HealthStatus::Degraded;
        }
    }
    if let Some(f) = ages.oldest_in_flight_age {
        if f > config.in_flight_age_threshold() {
            return HealthStatus::Degraded;
        }
    }
    HealthStatus::Ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;

    #[test]
    fn queue_and_in_flight_ages_have_separate_thresholds() {
        let state = HealthState::with_config(HealthConfig {
            queue_age_stale_ms: 10_000,
            in_flight_age_stale_ms: 50_000,
            ..HealthConfig::default()
        });
        for (heartbeat, queued, flight, expected, reason, sentence) in [
            (
                0,
                11,
                40,
                HealthStatus::Degraded,
                Some("oldest queued action 11s stale"),
                Some(ACTION_TAKES_LONG),
            ),
            (
                0,
                9,
                51,
                HealthStatus::Degraded,
                Some("oldest in-flight action 51s stale"),
                Some(ACTION_TAKES_LONG),
            ),
            (
                3,
                9,
                40,
                HealthStatus::Degraded,
                Some("dispatch heartbeat 3s stale"),
                Some(ANSWERS_SLOWLY),
            ),
            (0, 9, 40, HealthStatus::Ok, None, None),
        ] {
            let (response, sentences) = state.report_ages(HealthAges {
                heartbeat_age: Duration::from_secs(heartbeat),
                oldest_queued_age: Some(Duration::from_secs(queued)),
                oldest_in_flight_age: Some(Duration::from_secs(flight)),
            });
            assert_eq!(sentences, Vec::from_iter(sentence));
            let ModuleControlResponse::HealthCheck {
                status,
                detail,
                summary,
                ..
            } = response
            else {
                panic!("health report")
            };
            assert_eq!(status, expected);
            assert_eq!(detail.as_deref(), reason);
            assert_eq!(summary.as_deref(), sentence);
        }
    }

    #[test]
    fn everything_that_holds_is_said_the_most_important_first() {
        let state = HealthState::new();
        let _worker = state.enter_detached_worker();
        let long = Duration::from_secs(24 * 60 * 60);
        let (response, sentences) = state.report_ages(HealthAges {
            heartbeat_age: long,
            oldest_queued_age: Some(long),
            oldest_in_flight_age: None,
        });
        assert_eq!(
            sentences,
            [ACTION_DOESNT_END, ACTION_TAKES_LONG, ANSWERS_SLOWLY]
        );
        let ModuleControlResponse::HealthCheck { summary, .. } = response else {
            panic!("health report")
        };
        assert_eq!(summary.as_deref(), Some(ACTION_DOESNT_END));
    }

    fn metrics(state: &HealthState) -> serde_json::Value {
        let ModuleControlResponse::HealthCheck {
            metrics: Some(metrics),
            ..
        } = state.report()
        else {
            panic!("health report")
        };
        metrics
    }

    #[derive(Clone, Default)]
    struct SharedClock(std::sync::Arc<std::sync::atomic::AtomicU64>);
    impl MonotonicClock for SharedClock {
        fn now(&self) -> crate::clock::MonoInstant {
            crate::clock::MonoInstant::from_nanos(self.0.load(Ordering::SeqCst))
        }
    }

    #[test]
    fn a_request_parked_on_consent_leaves_the_busy_gauge() {
        let state = HealthState::new();
        let clock = SharedClock::default();
        let first = state.timing.enter(&clock);
        let second = state.timing.enter(&clock);
        clock.0.store(10, Ordering::SeqCst);
        let park_time = clock.now();
        let parked = first.park_on_consent();
        assert_eq!(metrics(&state)["inFlightActions"], 1);
        assert_eq!(metrics(&state)["awaitingConsent"], 1);
        clock.0.store(100, Ordering::SeqCst);
        drop(parked);
        assert_eq!(metrics(&state)["inFlightActions"], 2);
        assert_eq!(metrics(&state)["awaitingConsent"], 0);
        // The older second request still owns the oldest age after the first resumes.
        assert_eq!(state.oldest_in_flight_instant().unwrap().as_nanos(), 0);
        drop(second);
        assert!(state.oldest_in_flight_instant().unwrap() > park_time);
        drop(first);
        assert_eq!(metrics(&state)["inFlightActions"], 0);
    }

    #[test]
    fn a_request_parked_on_consent_does_not_age_the_in_flight_gauge() {
        let state = HealthState::new();
        let mut clock = FakeClock::new();
        let guard = state.timing.enter(&clock);
        let _parked = guard.park_on_consent();
        clock.advance(Duration::from_secs(301));
        let report = health_check_with_clock(&state, &clock);
        assert_eq!(report.status, HealthStatus::Ok);
        assert_eq!(report.ages.oldest_in_flight_age, None);
    }

    #[test]
    fn fresh_module_is_healthy() {
        let state = HealthState::new();
        state.stamp_heartbeat();
        let report = state.report();
        match report {
            ModuleControlResponse::HealthCheck { status, .. } => {
                assert_eq!(status, HealthStatus::Ok);
            }
            _ => panic!("expected a HealthCheck response"),
        }
    }

    #[test]
    fn healthy_at_exactly_heartbeat_threshold() {
        // Healthy below AND exactly equal to both thresholds. Use a fake
        // clock for determinism (no real sleeps).
        let cfg = HealthConfig {
            dispatch_heartbeat_stale_ms: 100,
            queue_age_stale_ms: 30000,
            in_flight_age_stale_ms: 30000,
        };
        let clock = FakeClock::new();
        let state = HealthState::with_config(cfg);
        // Stamp the heartbeat at epoch zero via the fake clock.
        state.stamp_heartbeat_with_clock(&clock);
        // Advance to exactly the threshold (100ms): healthy.
        let mut clock2 = clock.clone();
        clock2.advance(Duration::from_millis(100));
        let report = health_check_with_clock(&state, &clock2);
        assert_eq!(report.status, HealthStatus::Ok);
        assert_eq!(report.ages.heartbeat_age, Duration::from_millis(100));
    }

    #[test]
    fn degraded_when_heartbeat_exceeds_threshold() {
        let cfg = HealthConfig {
            dispatch_heartbeat_stale_ms: 50,
            queue_age_stale_ms: 30000,
            in_flight_age_stale_ms: 30000,
        };
        let clock = FakeClock::new();
        let state = HealthState::with_config(cfg);
        state.stamp_heartbeat_with_clock(&clock);
        let mut clock2 = clock.clone();
        clock2.advance(Duration::from_millis(100));
        let report = health_check_with_clock(&state, &clock2);
        assert_eq!(report.status, HealthStatus::Degraded);
    }

    #[test]
    fn degraded_when_oldest_queued_exceeds_threshold() {
        let cfg = HealthConfig {
            dispatch_heartbeat_stale_ms: 60000,
            queue_age_stale_ms: 50,
            in_flight_age_stale_ms: 50,
        };
        let clock = FakeClock::new();
        let state = HealthState::with_config(cfg);
        state.stamp_heartbeat_with_clock(&clock);
        // Publish a queued instant at epoch zero, then advance past the 50ms
        // threshold.
        state.stamp_oldest_queued(Some(clock.now()));
        let mut clock2 = clock.clone();
        clock2.advance(Duration::from_millis(100));
        state.stamp_heartbeat_with_clock(&clock2);
        let report = health_check_with_clock(&state, &clock2);
        assert_eq!(report.status, HealthStatus::Degraded);
        // The degradation is from the queued age.
        assert!(report.ages.oldest_queued_age.is_some());
    }

    #[test]
    fn degraded_when_oldest_in_flight_exceeds_threshold() {
        let cfg = HealthConfig {
            dispatch_heartbeat_stale_ms: 60000,
            queue_age_stale_ms: 50,
            in_flight_age_stale_ms: 50,
        };
        let clock = FakeClock::new();
        let state = HealthState::with_config(cfg);
        state.stamp_heartbeat_with_clock(&clock);
        state.stamp_oldest_in_flight(Some(clock.now()));
        let mut clock2 = clock.clone();
        clock2.advance(Duration::from_millis(100));
        state.stamp_heartbeat_with_clock(&clock2);
        let report = health_check_with_clock(&state, &clock2);
        assert_eq!(report.status, HealthStatus::Degraded);
        assert!(report.ages.oldest_in_flight_age.is_some());
    }

    #[test]
    fn clearing_oldest_action_restores_healthy() {
        let cfg = HealthConfig {
            dispatch_heartbeat_stale_ms: 60000,
            queue_age_stale_ms: 50,
            in_flight_age_stale_ms: 50,
        };
        let clock = FakeClock::new();
        let state = HealthState::with_config(cfg);
        state.stamp_heartbeat_with_clock(&clock);
        state.stamp_oldest_queued(Some(clock.now()));
        let mut clock2 = clock.clone();
        clock2.advance(Duration::from_millis(100));
        state.stamp_heartbeat_with_clock(&clock2);
        assert_eq!(
            health_check_with_clock(&state, &clock2).status,
            HealthStatus::Degraded
        );
        // Clear the queued action.
        state.stamp_oldest_queued(None);
        assert_eq!(
            health_check_with_clock(&state, &clock2).status,
            HealthStatus::Ok
        );
    }

    #[test]
    fn cached_gauge_change_does_not_block_or_alter_status() {
        // Changing a cached gauge (oldest queued/in-flight) is reflected in the
        // report's metrics but does not block health.check and does not alter
        // the overall status when within thresholds.
        let cfg = HealthConfig {
            dispatch_heartbeat_stale_ms: 60000,
            queue_age_stale_ms: 60000,
            in_flight_age_stale_ms: 60000,
        };
        let clock = FakeClock::new();
        let state = HealthState::with_config(cfg);
        state.stamp_heartbeat_with_clock(&clock);
        assert_eq!(
            health_check_with_clock(&state, &clock).status,
            HealthStatus::Ok
        );

        // Change a cached gauge within threshold: publish a queued instant at
        // epoch zero and advance 10s (under the 60s threshold).
        state.stamp_oldest_queued(Some(clock.now()));
        let mut clock2 = clock.clone();
        clock2.advance(Duration::from_secs(10));
        let report = health_check_with_clock(&state, &clock2);
        assert_eq!(report.status, HealthStatus::Ok);
        assert_eq!(report.ages.oldest_queued_age, Some(Duration::from_secs(10)));
    }

    #[test]
    fn wedged_dispatch_flips_degraded() {
        // A synthetic wedged dispatch (heartbeat frozen) flips health
        // degraded. Use a fake clock: stamp the heartbeat, then advance past
        // the threshold without re-stamping.
        let cfg = HealthConfig {
            dispatch_heartbeat_stale_ms: 50,
            queue_age_stale_ms: 30000,
            in_flight_age_stale_ms: 30000,
        };
        let clock = FakeClock::new();
        let state = HealthState::with_config(cfg);
        state.stamp_heartbeat_with_clock(&clock);
        let mut clock2 = clock.clone();
        clock2.advance(Duration::from_millis(100));
        let report = health_check_with_clock(&state, &clock2);
        assert_eq!(report.status, HealthStatus::Degraded);
    }

    #[test]
    fn report_carries_pinned_metric_keys() {
        // The wire-visible report must carry the metric keys the conformance
        // fixture pins.
        let state = HealthState::new();
        state.stamp_heartbeat();
        let report = state.report();
        match report {
            ModuleControlResponse::HealthCheck { metrics, .. } => {
                let metrics = metrics.expect("metrics present");
                let obj = metrics.as_object().expect("metrics is an object");
                for key in [
                    "heartbeatAgeSecs",
                    "oldestQueuedAgeSecs",
                    "oldestInFlightAgeSecs",
                    "heartbeatThresholdSecs",
                    "queueAgeThresholdSecs",
                    "inFlightAgeThresholdSecs",
                    "awaitingConsent",
                ] {
                    assert!(obj.contains_key(key), "metrics include {key}");
                }
            }
            _ => panic!("expected HealthCheck response"),
        }
    }
}

#[cfg(test)]
mod detached_worker_tests {
    use super::*;

    #[test]
    fn detached_workers_degrade_fresh_health_until_last_guard_ends() {
        let state = HealthState::new();
        let first = state.enter_detached_worker();
        let second = state.enter_detached_worker();
        let ModuleControlResponse::HealthCheck {
            status,
            metrics: Some(metrics),
            detail,
            summary,
        } = state.report()
        else {
            panic!("health report")
        };
        assert_eq!(status, HealthStatus::Degraded);
        assert_eq!(metrics["detachedWorkers"], 2);
        assert_eq!(metrics["inFlightActions"], 0);
        assert!(detail.unwrap().contains("2 detached workers"));
        assert_eq!(summary.as_deref(), Some(ACTION_DOESNT_END));
        drop(first);
        assert_eq!(state.detached_workers(), 1);
        drop(second);
        let ModuleControlResponse::HealthCheck {
            status,
            metrics: Some(metrics),
            ..
        } = state.report()
        else {
            panic!("health report")
        };
        assert_eq!(status, HealthStatus::Ok);
        assert_eq!(metrics["detachedWorkers"], 0);
    }
}
