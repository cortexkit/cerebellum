//! One epoch's observation, post serialization and window identity records.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cerebellum_linux::x11::{Connection, Error, InputDevices, InputReading, RawInput};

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
        expected: Option<RawInput>,
    ) -> Result<(), &'static str> {
        if !self.is_live() {
            return Err(UNAVAILABLE);
        }
        let result = self.connection.drain_input().and_then(|readings| {
            let mut pending = expected;
            for reading in readings {
                match reading {
                    InputReading::Raw(source, event) => {
                        let xtest = match event {
                            RawInput::Key(..) => observer.devices.keyboard,
                            RawInput::Button(..) | RawInput::Motion(..) => observer.devices.pointer,
                        };
                        if source == xtest && pending == Some(event) {
                            pending = None;
                        } else {
                            observer.inputs = observer.inputs.wrapping_add(1);
                            observer.last_input = Some(Instant::now());
                        }
                    }
                    InputReading::Destroyed(id) => {
                        observer.watches.remove(&id);
                    }
                    InputReading::KeymapChanged => {
                        observer.map_change = observer.map_change.wrapping_add(1)
                    }
                    InputReading::Group(group) if group != observer.last_group => {
                        observer.last_group = group;
                        observer.group_change = observer.group_change.wrapping_add(1);
                    }
                    InputReading::Group(_) => {}
                }
            }
            pending.is_none().then_some(()).ok_or(Error::Unreadable)
        });
        if result.is_err() {
            observer.watches.clear();
            self.live.store(false, Ordering::Release);
            return Err(UNAVAILABLE);
        }
        Ok(())
    }

    pub fn sample(&self) -> Result<Sample, &'static str> {
        let mut observer = self.observer.lock().map_err(|_| UNAVAILABLE)?;
        self.consume(&mut observer, None)?;
        Ok(observer.sample())
    }

    pub fn keyboard_device(&self) -> Result<u16, &'static str> {
        Ok(self
            .observer
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .devices
            .keyboard)
    }

    pub fn marker(&self) -> Result<(), &'static str> {
        let mut observer = self.observer.lock().map_err(|_| UNAVAILABLE)?;
        self.consume(&mut observer, None)?;
        self.connection
            .post_relative_marker()
            .map_err(|_| UNAVAILABLE)?;
        self.consume(&mut observer, Some(RawInput::Motion(true)))
    }

    /// A returned request and its observation are separate: a missed echo
    /// still leaves a returned down post that may need its paired release.
    pub fn post_key(&self, code: u8, down: bool) -> Result<Result<(), &'static str>, Error> {
        let mut observer = self.observer.lock().map_err(|_| Error::Unreadable)?;
        self.connection.post_key(code, down)?;
        Ok(self.consume(&mut observer, Some(RawInput::Key(u32::from(code), down))))
    }

    pub fn record(self: &Arc<Self>, id: u32) -> Result<WindowRecord, &'static str> {
        let mut observer = self.observer.lock().map_err(|_| UNAVAILABLE)?;
        self.consume(&mut observer, None)?;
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

impl WindowRecord {
    pub fn current(&self) -> bool {
        let x = &self.seat.connection;
        let binding = generation_of(x, self.id);
        let Ok(mut observer) = self.seat.observer.lock() else {
            return false;
        };
        binding.as_ref().ok() == self.binding.as_ref()
            && self.binding.is_some()
            && self.seat.consume(&mut observer, None).is_ok()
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
            if self.seat.consume(&mut observer, None).is_ok()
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
