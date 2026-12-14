//! One epoch's observation, post serialization and window identity records.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cerebellum_linux::x11::{
    self, ButtonCapture, Connection, Error, InputDevices, InputDrainError, InputReading,
    KeyboardMap, ProvenX11Server, RawInput,
};

use crate::dispatch::UserIdleEstimator;
use crate::platform::{IdleReading, IdleUnreadable, InputObserverLiveness, ProcessGrant};

use super::kernel_generation;

pub mod bracket;
pub mod keyboard;
pub(super) mod late_release;
pub use late_release::late_release_seats_kept;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod restore_fixture;

const MAX_ANCESTORS: usize = 64;

pub const UNAVAILABLE: &str = "observer_unavailable";
pub const PERSON: &str = "human_or_ambiguous_input";
pub const FOCUS: &str = "focus_changed";

enum ObservationFailure {
    Deadline,
    Unavailable,
    /// The pointer release's exact echo came only after the drain that
    /// follows the post, with nothing else in between. The seat stays
    /// live, but the release is still unverified.
    LateRelease,
}

pub struct Seat {
    lane: Arc<AtomicBool>,
    pub idle: Arc<Mutex<UserIdleEstimator>>,
    observer: Mutex<Observer>,
    typing_costs: Mutex<bracket::TypingCosts>,
    live: AtomicBool,
    /// The window manager's `_NET_SUPPORTING_WM_CHECK` window and the PID
    /// XRes gave for it, so the PID is looked up once per window manager.
    window_manager: Mutex<Option<(u32, Option<u32>)>>,
    #[cfg(feature = "test-support")]
    restore_probe: restore_fixture::Probe,
    pub connection: Connection,
}

impl Seat {
    pub fn open_proven(server: &ProvenX11Server) -> Result<Self, Error> {
        let _operation = x11::operation_scope();
        let connection = Connection::open_proven(server)?;
        let observer = Observer {
            devices: connection.begin_input_observation()?,
            opened: Instant::now(),
            last_input: None,
            next_window: 0,
            watches: HashMap::new(),
            map_change: 0,
            group_change: 0,
            last_group: connection.keyboard_state()?.group,
            inputs: 0,
            focus_watch: None,
            focus_changes: 0,
            focus_order: 0,
            active_changes: ActiveChanges::default(),
        };
        if !observer.devices.has_physical_slave || !connection.xtest_available() {
            return Err(Error::Unreadable);
        }
        let seat = Self {
            connection,
            observer: Mutex::new(observer),
            typing_costs: Mutex::default(),
            lane: Arc::new(AtomicBool::new(false)),
            idle: Arc::new(Mutex::new(UserIdleEstimator::default())),
            live: AtomicBool::new(true),
            window_manager: Mutex::default(),
            #[cfg(feature = "test-support")]
            restore_probe: restore_fixture::Probe::default(),
        };
        seat.marker().map_err(|_| Error::Unreadable)?;
        Ok(seat)
    }

    pub fn is_live(&self) -> bool {
        self.live.load(Ordering::Acquire) && !self.connection.is_disconnected()
    }

    pub fn liveness(&self) -> InputObserverLiveness {
        let live = self.is_live();
        InputObserverLiveness {
            session_tap_live: live,
            raw_hid_live: live,
            self_echo_filter_live: live,
        }
    }

    pub fn take(&self, stopped: &dyn Fn() -> bool) -> Result<SeatGuard, &'static str> {
        loop {
            if stopped() {
                return Err("cancelled");
            }
            if !self.is_live() {
                return Err(UNAVAILABLE);
            }
            if let Some(guard) = self.try_take() {
                return Ok(guard);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn try_take(&self) -> Option<SeatGuard> {
        self.lane
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| SeatGuard(self.lane.clone()))
    }

    fn consume(
        &self,
        observer: &mut Observer,
        echo: Option<Echo>,
        pivot_map: Option<&KeyboardMap>,
    ) -> Result<bool, &'static str> {
        self.consume_observation(observer, echo, pivot_map)
            .map(|observation| observation.pivoted)
            .map_err(|_| UNAVAILABLE)
    }

    fn consume_observation(
        &self,
        observer: &mut Observer,
        echo: Option<Echo>,
        pivot_map: Option<&KeyboardMap>,
    ) -> Result<Observation, ObservationFailure> {
        if !self.is_live() {
            return Err(ObservationFailure::Unavailable);
        }
        let drained = desk_step!(
            "keyboard/pointer observer",
            "drain X input and focus events",
            self.connection.drain_input_with_deadline()
        );
        self.settle_observation(observer, drained, echo, pivot_map)
    }

