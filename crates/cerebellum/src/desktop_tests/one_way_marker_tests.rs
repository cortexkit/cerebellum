//! What a one-way front leaves in the idle history: its session holds the
//! observer, and the idle table counts the marker that observer needed.

use super::*;
use cerebellum_computer::dispatch::{idle_gate, MarkerTailEvidence};
use cerebellum_computer::fronting_clock::{advance, now};
use cerebellum_computer::platform::FrontingRestoreHost;
use std::sync::Mutex as StdMutex;
use std::time::Instant;

const IDLE_AT_START_MS: u64 = 2_000;

#[derive(Default)]
struct Desk {
    fronted_at: Option<u64>,
    front_ms: u64,
    marker_at: Option<u64>,
    marker_missed: bool,
    /// The person moves the pointer this long after the marker.
    moved_after_marker: Option<u64>,
    move_drained: bool,
    waits: Vec<u64>,
}

#[derive(Clone)]
struct OneWay(Arc<StdMutex<Desk>>, Instant);

impl OneWay {
    fn new(front_ms: u64) -> Self {
        let desk = Desk {
            front_ms,
            ..Desk::default()
        };
        Self(Arc::new(StdMutex::new(desk)), now())
    }
    fn desk(&self) -> std::sync::MutexGuard<'_, Desk> {
        self.0.lock().unwrap()
    }
    fn at(&self) -> u64 {
        IDLE_AT_START_MS + u64::try_from(now().duration_since(self.1).as_millis()).unwrap()
    }
    fn moved_at(&self) -> Option<u64> {
        let desk = self.desk();
        Some(desk.marker_at? + desk.moved_after_marker?).filter(|at| *at <= self.at())
    }
    /// The hardware idle table, our own marker included.
    fn idle(&self) -> IdleReading {
        let last = self.moved_at().max(self.desk().marker_at).unwrap_or(0);
        IdleReading::Milliseconds(self.at() - last)
    }
    /// Front one way, then answer the idle gate of a click `after`
    /// milliseconds past the marker.
    fn front_then_click(
        &self,
        estimator: &mut UserIdleEstimator,
        after: u64,
        admit: &mut dyn FnMut() -> Option<FrontingStop>,
    ) -> (
        Result<OneWayFront, FrontingStop>,
        Result<(), IdleGateRefusal>,
    ) {
        let mut session: Box<dyn FrontingSession> = Box::new(self.clone());
        let front = front_one_way(
            &mut session,
            estimator,
            &support::grant(),
            &mut |host, grant| {
                if let Some(stop) = admit() {
                    return Err(stop);
                }
                Ok(host.request_granted_front(grant, &mut || {
                    cerebellum_computer::dispatch::may_act(
                        &cerebellum_computer::dispatch::OpenGate,
                        || true,
                        &crate::fixture_dispatch_witness(),
                    )
                    .ok()
                }))
            },
        );
        let until = self.desk().marker_at.unwrap() + after;
        assert!(advance(Duration::from_millis(until - self.at())));
        (front, idle_gate(estimator.user_idle(self.idle(), now())))
    }
}

