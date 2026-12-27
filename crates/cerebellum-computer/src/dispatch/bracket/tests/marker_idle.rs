//! What a sequence that posts only the observer's marker leaves in the idle
//! history, against a desk whose idle table counts that marker as macOS and
//! Windows do.
//! Every sequence here is the production one, and so is the idle gate of the
//! click that follows. The clock moves only when the desk moves it.

use std::cell::Cell;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::super::*;
use crate::dispatch::seize::{
    begin_observed_sequence, HeartbeatMarker, IdleGateRefusal, ObservedPostRefusal,
    ObservedSequenceHooks, HID_IDLE_TABLE_LAG_MS, OBSERVER_HEARTBEAT_BOUND_MS,
};
use crate::fronting_clock::{advance, now, FakeClock};
use crate::platform::windows::input_trail::InputTrail;
use crate::platform::{
    run_hooked_fronted, FrontedDispatchHooks, FrontingRestoreHost, HookedRestore, IdleUnreadable,
    RestoreHostSource,
};

const TARGET: u32 = 200;
const PREVIOUS: u32 = 100;
const OUR_PID: i64 = 7;
/// Another program that posts input, as a mouse utility does.
const UTILITY_PID: i64 = 42;
const START_MS: u64 = 10_000;
/// How long the person had been idle when a test starts.
const IDLE_AT_START_MS: u64 = 2_000;
const FRONT_MS: u64 = 5;
const CAPTURE_MS: u64 = 20;
/// The marker's tail as it is watched: the idle table's lag, then the time an
/// event may take to reach the tap.
const TAIL_MS: u64 = HID_IDLE_TABLE_LAG_MS + OBSERVER_HEARTBEAT_BOUND_MS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// The tap sees it. The process-wide observer and the table's time since
    /// the last key, button or scroll do not count it.
    Move,
    Key,
    /// A key press while secure keyboard entry is on: only the hardware table
    /// shows it.
    SecureKey,
    /// Contact with a touch screen or pen on Windows: only the last-input time
    /// shows it.
    Touch,
}

#[derive(Clone, Copy, Debug)]
struct Input {
    at: u64,
    kind: Kind,
    pid: i64,
    /// How long it takes to reach the tap.
    delivery_ms: u64,
}

impl Input {
    fn person(at: u64, kind: Kind) -> Self {
        Self {
            at,
            kind,
            pid: 0,
            delivery_ms: 0,
        }
    }
}

/// When the person acts, relative to a moment only the sequence decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Moment {
    /// Right after the idle reading, before the tap is first drained.
    AfterIdleReading,
    /// After that drain, just before the marker.
    BeforeMarker,
    /// This long after the marker.
    AfterMarker(u64),
}

struct State {
    origin: Instant,
    frontmost: u32,
    /// The application on its way to the front, and when it arrives.
    pending: Option<(u32, u64)>,
    restores_ignored: bool,
    front_ms: u64,
    inputs: Vec<Input>,
    /// How many of `inputs` the tap has handed out.
    drained: Vec<bool>,
    script: Option<(Moment, Input)>,
    markers: Vec<u64>,
    marker_missed: bool,
    tap_enabled: bool,
    /// Since when the process-wide observer has watched without a gap.
    coverage_start_ms: Option<u64>,
    deliberate_unreadable: bool,
    /// Every wait, with whether the target was in front.
    waits: Vec<(u64, bool)>,
    cancelled: bool,
    /// The desk is a Windows desk, whose only idle table is the last-input
    /// time. This follows it as the production observer does.
    trail: Option<InputTrail>,
    /// How long the marker takes to come back through the hooks.
    echo_ms: u64,
}

#[derive(Clone)]
struct Desk(Arc<Mutex<State>>);