    /// Apply one drain's readings to the observer and check them against
    /// the pending echo. A drain without that echo retires the seat.
    fn settle_observation(
        &self,
        observer: &mut Observer,
        drained: Result<Vec<InputReading>, InputDrainError>,
        echo: Option<Echo>,
        pivot_map: Option<&KeyboardMap>,
    ) -> Result<Observation, ObservationFailure> {
        let result = drained.and_then(|readings| {
            let button_time = echo.and_then(|echo| match echo.raw {
                RawInput::Button(..) => readings.iter().find_map(|reading| match *reading {
                    InputReading::Raw(source, input, time)
                        if source == observer.devices.pointer && input == echo.raw =>
                    {
                        Some(time)
                    }
                    _ => None,
                }),
                _ => None,
            });
            let caught_release =
                echo.is_some_and(|echo| echo.caught_release(&readings, button_time));
            observer
                .observe(readings, echo, |master| {
                    pivot_map.is_some_and(|map| {
                        self.connection.keyboard_device_map_matches(master, map) == Ok(true)
                    })
                })
                .map(|pivoted| Observation {
                    pivoted,
                    button_time,
                    caught_release,
                    catcher: echo.and_then(|echo| echo.release_catcher),
                })
                .map_err(InputDrainError::Wire)
        });
        match result {
            Ok(observation) => Ok(observation),
            // A stalled sync reply did not drain events. Refuse an unverified
            // post, but keep the stream; a later drain treats any late echo
            // as other input rather than crediting it to a different post.
            Err(InputDrainError::SyncDeadline) => Err(ObservationFailure::Deadline),
            Err(_) => {
                self.retire(observer);
                Err(ObservationFailure::Unavailable)
            }
        }
    }

    /// Stop trusting this seat's observer: its stream may have lost events.
    fn retire(&self, observer: &mut Observer) {
        observer.watches.clear();
        self.live.store(false, Ordering::Release);
    }

