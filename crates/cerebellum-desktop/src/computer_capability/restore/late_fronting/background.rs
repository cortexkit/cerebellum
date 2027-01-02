//! Watch an application that may activate itself in response to an addressed send.

use super::*;
use crate::computer_capability::{
    call::DesktopCall, fronting::FrontingLock, screen_lock::ScreenWatch,
};
use cerebellum_computer::dispatch::{
    hardware_input_since, restore_observed_activation, HardwareInputSnapshot, RestoreStatus,
    LATE_FRONT_POLL_MS, RESTORE_WAIT_MS,
};
use cerebellum_computer::platform::{macos::background_restore_host, ProcessGrant};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::OnceLock;
use std::time::Instant;

const WATCH_AFTER_SEND_MS: u64 = 3_000;

static ORIGIN: OnceLock<Instant> = OnceLock::new();

fn origin() -> Instant {
    // Keep the first send out of the zero bucket, which also holds input
    // observed before this clock's origin.
    *ORIGIN.get_or_init(|| Instant::now() - Duration::from_secs(1))
}

fn clock(at: Instant) -> u64 {
    u64::try_from(at.saturating_duration_since(origin()).as_millis()).unwrap_or(u64::MAX)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Process(u32, u64);

struct Target {
    process: Process,
    bundle: String,
    executable_root: Option<PathBuf>,
}

trait Desk {
    fn now(&self) -> u64;
    fn pause(&self);
    fn front(&self) -> Option<Process>;
    fn locked(&self) -> bool;
    fn input(&self) -> Option<HardwareInputSnapshot>;
    fn belongs_to(&self, front: Process, target: &Target) -> bool;
    fn bind_restore(&self, previous: Process) -> Option<Box<dyn RestoreHost>>;
}

struct MacDesk(ScreenWatch);

fn process_at(pid: u32) -> Option<Process> {
    Some(Process(
        pid,
        cerebellum_macos::process_start_time_micros(pid)?,
    ))
}

fn executable(pid: u32) -> Option<PathBuf> {
    cerebellum_macos::process_executable_path(pid)
        .ok()
        .flatten()
}

fn executable_root(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .filter(|part| {
            part.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        })
        .last()
        .map(|bundle| bundle.join("Contents"))
        .filter(|root| path.starts_with(root))
}

impl Desk for MacDesk {
    fn now(&self) -> u64 {
        clock(Instant::now())
    }

    fn pause(&self) {
        std::thread::sleep(Duration::from_millis(LATE_FRONT_POLL_MS));
    }

    fn front(&self) -> Option<Process> {
        process_at(cerebellum_macos::frontmost_process_id()?.try_into().ok()?)
    }

    fn locked(&self) -> bool {
        self.0.locked()
    }

    fn input(&self) -> Option<HardwareInputSnapshot> {
        let (covered, last) = cerebellum_macos::SessionEventTap::hardware_input_snapshot()?;
        Some(HardwareInputSnapshot::from_instants(
            origin(),
            covered,
            last,
        ))
    }

    fn belongs_to(&self, front: Process, target: &Target) -> bool {
        if front.0 == target.process.0 {
            return front == target.process;
        }
        // A helper's separate bundle ID is not a match by itself. Require
        // its executable to be inside the live grant holder's app bundle.
        target.executable_root.as_ref().is_some_and(|root| {
            process_at(target.process.0) == Some(target.process)
                && executable(front.0).is_some_and(|path| path.starts_with(root))
                && process_at(front.0) == Some(front)
        })
    }

    fn bind_restore(&self, previous: Process) -> Option<Box<dyn RestoreHost>> {
        Some(Box::new(
            crate::computer_capability::fronting::PlatformRestoreHost {
                host: background_restore_host(origin(), (previous.0, previous.1))?,
                fallback: true,
            },
        ))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::computer_capability) enum Effect {
    None = 0,
    Landed = 1,
    Restored = 2,
}

pub(super) struct State {
    target: Target,
    previous: Process,
    input_floor: u64,
    first_send: OnceLock<u64>,
    last_send: AtomicU64,
    worker: OnceLock<std::thread::Thread>,
    abandoned: AtomicBool,
    effect: AtomicU8,
}

impl State {
    pub(super) fn wake(&self) {
        if let Some(worker) = self.worker.get() {
            worker.unpark();
        }
    }

    fn close_unsent(&self) {
        self.abandoned.store(true, Ordering::Release);
        self.wake();
    }

    pub(super) fn has_bundle(&self, bundle: &str) -> bool {
        self.target.bundle.eq_ignore_ascii_case(bundle)
    }

    fn send_at(&self, at: u64) {
        self.last_send.store(at, Ordering::Release);
        if self.first_send.set(at).is_ok() {
            self.wake();
        }
    }

    fn floor(&self) -> Option<u64> {
        self.first_send.get().map(|&at| self.input_floor.min(at))
    }

    fn window_left(&self, now: u64) -> u64 {
        self.last_send
            .load(Ordering::Acquire)
            .saturating_add(WATCH_AFTER_SEND_MS)
            .saturating_sub(now)
    }
}

#[derive(Clone)]
pub(in crate::computer_capability) struct Observation(Arc<State>);

impl Observation {
    pub(in crate::computer_capability) fn effect(&self) -> Effect {
        match self.0.effect.load(Ordering::Acquire) {
            1 => Effect::Landed,
            2 => Effect::Restored,
            _ => Effect::None,
        }
    }
}

pub(in crate::computer_capability) struct Armed {
    observation: Observation,
}

impl Armed {
    pub(in crate::computer_capability) fn prepare(
        lock: &FrontingLock,
        terminal: &Arc<dyn DesktopCall>,
        screen: ScreenWatch,
        grant: &ProcessGrant,
    ) -> Option<Self> {
        if terminal.stopped() {
            return None;
        }
        let desk = MacDesk(screen);
        // Start (or read) the session observer before sending. If it only
        // starts after the event, it cannot establish coverage of that event.
        desk.input()?;
        let target = Target {
            process: Process(grant.pid, grant.process_generation_evidence.parse().ok()?),
            bundle: grant.bundle_identity.clone(),
            executable_root: executable(grant.pid).as_deref().and_then(executable_root),
        };
        let (namespace, request) = terminal.background_watch_identity();
        let (state, registered) = register(&desk, lock, target, namespace, request)?;
        // A worker can time out before its provider sends anything and still
        // hold its arm. At the reply, free a parked, unsent watch; a watch
        // that already saw a send has its own deadline and can keep going.
        let on_reply = Arc::clone(&state);
        if !terminal.publish_or_close(Box::new(move || on_reply.close_unsent())) {
            state.close_unsent();
        }
        let terminal = Arc::clone(terminal);
        Some(Self::launch(
            desk,
            lock.clone(),
            state,
            registered,
            move || terminal.background_watch_stopped(),
        ))
    }

    fn launch(
        desk: impl Desk + Send + 'static,
        lock: FrontingLock,
        state: Arc<State>,
        registered: RegisteredWatch,
        extra_stop: impl Fn() -> bool + Send + 'static,
    ) -> Self {
        let armed = Self {
            observation: Observation(Arc::clone(&state)),
        };
        start_with(
            move || {
                let registered = registered;
                let stopped = || registered.stop.load(Ordering::Acquire) != 0 || extra_stop();
                let _ = state.worker.set(std::thread::current());
                // Park until the first actual send, or until a refusal, stop
                // or panic drops the unused arm. A parked arm reads no focus.
                while !stopped() && state.first_send.get().is_none() {
                    if state.abandoned.load(Ordering::Acquire) {
                        break;
                    }
                    std::thread::park();
                }
                watch(&desk, &lock, &state, &stopped);
            },
            |job| std::thread::Builder::new().spawn(job).map(drop),
        );
        armed
    }

    pub(in crate::computer_capability) fn observation(&self) -> Observation {
        self.observation.clone()
    }

    pub(in crate::computer_capability) fn sending_ax<R>(&self, action: impl FnOnce() -> R) -> R {
        let state = Arc::clone(&self.observation.0);
        cerebellum_macos::watch_addressed_ax_send(
            move || state.send_at(clock(Instant::now())),
            action,
        )
    }

    pub(in crate::computer_capability) fn posting_keys<R>(&self, post: impl FnOnce() -> R) -> R {
        let state = Arc::clone(&self.observation.0);
        cerebellum_computer::platform::macos::watch_addressed_sends(
            move |pid| {
                if pid == state.target.process.0 {
                    state.send_at(clock(Instant::now()));
                }
            },
            post,
        )
    }
}

impl Drop for Armed {
    fn drop(&mut self) {
        self.observation.0.close_unsent();
    }
}

fn register(
    desk: &dyn Desk,
    lock: &FrontingLock,
    target: Target,
    namespace: usize,
    request: cerebellum_core::call::RequestId,
) -> Option<(Arc<State>, RegisteredWatch)> {
    let _capture = lock.try_take()?;
    let domain = lock.domain();
    if desk.locked() {
        return None;
    }
    let others: Vec<_> = WATCHES
        .lock()
        .unwrap()
        .range((domain, 0)..=(domain, u32::MAX))
        .filter_map(|(_, watch)| {
            Some((watch.background.as_ref()?.clone(), Arc::clone(&watch.stop)))
        })
        .collect();
    // Include input while capturing focus and before the send. A click into
    // the target in that gap cannot be attributed to the background action.
    let mut input_floor = desk.now();
    let front = desk.front()?;
    if front.0 == target.process.0 || desk.belongs_to(front, &target) {
        return None;
    }
    let mut previous = front;
    for (other, stop) in others {
        // A watch that has not sent anything yet cannot account for this front.
        let Some(floor) = other.floor() else { continue };
        if !desk.belongs_to(front, &other.target) {
            continue;
        }
        if stop.load(Ordering::Acquire) != 0
            || other.window_left(desk.now()) == 0
            || hardware_input_since(desk.input(), floor)
        {
            return None;
        }
        previous = other.previous;
        input_floor = input_floor.min(floor);
        break;
    }
    if previous.0 == target.process.0 || desk.front()? != front {
        return None;
    }

    let mut pending = PENDING.lock().unwrap();
    let mut watches = WATCHES.lock().unwrap();
    if watches
        .range((domain, 0)..=(domain, u32::MAX))
        .any(|(_, watch)| {
            watch
                .background
                .as_ref()
                .is_some_and(|other| other.has_bundle(&target.bundle))
        })
    {
        return None;
    }
    let generation = pending.next_generation();
    let key = (domain, target.process.0);
    let state = Arc::new(State {
        target,
        previous,
        input_floor,
        first_send: OnceLock::new(),
        last_send: AtomicU64::new(0),
        worker: OnceLock::new(),
        abandoned: AtomicBool::new(false),
        effect: AtomicU8::new(Effect::None as u8),
    });
    let registered = RegisteredWatch::insert(
        &mut watches,
        key,
        Watch {
            generation,
            previous: previous.0,
            request,
            route_namespace: namespace,
            stop: Arc::default(),
            done: Arc::default(),
            background: Some(Arc::clone(&state)),
        },
    )?;
    Some((state, registered))
}

fn watch(desk: &dyn Desk, lock: &FrontingLock, state: &State, stopped: &dyn Fn() -> bool) {
    let Some(floor) = state.floor() else { return };
    while !stopped() && state.window_left(desk.now()) > 0 && !desk.locked() {
        let Some(front) = desk.front() else { return };
        let target_front = desk.belongs_to(front, &state.target);
        if target_front {
            state.effect.store(Effect::Landed as u8, Ordering::Release);
        }
        if hardware_input_since(desk.input(), floor) || (!target_front && front != state.previous) {
            return;
        }
        if target_front {
            if let Some(_restore) = lock.try_take() {
                attempt(desk, state, front, floor, stopped);
                return;
            }
        }
        desk.pause();
    }
}

fn attempt(
    desk: &dyn Desk,
    state: &State,
    target: Process,
    floor: u64,
    stopped: &dyn Fn() -> bool,
) {
    let bound = state.window_left(desk.now()).min(RESTORE_WAIT_MS);
    let end = desk.now().saturating_add(bound);
    let requested = Cell::new(false);
    let permit = || {
        // Platform hosts use this after rechecking the recipient of the
        // restore, right at each native write, not just at the earlier
        // restore decision. An event after this read can still race an OS
        // activation: the input observer and the OS write are not atomic.
        let allowed = !desk.locked()
            && desk.front() == Some(target)
            && !hardware_input_since(desk.input(), floor)
            && !stopped()
            && desk.now() < end;
        requested.set(requested.get() || allowed);
        allowed
    };
    let _ax = cerebellum_macos::ax_budget::bound_messages_until(
        Instant::now() + Duration::from_millis(bound),
    );
    let Some(mut host) = desk.bind_restore(state.previous) else {
        return;
    };
    #[cfg(feature = "desk-probe")]
    let probe_timing = probe_timing::ProbeTiming::new(target.0);
    let mut adapter = RestoreDecisionHost {
        host: host.as_mut(),
        _target: target.0,
        write_deadline: None,
        late_permit: Some(&permit),
        #[cfg(feature = "desk-probe")]
        probe_timing: &probe_timing,
    };
    let outcome = restore_observed_activation(
        &mut adapter,
        state.previous.0,
        target.0,
        floor,
        end.saturating_sub(desk.now()),
    );
    if requested.get()
        && outcome.restore == RestoreStatus::Restored
        && desk.front() == Some(state.previous)
    {
        state
            .effect
            .store(Effect::Restored as u8, Ordering::Release);
    }
}

#[cfg(test)]
mod tests;