impl Desk {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(State {
            origin: now(),
            frontmost: PREVIOUS,
            pending: None,
            restores_ignored: false,
            front_ms: FRONT_MS,
            inputs: vec![Input::person(START_MS - IDLE_AT_START_MS, Kind::Key)],
            // From before any tap.
            drained: vec![true],
            script: None,
            markers: Vec::new(),
            marker_missed: false,
            tap_enabled: true,
            coverage_start_ms: Some(0),
            deliberate_unreadable: false,
            waits: Vec::new(),
            cancelled: false,
            trail: None,
            echo_ms: 0,
        })))
    }

    fn on_windows() -> Self {
        let desk = Self::new();
        desk.state().trail = Some(InputTrail::new(None));
        desk
    }

    /// Windows' last-input time and its clock, which move in 16 ms steps.
    fn ticks(&self) -> (Option<u32>, u32) {
        let tick = |ms: u64| u32::try_from(ms - ms % 16).unwrap();
        let at = self.now();
        let readable = !self.state().deliberate_unreadable;
        (readable.then(|| tick(at - self.hid_idle_ms())), tick(at))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    fn now(&self) -> u64 {
        let origin = self.state().origin;
        START_MS + u64::try_from(now().duration_since(origin).as_millis()).unwrap()
    }

    fn input(&self, input: Input) {
        let mut state = self.state();
        state.inputs.push(input);
        state.drained.push(false);
    }

    fn act(&self, moment: Moment, input: Input) {
        self.state().script = Some((moment, input));
    }

    fn play(&self, reached: Moment) {
        let script = self.state().script;
        match (script, reached) {
            (Some((moment, input)), _) if moment == reached => {
                self.state().script = None;
                self.input(Input {
                    at: self.now(),
                    ..input
                });
                assert!(advance(Duration::from_millis(1)));
            }
            (Some((Moment::AfterMarker(after), input)), Moment::AfterMarker(_)) => {
                self.state().script = None;
                self.input(Input {
                    at: self.now() + after,
                    ..input
                });
            }
            _ => {}
        }
    }

    fn front(&self) -> u32 {
        let at = self.now();
        let mut state = self.state();
        if let Some((pid, _)) = state.pending.filter(|(_, lands)| *lands <= at) {
            state.frontmost = pid;
            state.pending = None;
        }
        state.frontmost
    }

    fn since_last(&self, counts: impl Fn(&Input) -> bool) -> u64 {
        let at = self.now();
        let state = self.state();
        let last = state.inputs.iter().filter(|input| input.at <= at);
        at - last
            .filter(|input| counts(input))
            .map(|i| i.at)
            .max()
            .unwrap()
    }

    /// The hardware idle table: any input, our own marker included.
    fn hid_idle_ms(&self) -> u64 {
        let person = self.since_last(|_| true);
        let at = self.now();
        let marker = self.state().markers.last().map(|marker| at - marker);
        marker.map_or(person, |marker| marker.min(person))
    }

    fn drain_tap(&self) -> Vec<SourcedInputEvent> {
        let at = self.now();
        let mut state = self.state();
        let mut events = Vec::new();
        for index in 0..state.inputs.len() {
            let input = state.inputs[index];
            if state.drained[index]
                || matches!(input.kind, Kind::SecureKey | Kind::Touch)
                || input.at + input.delivery_ms > at
            {
                continue;
            }
            state.drained[index] = true;
            events.push(SourcedInputEvent {
                source_unix_process_id: input.pid,
                detection_latency_ms: 0,
                platform_delivery_latency_ms: None,
            });
        }
        events
    }

    /// Move to `after` milliseconds past the newest marker.
    fn move_to_marker(&self, after: u64) {
        let until = self.state().markers.last().unwrap() + after;
        let left = until.checked_sub(self.now()).expect("already later");
        assert!(advance(Duration::from_millis(left)));
    }

    /// The idle gate of a pointer action now, through the production gate.
    fn click(&self, estimator: &UserIdleEstimator) -> Result<(), ObservedPostRefusal> {
        begin_observed_sequence(
            estimator,
            &mut SeizeWatcher::new(50),
            OUR_PID,
            now(),
            ObservedSequenceHooks {
                create_tap: || (),
                read_idle: || IdleReading::Milliseconds(self.hid_idle_ms()),
                // A tap opened for this click has seen nothing yet.
                drain: |(): &()| Vec::new(),
                post_heartbeat: || (),
            },
        )
        .map(|_| ())
    }

    /// The click is refused as `not_idle`, on this idle time.
    fn assert_refused(&self, estimator: &UserIdleEstimator, context: &str) {
        let idle = self.hid_idle_ms();
        match self.click(estimator) {
            Err(ObservedPostRefusal::Idle(IdleGateRefusal::BelowThreshold {
                hid_idle_ms,
                user_idle_ms,
                ..
            })) => assert_eq!((hid_idle_ms, user_idle_ms), (idle, idle), "{context}"),
            other => panic!("{context}: {other:?}"),
        }
    }

    fn read(&self, estimator: &mut UserIdleEstimator) -> BracketReport {
        run_fronting_read(
            &mut self.clone(),
            estimator,
            plan(1),
            &|| self.state().cancelled,
            &mut || assert!(advance(Duration::from_millis(CAPTURE_MS))),
        )
    }
}