    pub fn sample(&self) -> Result<Sample, &'static str> {
        self.take_sample().map_err(|_| UNAVAILABLE)
    }

    fn watch_keyboard_focus(&self, window: u32) -> Result<u64, &'static str> {
        let mut observer = self.observer.lock().map_err(|_| UNAVAILABLE)?;
        self.consume(&mut observer, None, None)?;
        observer.focus_watch = Some(window);
        self.connection
            .watch_keyboard_focus(window)
            .map_err(|error| match error {
                Error::Connection => UNAVAILABLE,
                _ => FOCUS,
            })?;
        // Do not drain after subscribing: those events belong to the history,
        // even if the first input-focus sample has not yet been taken.
        Ok(observer.focus_changes)
    }

    /// A changed count refuses the step, but it is not evidence of person
    /// input or of a real focus move: it counts every FocusIn/FocusOut and
    /// `_NET_ACTIVE_WINDOW` notification, including rewrites of the same
    /// value, and cannot tell who caused them.
    fn require_unchanged_focus(&self, since: u64) -> Result<(), &'static str> {
        let mut observer = self.observer.lock().map_err(|_| UNAVAILABLE)?;
        self.consume(&mut observer, None, None)?;
        #[cfg(feature = "desk-probe")]
        if observer.focus_changes != since {
            cerebellum_linux::desk_trace::note(
                "X11 focus watch",
                "focus generation mismatch",
                format_args!("expected={since} observed={}", observer.focus_changes),
            );
        }
        (observer.focus_changes == since).then_some(()).ok_or(FOCUS)
    }

    pub(super) fn sample_before(&self, deadline: Instant) -> Result<Option<Sample>, &'static str> {
        match self.take_sample() {
            Ok(sample) => Ok(Some(sample)),
            Err(ObservationFailure::Deadline) if Instant::now() >= deadline => Ok(None),
            Err(_) => Err(UNAVAILABLE),
        }
    }

    fn take_sample(&self) -> Result<Sample, ObservationFailure> {
        let _observe = x11::operation_scope();
        let mut observer = self
            .observer
            .lock()
            .map_err(|_| ObservationFailure::Unavailable)?;
        self.consume_observation(&mut observer, None, None)?;
        Ok(observer.sample())
    }

    pub fn keyboards(&self) -> Result<(u16, u16), &'static str> {
        let devices = self.observer.lock().map_err(|_| UNAVAILABLE)?.devices;
        Ok((devices.keyboard, devices.keyboard_master))
    }

    pub(super) fn keys_confirmed_up(&self, keys: &[u8]) -> bool {
        self.keyboards()
            .is_ok_and(|(_, master)| self.connection.keys_confirmed_up(master, keys) == Ok(true))
    }

    pub fn marker(&self) -> Result<(), &'static str> {
        let _observe = x11::operation_scope();
        let mut observer = self.observer.lock().map_err(|_| UNAVAILABLE)?;
        self.consume(&mut observer, None, None)?;
        self.connection
            .post_relative_marker()
            .map_err(|_| UNAVAILABLE)?;
        self.consume(
            &mut observer,
            Some(Echo::exact(RawInput::Motion(0, 0))),
            None,
        )?;
        Ok(())
    }

    /// Keep the post receipt separate from its evidence so an unverified
    /// down post still gets a paired release. `last_check` runs while the
    /// observer is held, immediately before the XTEST request; when it
    /// refuses, nothing is sent.
    pub(super) fn post_planned_key(
        &self,
        code: u8,
        down: bool,
        map: &KeyboardMap,
        pivot: &mut KeyboardPivot,
        last_check: impl FnOnce() -> Result<(), &'static str>,
        after_post: impl FnOnce(),
    ) -> Result<KeyPost, Error> {
        #[cfg(feature = "desk-probe")]
        let queue = cerebellum_linux::desk_trace::phase("keyboard", "lock observer for next post");
        let mut observer = self.observer.lock().map_err(|_| Error::Unreadable)?;
        let before = observer.sample();
        #[cfg(feature = "desk-probe")]
        drop(queue);
        #[cfg(feature = "desk-probe")]
        let sending = cerebellum_linux::desk_trace::phase(
            "keyboard",
            if down {
                "XTEST key press request"
            } else {
                "XTEST key release request"
            },
        );
        let sequence = match self.connection.post_key_after(code, down, last_check)? {
            Ok(sequence) => sequence,
            Err(x11::NotSent::Refused(reason)) => return Ok(KeyPost::Withheld(reason)),
            // The deadline passed before the write: nothing was sent.
            Err(x11::NotSent::Deadline) => return Ok(KeyPost::Withheld(UNAVAILABLE)),
        };
        #[cfg(feature = "desk-probe")]
        drop(sending);
        after_post();
        #[cfg(feature = "desk-probe")]
        let _confirmation =
            cerebellum_linux::desk_trace::phase("keyboard", "confirm XTEST echo and keyboard map");
        let echo = pivot.echo(sequence, RawInput::Key(u32::from(code), down));
        Ok(KeyPost::Sent(
            self.consume(&mut observer, Some(echo), Some(map))
                .and_then(|pivoted| {
                    pivot.confirm(before, observer.sample(), pivoted)?;
                    if !pivoted
                        && self
                            .connection
                            .keyboard_device_map_matches(observer.devices.keyboard_master, map)
                            != Ok(true)
                    {
                        return Err(keyboard::MAP);
                    }
                    Ok(())
                }),
        ))
    }

    /// Cleanup may still post a release after observation has failed, but
    /// it never accepts a keyboard pivot as part of a delivery plan.
    pub(super) fn release_key(&self, code: u8) -> Result<(), Error> {
        let mut observer = self.observer.lock().map_err(|_| Error::Unreadable)?;
        self.connection.post_key(code, false)?;
        let _ = self.consume(
            &mut observer,
            Some(Echo::exact(RawInput::Key(u32::from(code), false))),
            None,
        );
        Ok(())
    }

    pub(super) fn pointer_master(&self) -> Result<u16, &'static str> {
        Ok(self
            .observer
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .devices
            .pointer_master)
    }

    pub(super) fn pointer_buttons(&self) -> Result<Vec<u32>, &'static str> {
        self.connection
            .pointer_buttons(self.pointer_master()?)
            .map_err(|_| super::pointer::UNVERIFIABLE)
    }

    /// The running window manager's PID, by XRes, for the window its
    /// `_NET_SUPPORTING_WM_CHECK` property names. The PID is looked up once
    /// per check window: a different window (a new or restarted window
    /// manager, or a changed property) is looked up again. `None` when there
    /// is no window manager or XRes cannot name its PID.
    pub(super) fn window_manager_pid(&self) -> Option<u32> {
        let window = self.connection.wm_check_window().ok()??;
        let mut known = self.window_manager.lock().ok()?;
        match *known {
            Some((cached, pid)) if cached == window => pid,
            _ => {
                let pid = self.connection.owner_pid(window).ok().flatten();
                *known = Some((window, pid));
                pid
            }
        }
    }

    pub(super) fn post_pointer<'a>(
        &'a self,
        event: super::pointer::Event,
        inputs: u64,
        prepared: Option<x11::PreparedPointerPress<'a>>,
        debt: &mut Option<x11::PointerRelease<'a>>,
        capture: &mut Option<ButtonCapture<'_>>,
        commit: impl FnOnce() -> Result<(), &'static str>,
    ) -> Result<Result<Observation, &'static str>, &'static str> {
        use super::pointer::{Event, RELEASE_OUTCOME_UNKNOWN, UNVERIFIABLE};
        let mut observer = self.observer.lock().map_err(|_| UNAVAILABLE)?;
        self.consume(&mut observer, None, None)?;
        if observer.inputs != inputs {
            return Err(PERSON);
        }
        commit()?;
        let echo = match event {
            Event::Motion(point) => {
                self.connection
                    .post_pointer_motion(point)
                    .map_err(|_| UNVERIFIABLE)?;
                Echo::exact(RawInput::Motion(point.0.into(), point.1.into()))
            }
            Event::Button(button, true) => {
                let prepared = prepared
                    .filter(|press| press.button() == button)
                    .ok_or(UNVERIFIABLE)?;
                self.connection
                    .post_pointer_press(prepared, debt)
                    .map_err(|_| UNVERIFIABLE)?;
                Echo::exact(RawInput::Button(button.into(), true))
            }
            Event::Button(button, false) => {
                let owed = debt
                    .as_mut()
                    .filter(|owed| owed.button() == button)
                    .ok_or(UNVERIFIABLE)?;
                let catcher = self
                    .connection
                    .release_pointer_button(owed, capture)
                    .map_err(|_| RELEASE_OUTCOME_UNKNOWN)?;
                Echo {
                    release_catcher: catcher,
                    ..Echo::exact(RawInput::Button(button.into(), false))
                }
            }
        };
        let late_release = matches!(echo.raw, RawInput::Button(_, false));
        let observed = if late_release {
            // The posting cutoff (the current X11 deadline) still bounds the
            // extended drain when it comes first.
            let late_end = Instant::now() + late_release::LATE_RELEASE_DRAIN;
            let late_end = x11::current_deadline().map_or(late_end, |cutoff| late_end.min(cutoff));
            self.consume_release_observation(&mut observer, echo, late_end)
        } else {
            self.consume_observation(&mut observer, Some(echo), None)
        };
        Ok(observed.map_err(|_| UNAVAILABLE))
    }

    pub fn record(self: &Arc<Self>, id: u32) -> Result<WindowRecord, &'static str> {
        let _operation = x11::operation_scope();
        let mut observer = self.observer.lock().map_err(|_| UNAVAILABLE)?;
        self.consume(&mut observer, None, None)?;
        let stamp = if let Some(watch) = observer.watches.get_mut(&id) {
            // A new front can reuse the destruction subscription while the
            // earlier request still watches for delayed activation.
            watch.holders += 1;
            watch.stamp
        } else {
            self.connection
                .watch_destroy(id, true)
                .map_err(|_| "stale_reference")?;
            let stamp = observer.next_window;
            observer.next_window = observer.next_window.wrapping_add(1);
            observer.watches.insert(
                id,
                WindowWatch {
                    stamp,
                    holders: 1,
                    front_requests: 0,
                    focus: EndpointFocus::default(),
                },
            );
            stamp
        };
        let generation = generation_of(&self.connection, id);
        drop(observer);
        let mut record = WindowRecord {
            seat: self.clone(),
            id,
            stamp,
            binding: None,
        };
        record.binding = Some(generation?);
        record.current().then_some(record).ok_or("stale_reference")
    }
}

