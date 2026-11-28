//! One epoch's observation, post serialization and window identity records.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cerebellum_linux::x11::{Connection, Error, InputDevices, InputReading, KeyboardMap, RawInput};

use crate::dispatch::UserIdleEstimator;
use crate::platform::{IdleReading, IdleUnreadable, InputObserverLiveness, ProcessGrant};

use super::kernel_generation;

pub mod bracket;
pub mod keyboard;

const MAX_ANCESTORS: usize = 64;

pub const UNAVAILABLE: &str = "observer_unavailable";
pub const PERSON: &str = "human_or_ambiguous_input";
pub const FOCUS: &str = "focus_changed";

pub struct Seat {
    lane: Arc<AtomicBool>,
    pub idle: Arc<Mutex<UserIdleEstimator>>,
    observer: Mutex<Observer>,
    live: AtomicBool,
    pub connection: Connection,
}

impl Seat {
    pub fn open(display: &str, authority: Option<&Path>) -> Result<Self, Error> {
        let connection = Connection::open(display, authority)?;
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
        };
        if !observer.devices.has_physical_slave || !connection.xtest_available() {
            return Err(Error::Unreadable);
        }
        let seat = Self {
            connection,
            observer: Mutex::new(observer),
            lane: Arc::new(AtomicBool::new(false)),
            idle: Arc::new(Mutex::new(UserIdleEstimator::default())),
            live: AtomicBool::new(true),
        };
        seat.marker().map_err(|_| Error::Unreadable)?;
        Ok(seat)
    }

    pub fn is_live(&self) -> bool {
        self.live.load(Ordering::Acquire)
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
            if self
                .lane
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return Ok(SeatGuard(self.lane.clone()));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn consume(
        &self,
        observer: &mut Observer,
        echo: Option<Echo>,
        pivot_map: Option<&KeyboardMap>,
    ) -> Result<bool, &'static str> {
        if !self.is_live() {
            return Err(UNAVAILABLE);
        }
        let result = self.connection.drain_input().and_then(|readings| {
            observer.observe(readings, echo, |master| {
                pivot_map.is_some_and(|map| {
                    self.connection.keyboard_device_map_matches(master, map) == Ok(true)
                })
            })
        });
        match result {
            Ok(pivoted) => Ok(pivoted),
            Err(_) => {
                observer.watches.clear();
                self.live.store(false, Ordering::Release);
                Err(UNAVAILABLE)
            }
        }
    }

    pub fn sample(&self) -> Result<Sample, &'static str> {
        let mut observer = self.observer.lock().map_err(|_| UNAVAILABLE)?;
        self.consume(&mut observer, None, None)?;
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
    /// down post still gets a paired release.
    pub(super) fn post_planned_key(
        &self,
        code: u8,
        down: bool,
        map: &KeyboardMap,
        pivot: &mut KeyboardPivot,
    ) -> Result<Result<(), &'static str>, Error> {
        let mut observer = self.observer.lock().map_err(|_| Error::Unreadable)?;
        let before = observer.sample();
        let sequence = self.connection.post_key(code, down)?;
        let echo = pivot.echo(sequence, RawInput::Key(u32::from(code), down));
        Ok(self
            .consume(&mut observer, Some(echo), Some(map))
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
            }))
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

    pub(super) fn pointer_buttons(&self) -> Result<Vec<u32>, &'static str> {
        let master = self
            .observer
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .devices
            .pointer_master;
        self.connection
            .pointer_buttons(master)
            .map_err(|_| super::pointer::UNVERIFIABLE)
    }

    pub(super) fn post_pointer(
        &self,
        event: super::pointer::Event,
        inputs: u64,
        press: Option<&PointerPress>,
        commit: impl FnOnce() -> Result<(), &'static str>,
    ) -> Result<Result<(), &'static str>, &'static str> {
        use super::pointer::{Event, UNVERIFIABLE};
        let mut observer = self.observer.lock().map_err(|_| UNAVAILABLE)?;
        self.consume(&mut observer, None, None)?;
        if observer.inputs != inputs {
            return Err(PERSON);
        }
        commit()?;
        let mut route = ReleaseRoute::PressClient;
        let raw = match event {
            Event::Motion(point) => {
                self.connection
                    .post_pointer_motion(point)
                    .map_err(|_| UNVERIFIABLE)?;
                RawInput::Motion(point.0.into(), point.1.into())
            }
            Event::Button(button, true) => {
                self.connection
                    .post_pointer_button(button, true)
                    .map_err(|_| UNVERIFIABLE)?;
                RawInput::Button(button.into(), true)
            }
            Event::Button(button, false) => {
                route = press
                    .ok_or(UNVERIFIABLE)?
                    .post_release(&observer, button)
                    .map_err(|_| UNVERIFIABLE)?;
                RawInput::Button(button.into(), false)
            }
        };
        Ok(self
            .consume(&mut observer, Some(Echo::exact(raw)), None)
            .and(match route {
                ReleaseRoute::PressClient => Ok(()),
                ReleaseRoute::Catcher => Err(UNVERIFIABLE),
            }))
    }

    pub fn record(self: &Arc<Self>, id: u32) -> Result<WindowRecord, &'static str> {
        let mut observer = self.observer.lock().map_err(|_| UNAVAILABLE)?;
        self.consume(&mut observer, None, None)?;
        if observer.watches.contains_key(&id) {
            return Err("stale_reference");
        }
        self.connection
            .watch_destroy(id, true)
            .map_err(|_| "stale_reference")?;
        let generation = generation_of(&self.connection, id);
        let stamp = observer.next_window;
        observer.next_window = observer.next_window.wrapping_add(1);
        observer.watches.insert(id, stamp);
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
}