fn plan(units: usize) -> BracketPlan {
    BracketPlan {
        target_pid: TARGET,
        units,
        maximum_interval_ms: 300,
        maximum_seize_detection_latency_ms: 50,
    }
}

impl FrontingBracketHost for Desk {
    type Tap = ();

    fn now_ms(&mut self) -> u64 {
        self.now()
    }
    fn pause_ms(&mut self, milliseconds: u64) {
        let target_in_front = self.front() == TARGET;
        self.state().waits.push((milliseconds, target_in_front));
        assert!(advance(Duration::from_millis(milliseconds)));
    }
    fn frontmost_pid(&mut self) -> Option<u32> {
        Some(self.front())
    }
    fn front_target(&mut self, pid: u32, stopped: &dyn Fn() -> bool) -> bool {
        self.request_front_while(pid, &mut || {
            crate::dispatch::may_act(
                &crate::dispatch::OpenGate,
                || !stopped(),
                &cerebellum_core::dispatch_witness::DispatchWitness::outside_tool_calls(),
            )
            .ok()
        })
    }
    fn request_front(&mut self, pid: u32, _leave: crate::dispatch::MayAct) -> bool {
        self.return_to_previous(pid)
    }
    fn return_to_previous(&mut self, pid: u32) -> bool {
        let at = self.now();
        let mut state = self.state();
        if pid != PREVIOUS || !state.restores_ignored {
            state.pending = Some((pid, at + state.front_ms));
        }
        true
    }
    fn measured_restore_latency_ms(&mut self) -> Option<u64> {
        Some(FRONT_MS)
    }
    fn record_restore_latency_ms(&mut self, _milliseconds: u64) {}
    fn our_pid(&self) -> i64 {
        OUR_PID
    }
    fn create_tap(&mut self) -> Option<()> {
        Some(())
    }
    fn read_idle(&mut self) -> IdleReading {
        let idle = self.hid_idle_ms();
        let (last_input, _) = self.ticks();
        if let Some(trail) = &mut self.state().trail {
            *trail = InputTrail::new(last_input);
        }
        self.play(Moment::AfterIdleReading);
        IdleReading::Milliseconds(idle)
    }
    fn drain(&mut self, _tap: &()) -> Vec<SourcedInputEvent> {
        self.drain_tap()
    }
    fn post_heartbeat(&mut self) -> HeartbeatProbe {
        self.play(Moment::BeforeMarker);
        let at = self.now();
        let (last_input, tick) = self.ticks();
        if let Some(trail) = &mut self.state().trail {
            trail.before_marker(last_input, tick);
        }
        self.state().markers.push(at);
        self.play(Moment::AfterMarker(0));
        let echo_ms = self.state().echo_ms;
        assert!(advance(Duration::from_millis(echo_ms)));
        let (_, tick) = self.ticks();
        if let Some(trail) = &mut self.state().trail {
            trail.marker_seen(tick);
        }
        HeartbeatProbe {
            marker: HeartbeatMarker::new(1),
            posted_at_ms: at,
            our_pid: OUR_PID,
        }
    }
    fn observe_heartbeat(
        &mut self,
        _tap: &(),
        probe: HeartbeatProbe,
        watcher: &mut SeizeWatcher,
    ) -> HeartbeatObservation {
        for event in self.drain_tap() {
            watcher.observe_sourced_input(event, OUR_PID, 0);
        }
        if self.state().marker_missed {
            return HeartbeatObservation::Missed;
        }
        HeartbeatObservation::Seen {
            marker: probe.marker,
            source_unix_process_id: OUR_PID,
            observed_at_ms: probe.posted_at_ms,
        }
    }
    fn post_unit(&mut self, _index: usize) -> Result<UnitPosted, SequencePostFailure> {
        // Keys for one process: no session event, and nothing in the table.
        assert!(advance(Duration::from_millis(4)));
        Ok(UnitPosted {
            posts_returned: 2,
            generation_verifications: 2,
        })
    }
    fn hardware_input_snapshot(&mut self) -> Option<HardwareInputSnapshot> {
        let at = self.now();
        let state = self.state();
        Some(HardwareInputSnapshot {
            coverage_start_ms: state.coverage_start_ms?,
            last_input_ms: state
                .inputs
                .iter()
                .filter(|input| input.pid == 0 && input.kind == Kind::Key)
                .map(|input| input.at + input.delivery_ms)
                .filter(|seen| *seen <= at)
                .max(),
        })
    }
    fn marker_tail_evidence(&mut self, _tap: &()) -> Option<MarkerTailEvidence> {
        let deliberate = self.since_last(|input| input.kind != Kind::Move);
        let (last_input, tick) = self.ticks();
        let state = self.state();
        if let Some(trail) = &state.trail {
            return Some(trail.tail_evidence(state.tap_enabled, last_input, tick));
        }
        Some(MarkerTailEvidence {
            observer_live: state.tap_enabled,
            deliberate_idle: if state.deliberate_unreadable {
                IdleReading::Unreadable(IdleUnreadable::TableUnavailable)
            } else {
                IdleReading::Milliseconds(deliberate)
            },
        })
    }
}