pub struct SeatGuard(Arc<AtomicBool>);

impl Drop for SeatGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Clone, Copy)]
struct Echo {
    raw: RawInput,
    pivot_sequence: Option<u64>,
    release_catcher: Option<u32>,
}

pub(super) struct Observation {
    pivoted: bool,
    pub button_time: Option<u32>,
    pub caught_release: bool,
    pub catcher: Option<u32>,
}

impl Echo {
    fn exact(raw: RawInput) -> Self {
        Self {
            raw,
            pivot_sequence: None,
            release_catcher: None,
        }
    }

    fn caught_release(self, readings: &[InputReading], time: Option<u32>) -> bool {
        let (Some(window), RawInput::Button(detail, false), Some(time)) =
            (self.release_catcher, self.raw, time)
        else {
            return false;
        };
        readings.contains(&InputReading::ButtonReleased {
            window,
            detail,
            time,
        })
    }
}

/// One accepted keyboard-source pivot per keyboard action, including all its posts.
#[derive(Default)]
pub(super) struct KeyboardPivot {
    accepted: bool,
}

impl KeyboardPivot {
    fn echo(&self, sequence: u64, raw: RawInput) -> Echo {
        Echo {
            raw,
            pivot_sequence: (!self.accepted).then_some(sequence),
            release_catcher: None,
        }
    }

    fn confirm(
        &mut self,
        before: Sample,
        after: Sample,
        pivoted: bool,
    ) -> Result<(), &'static str> {
        before.unchanged(after)?;
        self.accepted |= pivoted;
        Ok(())
    }
}

struct Observer {
    devices: InputDevices,
    opened: Instant,
    last_input: Option<Instant>,
    next_window: u64,
    watches: HashMap<u32, WindowWatch>,
    map_change: u64,
    group_change: u64,
    last_group: u8,
    inputs: u64,
    focus_watch: Option<u32>,
    focus_changes: u64,
    focus_order: u64,
    active_changes: ActiveChanges,
}