impl Echo {
    fn exact(raw: RawInput) -> Self {
        Self {
            raw,
            pivot_sequence: None,
        }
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
    watches: HashMap<u32, u64>,
    map_change: u64,
    group_change: u64,
    last_group: u8,
    inputs: u64,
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
                InputReading::Raw(source, event) => {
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
    leaf: Arc<WindowRecord>,
    target_client: u32,
}

enum ReleaseRoute {
    PressClient,
    Catcher,
}

impl PointerPress {
    pub fn new(target: Arc<WindowRecord>, leaf: Arc<WindowRecord>) -> Result<Self, Error> {
        if !Arc::ptr_eq(&target.seat, &leaf.seat) {
            return Err(Error::Unreadable);
        }
        let target_client = target.seat.connection.resource_client(target.id)?;
        Ok(Self {
            target,
            leaf,
            target_client,
        })
    }

    fn post_release(&self, observer: &Observer, button: u8) -> Result<ReleaseRoute, Error> {
        let x = &self.target.seat.connection;
        let watched =
            |window: &WindowRecord| observer.watches.get(&window.id) == Some(&window.stamp);
        let grab = x.grab_server()?;
        if watched(&self.leaf) && x.window_attributes(self.leaf.id).is_ok() {
            x.post_pointer_button(button, false)?;
            return Ok(ReleaseRoute::PressClient);
        }

        let (point, child) = x.root_pointer()?;
        if watched(&self.target)
            && child != 0
            && x.window_path_at(point).is_ok_and(|path| {
                path.contains(&self.target.id)
                    && path
                        .last()
                        .is_some_and(|&id| x.resource_client(id) == Ok(self.target_client))
            })
        {
            x.post_pointer_button(button, false)?;
            return Ok(ReleaseRoute::PressClient);
        }

        // The press recipient is gone and the pointer can be over another
        // client. Only a release into our own window may clear that hold.
        let catcher = grab.release_window(point)?;
        if x.root_pointer()?.1 != catcher.id() {
            return Err(Error::Unreadable);
        }
        x.post_pointer_button(button, false)?;
        Ok(ReleaseRoute::Catcher)
    }

    pub fn release(&self, button: u8) -> Result<(), Error> {
        let seat = &self.target.seat;
        let mut observer = seat.observer.lock().map_err(|_| Error::Unreadable)?;
        // Even if observation has failed, pair the press only after the
        // server grab and window checks establish a release destination.
        let _ = seat.consume(&mut observer, None, None);
        self.post_release(&observer, button)?;
        let _ = seat.consume(
            &mut observer,
            Some(Echo::exact(RawInput::Button(button.into(), false))),
            None,
        );
        Ok(())
    }
}

impl WindowRecord {
    pub fn current(&self) -> bool {
        let x = &self.seat.connection;
        let binding = generation_of(x, self.id);
        let Ok(mut observer) = self.seat.observer.lock() else {
            return false;
        };
        binding.as_ref().ok() == self.binding.as_ref()
            && self.binding.is_some()
            && self.seat.consume(&mut observer, None, None).is_ok()
            && observer.watches.get(&self.id) == Some(&self.stamp)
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
            if self.seat.consume(&mut observer, None, None).is_ok()
                && observer.watches.get(&self.id) == Some(&self.stamp)
            {
                observer.watches.remove(&self.id);
                let _ = self.seat.connection.watch_destroy(self.id, false);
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
    if x.active_window().map_err(|_| FOCUS)? != Some(window) {
        return Ok(false);
    }
    let focused = x.input_focus().ok().flatten().ok_or(FOCUS)?;
    if !ancestors(x, focused)?.contains(&window)
        || generation_of(x, focused).map_err(|_| FOCUS)?
            != (
                grant.pid,
                kernel_generation(&grant.process_generation_evidence),
            )
    {
        return Err(FOCUS);
    }
    Ok(true)
}

#[cfg(test)]
mod pivot_tests {
    use super::*;

    const MASTER: u16 = 21;
    const XTEST: u16 = 47;
    const PHYSICAL: u16 = 52;
    const POST: u64 = 0x1_0123;
    const KEY: RawInput = RawInput::Key(38, true);
    const ECHO: InputReading = InputReading::Raw(XTEST, KEY);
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
        let events = [notify(POST), InputReading::Raw(PHYSICAL, KEY), ECHO];
        assert_eq!(
            post(&mut observer(), &mut guard, POST, &events, MAP),
            Err(PERSON)
        );
        assert!(!guard.accepted);
    }
}