impl FrontingPressHost for Desk {
    fn pre_read(&mut self, _step: usize) -> PressPreRead {
        PressPreRead {
            enabled: Some(false),
            frontmost: Some(self.front()),
        }
    }
    fn hold_for_badge(&mut self, _step: usize, _wait_for_arrival: bool) -> bool {
        true
    }
    fn take_fronting_lock(&mut self, _wait_ms: u64) -> bool {
        true
    }
    fn held_input_confirmed(&mut self) -> bool {
        true
    }
    fn person_changed_target(&mut self) -> Option<bool> {
        Some(false)
    }
    fn cancelled(&mut self) -> bool {
        self.state().cancelled
    }
    fn dispatch_gate_open(&mut self) -> bool {
        true
    }
    fn register_restore_obligation(
        &mut self,
        _previous: u32,
        _target: u32,
    ) -> Result<(), FrontingStop> {
        Ok(())
    }
    fn front_press_target(&mut self, pid: u32, _at: u64) -> Result<bool, FrontingStop> {
        Ok(self.front_target(pid, &|| false))
    }
    fn front_attempt_returned(&mut self) {}
    fn admit_fronted_step(&mut self, _step: usize) -> bool {
        true
    }
    fn element_enabled(&mut self, _step: usize) -> Option<bool> {
        Some(true)
    }
    fn press(&mut self, _step: usize) -> bool {
        true
    }
    fn settle(
        &mut self,
        _step: usize,
        bound_ms: u64,
        person_acted: &mut dyn FnMut(&mut Self) -> bool,
    ) -> SettleEnd {
        if person_acted(self) {
            return SettleEnd::PersonInput;
        }
        assert!(advance(Duration::from_millis(bound_ms)));
        SettleEnd::Quiet
    }
    fn claim_restore(&mut self) -> RestoreClaim {
        RestoreClaim::Run
    }
    fn finish_fronting(&mut self, _restore: RestoreStatus) {}
}

/// Run `test` on a frozen clock with a fresh desk and idle history.
fn on_desk(test: impl FnOnce(&Desk, &mut UserIdleEstimator)) {
    FakeClock::frozen().run(|| test(&Desk::new(), &mut UserIdleEstimator::new()));
}

/// The reported failure: our own fronted read, then a click 290 ms after its
/// marker, with nobody at the desk. The raw idle time is the marker's age, so
/// only a carry lets the click through.
#[test]
fn a_click_soon_after_our_own_fronted_read_passes_the_idle_gate() {
    on_desk(|desk, idle| {
        let report = desk.read(idle);
        assert_eq!((report.units_posted, &report.stop), (1, &None));
        assert_eq!(report.restore, RestoreStatus::Restored);
        desk.move_to_marker(290);
        assert_eq!(desk.hid_idle_ms(), 290);
        assert_eq!(desk.click(idle), Ok(()));
    });
}

/// Run `test` as [`on_desk`] does, on a Windows desk.
fn on_windows_desk(test: impl FnOnce(&Desk, &mut UserIdleEstimator)) {
    FakeClock::frozen().run(|| test(&Desk::on_windows(), &mut UserIdleEstimator::new()));
}

/// Windows counts our marker in its last-input time as macOS does in its idle
/// table, so our own picture of a window must not refuse the click after it.
#[test]
fn windows_click_soon_after_our_own_fronted_read_passes_the_idle_gate() {
    on_windows_desk(|desk, idle| {
        for reads in 1..=2 {
            let report = desk.read(idle);
            assert_eq!((report.units_posted, &report.stop), (1, &None));
            desk.move_to_marker(290);
            assert_eq!(desk.hid_idle_ms(), 290);
            assert_eq!(desk.click(idle), Ok(()), "after {reads} reads");
        }
    });
}