#[derive(Clone, Copy, Default)]
struct ActiveChanges {
    count: u64,
    last_two: [u64; 2],
}

struct WindowWatch {
    stamp: u64,
    holders: usize,
    front_requests: u64,
    focus: EndpointFocus,
}

#[derive(Clone, Copy, Default)]
struct EndpointFocus {
    entered: FocusNotices,
    left: FocusNotices,
    ambiguous: u64,
}

#[derive(Clone, Copy, Default)]
struct FocusNotices {
    count: u64,
    sequence: u64,
    order: u64,
}

impl Observer {
    fn observe(
        &mut self,
        readings: Vec<InputReading>,
        mut pending: Option<Echo>,
        mut master_matches_plan: impl FnMut(u16) -> bool,
    ) -> Result<bool, Error> {
        let mut candidate = false;
        let mut pivoted = false;
        for reading in readings {
            match reading {
                InputReading::Raw(source, event, _) => {
                    let xtest = match event {
                        RawInput::Key(..) => self.devices.keyboard,
                        RawInput::Button(..) | RawInput::Motion(..) | RawInput::OtherMotion => {
                            self.devices.pointer
                        }
                    };
                    let matches = source == xtest && pending.is_some_and(|echo| echo.raw == event);
                    if candidate {
                        // A keyboard pivot is not established until the next
                        // raw event is the exact key echo that was pending.
                        if matches {
                            pivoted = true;
                        } else {
                            self.map_change = self.map_change.wrapping_add(1);
                        }
                        candidate = false;
                    }
                    if matches {
                        pending = None;
                    } else {
                        self.inputs = self.inputs.wrapping_add(1);
                        self.last_input = Some(Instant::now());
                    }
                }
                InputReading::NewKeyboard {
                    sequence,
                    destination,
                } => {
                    // The server may describe its internal source switch
                    // as SetMap. Match the actual post sequence, master and
                    // read-back map instead of trusting that opcode label.
                    if !candidate
                        && !pivoted
                        && destination == self.devices.keyboard_master
                        && pending.is_some_and(|echo| echo.pivot_sequence == Some(sequence))
                        && master_matches_plan(destination)
                    {
                        candidate = true;
                    } else {
                        self.map_change = self.map_change.wrapping_add(1);
                    }
                }
                InputReading::Destroyed(id) => {
                    self.watches.remove(&id);
                }
                InputReading::Focus {
                    window,
                    entered,
                    direct,
                    sequence,
                } => {
                    if self.focus_watch == Some(window) {
                        self.focus_changes = self.focus_changes.wrapping_add(1);
                        #[cfg(feature = "desk-probe")]
                        cerebellum_linux::desk_trace::note(
                            "X11 focus watch",
                            "advance generation for watched focus event",
                            format_args!("xid={window:#x} generation={}", self.focus_changes),
                        );
                    }
                    if let Some(window) = self.watches.get_mut(&window) {
                        self.focus_order = self.focus_order.wrapping_add(1);
                        let focus = &mut window.focus;
                        if direct {
                            let notices = if entered {
                                &mut focus.entered
                            } else {
                                &mut focus.left
                            };
                            *notices = FocusNotices {
                                count: notices.count.wrapping_add(1),
                                sequence,
                                order: self.focus_order,
                            };
                        } else {
                            focus.ambiguous = focus.ambiguous.wrapping_add(1);
                        }
                    }
                }
                InputReading::ActiveWindowChanged(sequence) => {
                    self.active_changes.count = self.active_changes.count.wrapping_add(1);
                    self.active_changes.last_two = [self.active_changes.last_two[1], sequence];
                    self.focus_changes = self.focus_changes.wrapping_add(1);
                    #[cfg(feature = "desk-probe")]
                    cerebellum_linux::desk_trace::note(
                        "X11 focus watch",
                        "advance generation for active-window property event",
                        format_args!("generation={}", self.focus_changes),
                    );
                }
                InputReading::ActiveWindowRequested(id) => {
                    if let Some(watch) = self.watches.get_mut(&id) {
                        watch.front_requests = watch.front_requests.wrapping_add(1);
                    }
                }
                InputReading::ButtonReleased { .. } => {}
                InputReading::KeymapChanged => self.map_change = self.map_change.wrapping_add(1),
                InputReading::Group(group) if group != self.last_group => {
                    self.last_group = group;
                    self.group_change = self.group_change.wrapping_add(1);
                }
                InputReading::Group(_) => {}
            }
        }
        pending
            .is_none()
            .then_some(pivoted)
            .ok_or(Error::Unreadable)
    }
    fn sample(&self) -> Sample {
        Sample {
            opened: self.opened,
            last_input: self.last_input,
            inputs: self.inputs,
            map: (self.map_change, self.group_change),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Sample {
    pub opened: Instant,
    pub last_input: Option<Instant>,
    pub inputs: u64,
    pub map: (u64, u64),
}

impl Sample {
    pub(super) fn unchanged(self, other: Self) -> Result<(), &'static str> {
        if self.inputs != other.inputs {
            Err(PERSON)
        } else if self.map != other.map {
            Err(keyboard::MAP)
        } else {
            Ok(())
        }
    }

    pub fn idle(self) -> IdleReading {
        IdleReading::Milliseconds(
            self.last_input.unwrap_or(self.opened).elapsed().as_millis() as u64
        )
    }
}

pub fn unreadable_idle() -> IdleReading {
    IdleReading::Unreadable(IdleUnreadable::TableUnavailable)
}

pub struct WindowRecord {
    seat: Arc<Seat>,
    pub id: u32,
    stamp: u64,
    binding: Option<(u32, String)>,
}

#[derive(Clone)]
pub struct PointerPress {
    target: Arc<WindowRecord>,
    _leaf: Arc<WindowRecord>,
    pub(super) approved_client: Option<u32>,
}

impl PointerPress {
    pub fn new(target: Arc<WindowRecord>, leaf: Arc<WindowRecord>) -> Result<Self, Error> {
        let _operation = x11::operation_scope();
        if !Arc::ptr_eq(&target.seat, &leaf.seat) {
            return Err(Error::Unreadable);
        }
        let x = &target.seat.connection;
        let mask = x.resource_id_mask();
        let client_base = target.id & !mask;
        let approved_client = x
            .resource_client(target.id)
            .ok()
            .filter(|&client| mask != 0 && client == client_base);
        Ok(Self {
            target,
            _leaf: leaf,
            approved_client,
        })
    }

    pub fn release(&self, debt: &mut x11::PointerRelease<'_>) -> Result<(), Error> {
        self.release_with_capture(debt, &mut None, None)
    }

    pub(super) fn release_with_capture(
        &self,
        debt: &mut x11::PointerRelease<'_>,
        capture: &mut Option<ButtonCapture<'_>>,
        deadline: Option<Instant>,
    ) -> Result<(), Error> {
        let _operation = deadline.is_none().then(x11::operation_scope);
        let seat = &self.target.seat;
        let mut observer = seat.observer.lock().map_err(|_| Error::Unreadable)?;
        // Pair the press even when its release destination cannot be verified.
        let observe = |observer: &mut Observer, echo| {
            if deadline.is_none_or(|end| Instant::now() < end) {
                let _observe = deadline.map(x11::bracket_scope);
                let _ = seat.consume(observer, echo, None);
            }
        };
        observe(&mut observer, None);
        seat.connection.release_pointer_button(debt, capture)?;
        observe(
            &mut observer,
            Some(Echo::exact(RawInput::Button(debt.button().into(), false))),
        );
        Ok(())
    }
}

impl WindowRecord {
    pub fn current(&self) -> bool {
        self.current_incarnation() == Ok(true)
    }

    fn current_incarnation(&self) -> Result<bool, &'static str> {
        let _operation = x11::operation_scope();
        let binding = generation_of(&self.seat.connection, self.id)?;
        if self.binding.as_ref() != Some(&binding) {
            return Ok(false);
        }
        let mut observer = self.seat.observer.lock().map_err(|_| UNAVAILABLE)?;
        self.seat.consume(&mut observer, None, None)?;
        Ok(self.observed(&observer).is_some())
    }

    fn observed<'a>(&self, observer: &'a Observer) -> Option<&'a WindowWatch> {
        observer
            .watches
            .get(&self.id)
            .filter(|watch| watch.stamp == self.stamp)
    }

    fn viewable_incarnation(&self) -> Result<bool, Error> {
        let x = &self.seat.connection;
        if !x.window_viewable(self.id)? {
            return Ok(false);
        }
        let binding = x.window_generation(self.id)?;
        Ok(self.binding.as_ref() == Some(&binding))
    }

    pub fn matches(&self, grant: &ProcessGrant) -> bool {
        self.binding
            == Some((
                grant.pid,
                kernel_generation(&grant.process_generation_evidence),
            ))
    }
}