impl FrontingSession for OneWay {
    fn now_ms(&mut self) -> u64 {
        self.at()
    }
    fn pause_ms(&mut self, milliseconds: u64) {
        self.desk().waits.push(milliseconds);
        assert!(advance(Duration::from_millis(milliseconds)));
    }
    fn frontmost_pid(&mut self) -> Option<u32> {
        let landed = self.desk().fronted_at.is_some_and(|at| at <= self.at());
        Some(if landed { TARGET } else { PREVIOUS })
    }
    fn request_front(&mut self, _pid: u32, _leave: cerebellum_computer::dispatch::MayAct) -> bool {
        unreachable!("a one-way front names its granted process")
    }
    fn request_granted_front(
        &mut self,
        _grant: &ProcessGrant,
        permitted: &mut dyn FnMut() -> Option<cerebellum_computer::dispatch::MayAct>,
    ) -> bool {
        if permitted().is_none() {
            return false;
        }
        let at = self.at();
        let mut desk = self.desk();
        desk.fronted_at = Some(at + desk.front_ms);
        true
    }
    fn our_pid(&self) -> i64 {
        OUR_PID
    }
    fn open_observer(&mut self) -> bool {
        true
    }
    fn read_idle(&mut self) -> IdleReading {
        self.idle()
    }
    fn drain(&mut self) -> Vec<SourcedInputEvent> {
        if self.moved_at().is_none() || std::mem::replace(&mut self.desk().move_drained, true) {
            return Vec::new();
        }
        vec![SourcedInputEvent {
            source_unix_process_id: 0,
            detection_latency_ms: 0,
            platform_delivery_latency_ms: None,
        }]
    }
    fn post_heartbeat(&mut self) -> HeartbeatProbe {
        let at = self.at();
        self.desk().marker_at = Some(at);
        HeartbeatProbe {
            marker: HeartbeatMarker::new(1),
            posted_at_ms: at,
            our_pid: OUR_PID,
        }
    }
    fn observe_heartbeat(
        &mut self,
        probe: HeartbeatProbe,
        _watcher: &mut SeizeWatcher,
    ) -> HeartbeatObservation {
        if self.desk().marker_missed {
            HeartbeatObservation::Missed
        } else {
            seen(probe)
        }
    }
    fn hardware_input_snapshot(&mut self) -> Option<HardwareInputSnapshot> {
        // The process-wide observer does not count pointer movement.
        Some(HardwareInputSnapshot {
            coverage_start_ms: 0,
            last_input_ms: None,
        })
    }
    fn marker_tail_evidence(&mut self) -> Option<MarkerTailEvidence> {
        Some(MarkerTailEvidence {
            observer_live: true,
            deliberate_idle: IdleReading::Milliseconds(self.at() + 1),
        })
    }
    fn restore_host(&self) -> Box<dyn FrontingRestoreHost> {
        unreachable!("a one-way front never restores")
    }
    fn user_idle(&self) -> Arc<StdMutex<UserIdleEstimator>> {
        unreachable!("the test holds the estimator")
    }
}

/// A one-way front that took longer than the marker's tail leaves the carry.
/// A quicker one leaves none, because the target is in front and nothing may
/// wait there. Neither adds a wait to the front's own polls.
#[test]
fn a_one_way_front_carries_the_marker_only_when_its_tail_is_already_over() {
    for (front_ms, carried) in [(160, true), (40, false)] {
        FakeClock::frozen().run(|| {
            let desk = OneWay::new(front_ms);
            let (front, click) =
                desk.front_then_click(&mut UserIdleEstimator::new(), 290, &mut || None);
            assert!(for_tests::fronting::fronted_window(&front.unwrap()));
            assert_eq!(
                click.is_ok(),
                carried,
                "front took {front_ms} ms: {click:?}"
            );
            let waits = &desk.desk().waits;
            assert_eq!(waits.iter().sum::<u64>(), front_ms, "{waits:?}");
        });
    }
}

/// The person moving the pointer refuses the click, inside the marker's lag,
/// where the process-wide observer sees nothing, and right after it.
#[test]
fn a_pointer_move_around_a_one_way_front_refuses_the_click() {
    for moved in [50, 101, 200] {
        FakeClock::frozen().run(|| {
            let desk = OneWay::new(160);
            desk.desk().moved_after_marker = Some(moved);
            let (_, click) =
                desk.front_then_click(&mut UserIdleEstimator::new(), 290, &mut || None);
            assert!(click.is_err(), "moved at +{moved}");
        });
    }
}

/// A one-way front stopped after its marker, or whose marker was missed,
/// drops even the carry it started with.
#[test]
fn a_stopped_one_way_front_leaves_no_carry() {
    for missed in [false, true] {
        FakeClock::frozen().run(|| {
            let desk = OneWay::new(160);
            desk.desk().marker_missed = missed;
            let mut estimator = UserIdleEstimator::new();
            let mut session: Box<dyn FrontingSession> = Box::new(desk.clone());
            estimator.sequence_finished(
                now(),
                IdleReading::Milliseconds(IDLE_AT_START_MS),
                Duration::ZERO,
            );
            let front = front_one_way(
                &mut session,
                &mut estimator,
                &support::grant(),
                &mut |_, _| Err(FrontingStop::Cancelled),
            );
            let stop = if missed {
                FrontingStop::ObserverBlind
            } else {
                FrontingStop::Cancelled
            };
            assert_eq!(front, Err(stop));
            assert!(advance(Duration::from_millis(50)));
            // The marker alone is within the earlier carry's lag, so only a
            // cleared carry refuses here.
            let user_idle = estimator.user_idle(desk.idle(), now());
            assert_eq!(user_idle, IdleReading::Milliseconds(50));
        });
    }
}