/// A person who touches the screen is seen by no hook. Their touch refuses the
/// click whenever it comes, and most of all within the marker's lag, where the
/// carry would hide it.
#[test]
fn windows_touch_leaves_no_carry_whenever_it_comes() {
    let moments = [Moment::AfterIdleReading, Moment::BeforeMarker]
        .into_iter()
        .chain([16, 17, 50, 99, 100, 101, 149, 200, 289].map(Moment::AfterMarker));
    for moment in moments {
        on_windows_desk(|desk, idle| {
            desk.act(moment, Input::person(0, Kind::Touch));
            let report = desk.read(idle);
            assert_eq!(report.stop, None, "no hook could stop the read");
            desk.move_to_marker(290);
            desk.assert_refused(idle, &format!("{moment:?}"));
        });
    }
}

/// What the Windows observer can't vouch for clears the carry.
#[test]
fn windows_gap_in_what_the_observer_knows_leaves_no_carry() {
    type Upset = fn(&Desk);
    let upsets: [(&str, Upset); 4] = [
        ("unreadable last-input time", |desk| {
            desk.state().deliberate_unreadable = true
        }),
        ("a hook that was too slow", |desk| {
            desk.state().tap_enabled = false
        }),
        // Someone could have tapped the screen while the marker was away.
        ("a marker that took 40 ms to come back", |desk| {
            desk.state().echo_ms = 40
        }),
        ("another program's move", |desk| {
            desk.act(
                Moment::AfterMarker(50),
                Input {
                    pid: UTILITY_PID,
                    ..Input::person(0, Kind::Move)
                },
            );
        }),
    ];
    for (context, upset) in upsets {
        on_windows_desk(|desk, idle| {
            desk.read(idle);
            desk.move_to_marker(290);
            upset(desk);
            desk.read(idle);
            desk.move_to_marker(290);
            desk.assert_refused(idle, context);
        });
    }
}

/// The carried idle time is the person's, not a number of our own making:
/// idle at the start plus the time since.
#[test]
fn the_carried_idle_time_is_the_persons() {
    on_desk(|desk, idle| {
        desk.read(idle);
        desk.move_to_marker(290);
        let carried = idle.user_idle(IdleReading::Milliseconds(desk.hid_idle_ms()), now());
        assert_eq!(
            carried,
            IdleReading::Milliseconds(desk.since_last(|_| true))
        );
        assert_eq!(carried, IdleReading::Milliseconds(IDLE_AT_START_MS + 290));
    });
}

/// The rest of the marker's tail is waited for once the person's application
/// is back, and at no other time.
#[test]
fn the_tail_is_waited_for_only_after_the_persons_application_is_back() {
    on_desk(|desk, idle| {
        desk.read(idle);
        desk.move_to_marker(TAIL_MS);
        let waits = desk.state().waits.clone();
        let long: Vec<_> = waits
            .iter()
            .filter(|(ms, _)| *ms > FRONTING_POLL_MS)
            .collect();
        assert_eq!(long.len(), 1, "{waits:?}");
        assert!(!long[0].1, "waited with the target in front: {waits:?}");
    });
}

/// Input between the idle reading and the marker refuses, whichever look at
/// the tap finds it, and leaves no carry, not even an earlier one.
#[test]
fn input_between_the_idle_reading_and_the_marker_leaves_no_carry() {
    for moment in [Moment::AfterIdleReading, Moment::BeforeMarker] {
        for kind in [Kind::Move, Kind::Key] {
            for pid in [0, UTILITY_PID] {
                on_desk(|desk, idle| {
                    let context = format!("{moment:?} {kind:?} from {pid}");
                    desk.read(idle);
                    desk.move_to_marker(290);
                    desk.act(
                        moment,
                        Input {
                            pid,
                            ..Input::person(0, kind)
                        },
                    );
                    let report = desk.read(idle);
                    assert!(
                        matches!(report.stop, Some(BracketStop::Aborted(_))),
                        "{context}: {report:?}"
                    );
                    assert!(advance(Duration::from_millis(290)));
                    desk.assert_refused(idle, &context);
                });
            }
        }
    }
}