impl Drop for WindowRecord {
    fn drop(&mut self) {
        if let Ok(mut observer) = self.seat.observer.lock() {
            // Releasing this holder does not need an event drain. The stamp
            // protects newer records, and record() drains before adding one.
            if let Some(watch) = observer
                .watches
                .get_mut(&self.id)
                .filter(|watch| watch.stamp == self.stamp)
            {
                watch.holders -= 1;
                if watch.holders == 0 {
                    observer.watches.remove(&self.id);
                    let _ = self.seat.connection.watch_destroy(self.id, false);
                }
            }
        }
    }
}

fn generation_of(x: &Connection, id: u32) -> Result<(u32, String), &'static str> {
    x.window_generation(id).map_err(|_| "stale_reference")
}

pub fn target_window(
    x: &Connection,
    grant: &ProcessGrant,
) -> Result<(u32, Vec<u32>), &'static str> {
    let _operation = x11::operation_scope();
    let stack = x.client_stack().map_err(|_| FOCUS)?;
    for &id in stack.iter().rev() {
        match x.owner_pid(id) {
            Ok(Some(pid)) if pid == grant.pid => {}
            Ok(_) | Err(Error::WindowGone) => continue,
            Err(_) => return Err(FOCUS),
        }
        let facts = x.facts(id).map_err(|_| FOCUS)?;
        if !facts.input_output || facts.override_redirect {
            continue;
        }
        if !facts.viewable {
            return Err("window_not_mapped");
        }
        if generation_of(x, id)?
            != (
                grant.pid,
                kernel_generation(&grant.process_generation_evidence),
            )
        {
            return Err("stale_reference");
        }
        return Ok((id, stack));
    }
    Err("window_not_mapped")
}