/// Input inside the marker's tail refuses the click. The raw idle time cannot
/// show most of it, because the table's lag allows for a marker that young, so
/// this is what the tail is watched for. Pointer movement and another
/// program's events count as much as a key.
#[test]
fn input_within_the_markers_tail_refuses_the_click() {
    for after in [1, 12, 50, 99, 100] {
        for kind in [Kind::Move, Kind::Key] {
            for pid in [0, UTILITY_PID] {
                on_desk(|desk, idle| {
                    let context = format!("{kind:?} from {pid} at +{after}");
                    desk.act(
                        Moment::AfterMarker(after),
                        Input {
                            pid,
                            ..Input::person(0, kind)
                        },
                    );
                    desk.read(idle);
                    desk.move_to_marker(290);
                    desk.assert_refused(idle, &context);
                });
            }
        }
    }
}

/// The last look at the tap leaves an event from the very end of the lag the
/// time to arrive.
#[test]
fn input_at_the_end_of_the_lag_that_reaches_the_tap_late_refuses_the_click() {
    on_desk(|desk, idle| {
        desk.act(
            Moment::AfterMarker(99),
            Input {
                delivery_ms: 5,
                ..Input::person(0, Kind::Move)
            },
        );
        desk.read(idle);
        desk.move_to_marker(290);
        desk.assert_refused(idle, "a move at +99 delivered at +104");
    });
}

/// A person who acts after the marker's lag still refuses the click, from the
/// first millisecond after it: while the sequence still watches, and after it
/// ended with a carry, when only the raw idle time can show them.
#[test]
fn a_person_acting_after_the_markers_lag_still_refuses_the_click() {
    for after in [101, 102, 149, 151, 200, 289] {
        for kind in [Kind::Move, Kind::Key, Kind::SecureKey] {
            on_desk(|desk, idle| {
                desk.act(Moment::AfterMarker(after), Input::person(0, kind));
                desk.read(idle);
                desk.move_to_marker(290);
                desk.assert_refused(idle, &format!("{kind:?} at +{after}"));
            });
        }
    }
}

/// The same at exactly 101 ms with the carry in place, so the estimator and
/// not the tap is what refuses.
#[test]
fn a_carry_never_covers_input_past_the_markers_lag() {
    on_desk(|desk, idle| {
        desk.read(idle);
        desk.move_to_marker(290);
        assert_eq!(desk.click(idle), Ok(()), "the carry is in place");
        let at = desk.state().markers[0] + HID_IDLE_TABLE_LAG_MS + 1;
        desk.input(Input::person(at, Kind::Move));
        desk.assert_refused(idle, "a move at +101 the tap never reported");
    });
}

/// Event taps receive no keys during secure keyboard entry, so the hardware
/// table's own time since the last key decides, and an unreadable one clears.
#[test]
fn a_key_no_tap_can_see_or_an_unreadable_table_leaves_no_carry() {
    for (moment, unreadable) in [
        (Some(Moment::AfterIdleReading), false),
        (Some(Moment::BeforeMarker), false),
        (Some(Moment::AfterMarker(50)), false),
        (None, true),
    ] {
        on_desk(|desk, idle| {
            if let Some(moment) = moment {
                desk.act(moment, Input::person(0, Kind::SecureKey));
            }
            desk.state().deliberate_unreadable = unreadable;
            let report = desk.read(idle);
            assert_eq!(report.stop, None, "no tap could stop the read");
            desk.move_to_marker(290);
            desk.assert_refused(idle, &format!("{moment:?}, unreadable {unreadable}"));
        });
    }
}

/// A marker the tap did not show refuses the sequence and leaves no carry,
/// and so does a tap that was disabled before the tail was over.
#[test]
fn a_missed_marker_or_a_dead_tap_leaves_no_carry() {
    on_desk(|desk, idle| {
        desk.read(idle);
        desk.move_to_marker(290);
        desk.state().marker_missed = true;
        let report = desk.read(idle);
        assert!(matches!(report.stop, Some(BracketStop::Aborted(_))));
        desk.move_to_marker(290);
        desk.assert_refused(idle, "missed marker");
    });
    on_desk(|desk, idle| {
        desk.state().tap_enabled = false;
        desk.read(idle);
        desk.move_to_marker(290);
        desk.assert_refused(idle, "disabled tap");
    });
}

/// The process-wide observer must have watched since the idle reading.
#[test]
fn a_gap_in_the_process_wide_watch_leaves_no_carry() {
    for (coverage, carried) in [
        (Some(START_MS), true),
        (Some(START_MS + 1), false),
        (None, false),
    ] {
        on_desk(|desk, idle| {
            desk.state().coverage_start_ms = coverage;
            desk.read(idle);
            desk.move_to_marker(290);
            if carried {
                assert_eq!(desk.click(idle), Ok(()));
            } else {
                desk.assert_refused(idle, &format!("coverage from {coverage:?}"));
            }
        });
    }
}

/// Two sequences in a row: the second starts on the first one's carry and
/// leaves its own.
#[test]
fn two_sequences_in_a_row_carry_on() {
    on_desk(|desk, idle| {
        desk.read(idle);
        desk.move_to_marker(290);
        let report = desk.read(idle);
        assert_eq!((report.units_posted, &report.stop), (1, &None));
        desk.move_to_marker(290);
        assert_eq!(desk.click(idle), Ok(()));
        assert_eq!(
            idle.user_idle(IdleReading::Milliseconds(290), now()),
            IdleReading::Milliseconds(IDLE_AT_START_MS + 580)
        );
    });
}

/// Keystrokes go to one process and never into the session, so a key sequence
/// leaves the marker's carry too, long text over several fronts included.
#[test]
fn a_key_sequence_in_the_bracket_leaves_the_markers_carry() {
    for units in [3, 200] {
        on_desk(|desk, idle| {
            let report = run_fronting_bracket(&mut desk.clone(), idle, plan(units), &|| false);
            assert_eq!((report.units_posted, &report.stop), (units, &None));
            assert_eq!(report.chunks > 1, units > 100);
            assert!(advance(Duration::from_millis(290)));
            assert!(desk.hid_idle_ms() >= 290);
            let carried = idle.user_idle(IdleReading::Milliseconds(desk.hid_idle_ms()), now());
            assert_eq!(
                carried,
                IdleReading::Milliseconds(desk.since_last(|_| true)),
                "{units} units"
            );
        });
    }
}

fn press(desk: &Desk, idle: &mut UserIdleEstimator) -> PressFrontingReport {
    run_fronting_press(
        &mut desk.clone(),
        idle,
        PressPlan {
            target_pid: TARGET,
            steps: 1,
            settle_bound_ms: 30,
            maximum_seize_detection_latency_ms: 50,
        },
    )
}

/// A fronted press leaves the marker's carry, and none when the person acted
/// during it, when it was cancelled after its marker, or when the marker was
/// missed.
#[test]
fn a_fronted_press_leaves_the_markers_carry_only_when_nobody_acted() {
    on_desk(|desk, idle| {
        let report = press(desk, idle);
        assert_eq!((report.steps_pressed, report.stop), (1, None));
        assert_eq!(report.restore, RestoreStatus::Restored);
        desk.move_to_marker(290);
        assert_eq!(desk.click(idle), Ok(()));
    });
    type Upset = fn(&Desk);
    let upsets: [(&str, Upset); 4] = [
        ("a move at +50", |desk| {
            desk.act(Moment::AfterMarker(50), Input::person(0, Kind::Move));
        }),
        ("a move at +101", |desk| {
            desk.act(Moment::AfterMarker(101), Input::person(0, Kind::Move));
        }),
        ("cancelled", |desk| desk.state().cancelled = true),
        ("missed marker", |desk| desk.state().marker_missed = true),
    ];
    for (context, upset) in upsets {
        on_desk(|desk, idle| {
            press(desk, idle);
            desk.move_to_marker(290);
            upset(desk);
            press(desk, idle);
            desk.move_to_marker(290);
            desk.assert_refused(idle, context);
        });
    }
}

/// A sequence that was stopped, or whose restore was not confirmed, leaves
/// only the raw reading, and waits for nothing to find that out.
#[test]
fn a_stopped_or_unrestored_sequence_clears_the_carry_without_waiting() {
    on_desk(|desk, idle| {
        desk.read(idle);
        desk.move_to_marker(290);
        desk.state().cancelled = true;
        let report = desk.read(idle);
        assert_eq!(report.stop, Some(BracketStop::Cancelled));
        assert_eq!(desk.hid_idle_ms(), 0, "a cancelled read waited");
        desk.move_to_marker(290);
        desk.assert_refused(idle, "cancelled");
    });
    on_desk(|desk, idle| {
        desk.state().restores_ignored = true;
        let report = desk.read(idle);
        assert_eq!(report.stop, None);
        assert!(matches!(report.restore, RestoreStatus::Failed { .. }));
        assert!(desk
            .state()
            .waits
            .iter()
            .all(|(ms, _)| *ms <= FRONTING_POLL_MS));
        desk.move_to_marker(400);
        desk.assert_refused(idle, "not restored");
    });
}