/// The outcome of one planned key post.
pub(super) enum KeyPost {
    /// The last check before the request refused it: nothing was sent.
    Withheld(&'static str),
    /// XTEST accepted the request; the result is its echo and map evidence.
    Sent(Result<(), &'static str>),
}

/// Includes the window itself and the root; rejects an unreadable ancestry.
pub fn ancestors(x: &Connection, window: u32) -> Result<Vec<u32>, &'static str> {
    let mut chain = vec![window];
    let mut seen = HashSet::from([window]);
    while chain.len() < MAX_ANCESTORS {
        let last = *chain.last().expect("initial window");
        if last == x.root() {
            return Ok(chain);
        }
        let tree = x.tree(last).map_err(|_| FOCUS)?;
        if tree.root != x.root() || tree.parent == 0 || !seen.insert(tree.parent) {
            break;
        }
        chain.push(tree.parent);
    }
    Err(FOCUS)
}

pub fn active(x: &Connection, window: u32, grant: &ProcessGrant) -> Result<bool, &'static str> {
    let _operation = x11::operation_scope();
    let active = read_active_window(x, None).map_err(|_| FOCUS)?.0;
    active_from_read(x, window, grant, active)
}

// The first None must come from the X connection that receives the watcher's notifications.
fn read_active_window(
    x: &Connection,
    none_sequence: Option<&std::sync::OnceLock<u64>>,
) -> Result<(Option<u32>, u64), Error> {
    let (active, sequence) = desk_step!(
        "X11 active target",
        "read active-window XID",
        x.active_window_at()
    )?;
    if let (None, Some(latch)) = (active, none_sequence) {
        let _ = latch.set(sequence);
    }
    Ok((active, sequence))
}

fn active_from_read(
    x: &Connection,
    window: u32,
    grant: &ProcessGrant,
    active: Option<u32>,
) -> Result<bool, &'static str> {
    if active != Some(window) {
        #[cfg(feature = "desk-probe")]
        cerebellum_linux::desk_trace::note(
            "X11 active target",
            "active-window XID mismatch",
            format_args!("expected={window:#x} observed={active:#x?}"),
        );
        return Ok(false);
    }
    let focused = desk_step!(
        "X11 active target",
        "read usable input-focus XID",
        x.input_focus().ok().flatten().ok_or(FOCUS)
    )?;
    desk_step!(
        "X11 active target",
        "verify input focus is inside target",
        ancestors(x, focused).and_then(|chain| chain.contains(&window).then_some(()).ok_or(FOCUS))
    )?;
    desk_step!(
        "X11 active target",
        "verify input-focus owner generation",
        generation_of(x, focused)
            .map_err(|_| FOCUS)
            .and_then(|owner| {
                let expected = (
                    grant.pid,
                    kernel_generation(&grant.process_generation_evidence),
                );
                (owner == expected).then_some(()).ok_or(FOCUS)
            })
    )?;
    Ok(true)
}

#[cfg(test)]
mod pivot_tests {
    use super::*;

    #[test]
    #[ignore = "requires two private Xvfb displays"]
    fn observer_open_refuses_a_second_x_server() {
        use std::os::unix::fs::DirBuilderExt;
        use std::{
            fs,
            path::{Path, PathBuf},
        };

        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let directory = Scratch(PathBuf::from(format!(
            "/tmp/ck-x11-observer-{}",
            std::process::id()
        )));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory.0)
            .unwrap();
        let first = std::env::var("CK_X11_PROOF_FIRST").unwrap();
        let second = std::env::var("CK_X11_PROOF_SECOND").unwrap();
        let name = |display: &str| {
            format!(
                "X{}",
                display.strip_prefix(':').unwrap().parse::<u16>().unwrap()
            )
        };
        let sockets = Path::new("/tmp/.X11-unix");
        let path = directory.0.join(name(&first));
        fs::hard_link(sockets.join(name(&first)), &path).unwrap();
        let server = ProvenX11Server::for_fixture_at(&directory.0, &first, None).unwrap();
        assert!(Seat::open_proven(&server).unwrap().is_live());

        fs::remove_file(&path).unwrap();
        fs::hard_link(sockets.join(name(&second)), &path).unwrap();
        assert!(matches!(
            Seat::open_proven(&server),
            Err(Error::SessionUnproven)
        ));
    }

    const MASTER: u16 = 21;
    const XTEST: u16 = 47;
    const PHYSICAL: u16 = 52;
    const POST: u64 = 0x1_0123;
    const KEY: RawInput = RawInput::Key(38, true);
    const ECHO: InputReading = InputReading::Raw(XTEST, KEY, 0);
    const MAP: &[u8] = &[38, b'a', b'A', 0];

    fn observer() -> Observer {
        Observer {
            devices: InputDevices {
                keyboard: XTEST,
                keyboard_master: MASTER,
                pointer: 67,
                pointer_master: 19,
                has_physical_slave: true,
            },
            opened: Instant::now(),
            last_input: None,
            next_window: 0,
            watches: HashMap::new(),
            map_change: 0,
            group_change: 0,
            last_group: 0,
            inputs: 0,
            focus_watch: None,
            focus_changes: 0,
            focus_order: 0,
            active_changes: ActiveChanges::default(),
        }
    }

    fn notify(sequence: u64) -> InputReading {
        InputReading::NewKeyboard {
            sequence,
            destination: MASTER,
        }
    }

    fn post(
        observer: &mut Observer,
        guard: &mut KeyboardPivot,
        sequence: u64,
        readings: &[InputReading],
        readback: &[u8],
    ) -> Result<(), &'static str> {
        let before = observer.sample();
        let echo = guard.echo(sequence, KEY);
        let pivoted = observer
            .observe(readings.to_vec(), Some(echo), |destination| {
                assert_eq!(destination, MASTER);
                readback == MAP
            })
            .map_err(|_| UNAVAILABLE)?;
        guard.confirm(before, observer.sample(), pivoted)
    }

    #[test]
    fn same_low_sequence_bits_do_not_identify_our_post() {
        let mut guard = KeyboardPivot::default();
        assert_eq!(
            post(
                &mut observer(),
                &mut guard,
                POST,
                &[notify(POST & 0xffff), ECHO],
                MAP
            ),
            Err(keyboard::MAP)
        );
        assert!(!guard.accepted);
    }

    #[test]
    fn mismatched_post_pivot_map_refuses_even_with_the_exact_echo() {
        let mut guard = KeyboardPivot::default();
        assert_eq!(
            post(
                &mut observer(),
                &mut guard,
                POST,
                &[notify(POST), ECHO],
                &[38, b'z', b'A', 0]
            ),
            Err(keyboard::MAP)
        );
        assert!(!guard.accepted);
    }

    #[test]
    fn second_pivot_is_refused_even_on_a_later_own_post() {
        let mut guard = KeyboardPivot::default();
        let mut observer = observer();
        assert_eq!(
            post(&mut observer, &mut guard, POST, &[notify(POST), ECHO], MAP),
            Ok(())
        );
        assert!(guard.accepted);
        let next = POST + 3;
        assert_eq!(
            post(&mut observer, &mut guard, next, &[notify(next), ECHO], MAP),
            Err(keyboard::MAP)
        );
    }

    #[test]
    fn wrong_destination_or_duplicate_notice_or_map_notify_refuses() {
        for events in [
            vec![
                InputReading::NewKeyboard {
                    sequence: POST,
                    destination: MASTER + 1,
                },
                ECHO,
            ],
            vec![notify(POST), notify(POST), ECHO],
            vec![notify(POST), InputReading::KeymapChanged, ECHO],
            vec![ECHO, notify(POST)],
        ] {
            assert_eq!(
                post(
                    &mut observer(),
                    &mut KeyboardPivot::default(),
                    POST,
                    &events,
                    MAP
                ),
                Err(keyboard::MAP),
                "{events:?}"
            );
        }
    }

    #[test]
    fn next_raw_event_from_the_physical_keyboard_is_person_input() {
        let mut guard = KeyboardPivot::default();
        let events = [notify(POST), InputReading::Raw(PHYSICAL, KEY, 0), ECHO];
        assert_eq!(
            post(&mut observer(), &mut guard, POST, &events, MAP),
            Err(PERSON)
        );
        assert!(!guard.accepted);
    }
}