/// A carry another sequence recorded for a later post stays: the next idle
/// reading sees that post, not this marker.
#[test]
fn an_older_marker_does_not_replace_a_later_carry() {
    on_desk(|desk, idle| {
        let mut watcher = SeizeWatcher::new(50);
        let (_, _, first) =
            begin_marker_sequence(&mut desk.clone(), &mut watcher, |hid, _| hid).unwrap();
        assert!(advance(Duration::from_millis(200)));
        let later = now();
        idle.sequence_finished(
            later,
            IdleReading::Milliseconds(IDLE_AT_START_MS),
            Duration::from_millis(200),
        );
        let marked = finish_marker_sequence(
            &mut desk.clone(),
            &(),
            first,
            MarkerSequenceEnd::PersonInFront,
        );
        assert_eq!(marked, MarkerOutcome::Carry(first));
        idle.apply_marker(marked);
        assert!(advance(Duration::from_millis(290)));
        assert_eq!(
            idle.user_idle(IdleReading::Milliseconds(290), now()),
            IdleReading::Milliseconds(IDLE_AT_START_MS + 490)
        );
    });
}

struct Restorer(Desk);

impl FrontingRestoreHost for Restorer {
    fn now_ms(&mut self) -> u64 {
        self.0.now()
    }
    fn pause_ms(&mut self, milliseconds: u64) {
        assert!(advance(Duration::from_millis(milliseconds)));
    }
    fn frontmost_pid(&mut self) -> Option<u32> {
        Some(self.0.front())
    }
    fn request_front(&mut self, pid: u32) -> bool {
        self.0.state().frontmost = pid;
        true
    }
    fn hardware_input_snapshot(&mut self) -> Option<HardwareInputSnapshot> {
        FrontingBracketHost::hardware_input_snapshot(&mut self.0)
    }
}

impl RestoreHostSource for Desk {
    fn restore_host(&self) -> Box<dyn FrontingRestoreHost> {
        Box::new(Restorer(self.clone()))
    }
}

struct Hooks(Desk);

impl FrontedDispatchHooks for Hooks {
    fn register(
        &mut self,
        _previous: u32,
        _target: u32,
        _host: Box<dyn FrontingRestoreHost>,
        _gate: &Arc<CutoffGate>,
    ) -> bool {
        true
    }
    fn front_permission(&self) -> Option<crate::dispatch::MayAct> {
        crate::dispatch::may_act(
            &crate::dispatch::OpenGate,
            || true,
            &cerebellum_core::dispatch_witness::DispatchWitness::outside_tool_calls(),
        )
        .ok()
    }
    fn begin_front_attempt(
        &mut self,
        _at: u64,
        leave: crate::dispatch::MayAct,
    ) -> Option<crate::dispatch::MayAct> {
        Some(leave)
    }
    fn front_attempt_returned(&mut self) {}
    fn decide_restore(&mut self) -> HookedRestore {
        self.0.state().frontmost = PREVIOUS;
        HookedRestore {
            restore: RestoreStatus::Restored,
            person_input_during_fronting: false,
            input_coverage_unavailable: false,
            restore_ms: Some(0),
        }
    }
    fn forgo_restore(&mut self) {}
    fn restore_reserve_ms(&self) -> Option<u64> {
        Some(40)
    }
    fn finished(&mut self, _outcome: &BracketOutcome) {}
}

/// The module fronts its reads and shortcuts through the hooked host, which
/// must pass the desk's evidence on. The wait for the tail comes after the
/// front ended, so it does not count as a front that reached its cutoff.
#[test]
fn a_hooked_read_and_shortcut_leave_the_markers_carry() {
    for picture in [true, false] {
        on_desk(|desk, idle| {
            let captured = Cell::new(false);
            let mut capture = || captured.set(true);
            let outcome = run_hooked_fronted(
                &mut desk.clone(),
                idle,
                BracketPlan {
                    // Shorter than the tail, so a wait counted against it
                    // would run past the cutoff.
                    maximum_interval_ms: 100,
                    ..plan(1)
                },
                &|| false,
                &mut Hooks(desk.clone()),
                picture.then_some(&mut capture as &mut dyn FnMut()),
            );
            assert_eq!(outcome.report.stop, None);
            assert!(!outcome.report.restore_started_by_cutoff);
            assert_eq!(captured.get(), picture);
            desk.move_to_marker(290);
            assert_eq!(desk.click(idle), Ok(()), "picture {picture}");
        });
    }
}
