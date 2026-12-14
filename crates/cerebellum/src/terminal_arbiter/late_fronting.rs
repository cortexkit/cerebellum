//! Bounded cleanup of one OS activation that outlived its action.
//! The original reply stays failed: this task can restore focus, never finish
//! or retry the refused action. The fronting lock moves here with the host.

use super::*;
use crate::computer::dispatch::FrontingBracketHost;
use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{LazyLock, Mutex};

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct WatchGeneration(u64);

struct PendingWatch {
    generation: WatchGeneration,
    previous: u32,
    request: crate::egress::RequestId,
    route_namespace: usize,
    stop: std::sync::Weak<AtomicU8>,
}

#[derive(Default)]
struct PendingWatches {
    generation: WatchGeneration,
    watches: BTreeMap<(usize, u32), PendingWatch>,
}

static PENDING: LazyLock<Mutex<PendingWatches>> = LazyLock::new(Mutex::default);

/// Capture the cutoff for stopping older watches when the call is admitted.
/// The pending registry lock orders this capture against registration for
/// both the shared and X11 live registries.
pub(crate) fn capture_watch_generation() -> WatchGeneration {
    PENDING.lock().unwrap().generation
}

/// Covers the gap between obligation registration and late-task startup.
/// Weak registry entries cannot extend the lifetime of a completed call.
pub(super) struct PendingRegistration {
    key: (usize, u32),
    generation: WatchGeneration,
    stop: Arc<AtomicU8>,
}

#[cfg(test)]
impl PendingRegistration {
    pub(super) fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire) != 0
    }
}

pub(super) fn register_pending(
    domain: usize,
    target: u32,
    previous: u32,
    namespace: usize,
    request: crate::egress::RequestId,
) -> PendingRegistration {
    let stop = Arc::new(AtomicU8::new(0));
    let key = (domain, target);
    let mut pending = PENDING.lock().unwrap();
    let generation = WatchGeneration(
        pending
            .generation
            .0
            .checked_add(1)
            .expect("watch generation exhausted"),
    );
    pending.generation = generation;
    pending.watches.insert(
        key,
        PendingWatch {
            generation,
            previous,
            request,
            route_namespace: namespace,
            stop: Arc::downgrade(&stop),
        },
    );
    PendingRegistration {
        key,
        generation,
        stop,
    }
}

impl Drop for PendingRegistration {
    fn drop(&mut self) {
        let mut registry = PENDING.lock().unwrap();
        let pending = &mut registry.watches;
        if pending
            .get(&self.key)
            .is_some_and(|watch| watch.stop.ptr_eq(&Arc::downgrade(&self.stop)))
        {
            pending.remove(&self.key);
        }
    }
}

fn request_stop(stop: &AtomicU8, reason: u8) {
    // A new call or Cancel must never be upgraded into a route-close restore.
    let _ = stop.try_update(Ordering::AcqRel, Ordering::Acquire, |old| {
        Some(if old == 1 { 1 } else { reason })
    });
}

type WatchDone = Arc<(Mutex<bool>, std::sync::Condvar)>;

struct Watch {
    generation: WatchGeneration,
    previous: u32,
    request: crate::egress::RequestId,
    route_namespace: usize,
    stop: Arc<AtomicU8>,
    done: WatchDone,
}

static WATCHES: LazyLock<Mutex<BTreeMap<(usize, u32), Watch>>> = LazyLock::new(Mutex::default);

#[cfg(target_os = "linux")]
mod x11;

#[cfg(all(test, target_os = "linux"))]
pub(crate) use x11::x11_watch_stop_for_test;

struct RegisteredWatch {
    key: (usize, u32),
    stop: Arc<AtomicU8>,
    done: WatchDone,
}

impl RegisteredWatch {
    fn try_new(
        key: (usize, u32),
        previous: u32,
        request: crate::egress::RequestId,
        route_namespace: usize,
        pending: &PendingRegistration,
    ) -> Option<Self> {
        let done = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let mut watches = WATCHES.lock().unwrap();
        let std::collections::btree_map::Entry::Vacant(slot) = watches.entry(key) else {
            // A previous watch may have released the fronting lock but not
            // yet removed its registration. Do not replace its stop token.
            return None;
        };
        let stop = Arc::clone(&pending.stop);
        slot.insert(Watch {
            generation: pending.generation,
            previous,
            request,
            route_namespace,
            stop: Arc::clone(&stop),
            done: Arc::clone(&done),
        });
        Some(Self { key, stop, done })
    }
}

impl Drop for RegisteredWatch {
    fn drop(&mut self) {
        let mut watches = WATCHES.lock().unwrap();
        if watches
            .get(&self.key)
            .is_some_and(|watch| Arc::ptr_eq(&watch.stop, &self.stop))
        {
            watches.remove(&self.key);
        }
        finish_watch(&self.done);
    }
}

fn finish_watch(done: &WatchDone) {
    *done.0.lock().unwrap() = true;
    done.1.notify_all();
}

#[cfg(test)]
pub(crate) fn cancel_late_fronting_target(domain: usize, pid: u32) -> bool {
    stop_late_fronting_target(
        domain,
        pid,
        capture_watch_generation(),
        std::time::Instant::now() + Duration::from_millis(budgets::LATE_ACTIVATION_WATCH_MS),
        || false,
    )
}

pub(crate) fn stop_late_fronting_target(
    domain: usize,
    pid: u32,
    cutoff: WatchGeneration,
    deadline: std::time::Instant,
    stopped_call: impl Fn() -> bool,
) -> bool {
    let end = deadline
        .min(std::time::Instant::now() + Duration::from_millis(budgets::LATE_ACTIVATION_WATCH_MS));
    let expired = || stopped_call() || std::time::Instant::now() >= end;
    if expired() {
        return false;
    }
    {
        let pending = PENDING.lock().unwrap();
        if expired() {
            return false;
        }
        for (&(_, target), watch) in pending.watches.range((domain, 0)..=(domain, u32::MAX)) {
            if watch.generation <= cutoff && (target == pid || watch.previous == pid) {
                if let Some(stop) = watch.stop.upgrade() {
                    request_stop(&stop, 1);
                }
            }
        }
    }
    let mut stopped = Vec::new();
    if !stop_live_for_app(domain, pid, cutoff, &mut stopped, &expired) {
        return false;
    }
    #[cfg(target_os = "linux")]
    x11::stop_for_app(domain, pid, cutoff, &mut stopped, &expired);
    // Both apps are affected by a restore. Mark every match before waiting,
    // with one shared bound; an unfinished restore closes the new call's gate.
    // Completion rules out further writes by the captured watch, not actions
    // the OS has yet to take on a previous request. X11 SendEvent acknowledges
    // server receipt, not that the window manager has acted.
    for done in stopped {
        let (lock, changed) = &*done;
        let mut finished = lock.lock().unwrap();
        while !*finished {
            if expired() {
                return false;
            }
            // Cancel and terminal stop do not signal the watch's condvar.
            let slice = end
                .saturating_duration_since(std::time::Instant::now())
                .min(Duration::from_millis(10));
            (finished, _) = changed.wait_timeout(finished, slice).unwrap();
        }
    }
    !expired()
}

fn stop_live_for_app(
    domain: usize,
    pid: u32,
    cutoff: WatchGeneration,
    stopped: &mut Vec<WatchDone>,
    expired: &dyn Fn() -> bool,
) -> bool {
    let watches = WATCHES.lock().unwrap();
    if expired() {
        return false;
    }
    for (&(_, target), watch) in watches.range((domain, 0)..=(domain, u32::MAX)) {
        if watch.generation <= cutoff && (target == pid || watch.previous == pid) {
            request_stop(&watch.stop, 1);
            stopped.push(Arc::clone(&watch.done));
        }
    }
    true
}

pub(crate) fn cancel_late_fronting_request(namespace: usize, request: crate::egress::RequestId) {
    for watch in PENDING.lock().unwrap().watches.values() {
        if watch.route_namespace == namespace && watch.request == request {
            if let Some(stop) = watch.stop.upgrade() {
                request_stop(&stop, 1);
            }
        }
    }
    for watch in WATCHES.lock().unwrap().values() {
        if watch.route_namespace == namespace && watch.request == request {
            request_stop(&watch.stop, 1);
        }
    }
    #[cfg(target_os = "linux")]
    x11::stop_matching(namespace, |id| id == request);
}

pub(crate) fn cancel_late_fronting_route(namespace: usize, channel: u16, epoch: u32) {
    for watch in PENDING.lock().unwrap().watches.values() {
        if watch.route_namespace == namespace
            && (watch.request.0, watch.request.1) == (channel, epoch)
        {
            if let Some(stop) = watch.stop.upgrade() {
                request_stop(&stop, 2);
            }
        }
    }
    for watch in WATCHES.lock().unwrap().values() {
        if watch.route_namespace == namespace
            && (watch.request.0, watch.request.1) == (channel, epoch)
        {
            request_stop(&watch.stop, 2);
        }
    }
    #[cfg(target_os = "linux")]
    x11::stop_matching(namespace, |id| (id.0, id.1) == (channel, epoch));
}

pub(crate) fn cancel_late_fronting_all(namespace: usize) {
    for watch in PENDING.lock().unwrap().watches.values() {
        if watch.route_namespace == namespace {
            if let Some(stop) = watch.stop.upgrade() {
                request_stop(&stop, 2);
            }
        }
    }
    for watch in WATCHES.lock().unwrap().values() {
        if watch.route_namespace == namespace {
            request_stop(&watch.stop, 2);
        }
    }
    #[cfg(target_os = "linux")]
    x11::stop_matching(namespace, |_| true);
}

#[cfg(all(feature = "desk-probe", target_os = "macos"))]
static LANDINGS: Mutex<Vec<(u32, u64)>> = Mutex::new(Vec::new());

#[cfg(all(feature = "desk-probe", target_os = "macos"))]
pub(crate) fn take_landings() -> Vec<(u32, u64)> {
    std::mem::take(&mut *LANDINGS.lock().unwrap())
}

#[cfg(all(feature = "desk-probe", target_os = "macos"))]
pub(super) fn note_landing(target: u32, latency: u64) {
    LANDINGS.lock().unwrap().push((target, latency));
}

pub(super) struct Delivery {
    runtime: tokio::runtime::Handle,
    flushed: crate::egress::FlushReceipt,
}

impl Delivery {
    pub(super) fn new(flushed: crate::egress::FlushReceipt) -> Self {
        Self {
            runtime: tokio::runtime::Handle::current(),
            flushed,
        }
    }
}

/// Owns the restore slot until terminal cleanup has handed it to the watch.
/// Dropping the arbiter must not leave the late host and lock in the cell.
pub(super) struct TakenRestore {
    pub(super) cell: Arc<RestoreCell>,
    terminal: Option<Arc<TerminalArbiter>>,
}

impl TakenRestore {
    pub(super) fn take(state: &mut TerminalState, terminal: &Arc<TerminalArbiter>) -> Option<Self> {
        state.restore.take().map(|cell| Self {
            cell,
            terminal: Some(Arc::clone(terminal)),
        })
    }

    pub(super) fn handoff(&mut self, delivery: Option<Delivery>) {
        if let Some(terminal) = &self.terminal {
            terminal.handoff_late_fronting(Some(&self.cell), delivery);
            self.terminal = None;
        }
    }
}

impl Drop for TakenRestore {
    fn drop(&mut self) {
        let Some(terminal) = self.terminal.take() else {
            return;
        };
        let recorder = terminal
            .late_fronting_recorder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let result = catch_unwind(AssertUnwindSafe(|| forgo_unhanded(&self.cell, recorder)));
        if let Err(payload) = result {
            discard_panic(payload);
        }
    }
}

fn forgo_unhanded(cell: &Arc<RestoreCell>, recorder: Option<LateFrontingRecorder>) {
    use crate::computer::dispatch::FrontAttemptState;
    let weak = Arc::downgrade(cell);
    let record = LateRecord::new(cell, recorder);
    let forgo_pending = move || {
        let Some(cell) = weak.upgrade() else { return };
        let (host, lock) = {
            let mut inner = cell.inner();
            if inner.pending_since.take().is_none() {
                return;
            }
            (inner.host.take(), inner.lock.take())
        };
        release_and_forgo(host, lock, &record);
    };
    let mut inner = cell.inner();
    // Close the gate before checking for held input: no new post or front can
    // start after these checks. An owner already in native code keeps the lock.
    cell.gate.end_front();
    if inner.decided.is_none()
        && inner.deciding.is_none()
        && inner.release_wait.is_none()
        && !cell.gate.input_held()
        && !matches!(
            cell.gate.attempt_state(),
            FrontAttemptState::Dispatching { .. }
        )
    {
        cell.forgo_locked(inner);
    } else if inner.decided.is_none() || inner.reads_in_flight > 0 {
        inner
            .late_start
            .get_or_insert_with(|| Box::new(forgo_pending));
    } else {
        drop(inner);
        forgo_pending();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Run {
    Watch,
    Cleanup,
}

#[derive(Clone)]
struct LateRecord {
    recorder: Option<LateFrontingRecorder>,
    target: u32,
    previous: u32,
}

type ForgoWrite = (
    LateFrontingRecorder,
    Value,
    cerebellum_computer::audit::AuditPending,
);
const FORGO_QUEUE_CAPACITY: usize = 64;
static JOURNAL_FAILURES: AtomicU64 = AtomicU64::new(0);

/// Process-lifetime count of late focus-cleanup records that could not be
/// persisted. Health exposes only the count, never journal content or logs.
pub(crate) fn late_fronting_journal_failures() -> u64 {
    JOURNAL_FAILURES.load(Ordering::Relaxed)
}

pub(crate) fn note_late_fronting_journal_failure() {
    JOURNAL_FAILURES.fetch_add(1, Ordering::Relaxed);
}

static FORGO_WRITER: LazyLock<Option<std::sync::mpsc::SyncSender<ForgoWrite>>> =
    LazyLock::new(|| start_forgo_writer().ok().map(|(sender, _)| sender));

fn start_forgo_writer() -> std::io::Result<(
    std::sync::mpsc::SyncSender<ForgoWrite>,
    std::thread::JoinHandle<()>,
)> {
    let (sender, receiver) = std::sync::mpsc::sync_channel::<ForgoWrite>(FORGO_QUEUE_CAPACITY);
    let worker = std::thread::Builder::new()
        .name("late-fronting-forgo".into())
        .spawn(crate::thread_entry::protect(move || {
            for (record, outcome, _pending) in receiver {
                if let Err(payload) = catch_unwind(AssertUnwindSafe(|| record(outcome))) {
                    discard_panic(payload);
                    note_late_fronting_journal_failure();
                }
            }
        }))?;
    Ok((sender, worker))
}

fn queue_forgo(
    sender: &std::sync::mpsc::SyncSender<ForgoWrite>,
    shutdown: &Arc<cerebellum_computer::audit::AuditShutdown>,
    record: LateFrontingRecorder,
    outcome: Value,
) -> bool {
    sender.try_send((record, outcome, shutdown.track())).is_ok()
}

impl LateRecord {
    fn new(cell: &RestoreCell, recorder: Option<LateFrontingRecorder>) -> Self {
        Self {
            recorder,
            target: cell.target_pid,
            previous: cell.previous_pid,
        }
    }

    fn write(&self, outcome: Option<Value>) {
        if let (Some(record), Some(outcome)) = (&self.recorder, outcome) {
            record(outcome);
        }
    }

    fn forgo(&self) {
        RESTORE_FORGONE.fetch_add(1, Ordering::Relaxed);
        let Some(record) = &self.recorder else { return };
        let outcome = json!({"cleanup": "restore", "target_pid": self.target,
            "previous_pid": self.previous, "restore": "failed",
            "person_input_during_fronting": false, "activation_latency_ms": null});
        // No persistence wait, even from a drop on a Tokio worker. The
        // native writer can drain the bounded queue after Tokio shuts down.
        if !FORGO_WRITER.as_ref().is_some_and(|sender| {
            queue_forgo(
                sender,
                &cerebellum_computer::audit::process_audit_shutdown(),
                Arc::clone(record),
                outcome,
            )
        }) {
            note_late_fronting_journal_failure();
        }
    }
}

fn release_and_forgo(
    host: Option<Box<dyn RestoreHost>>,
    lock: Option<FrontingLockGuard>,
    record: &LateRecord,
) {
    for result in [
        catch_unwind(AssertUnwindSafe(|| drop(host))),
        catch_unwind(AssertUnwindSafe(|| drop(lock))),
    ] {
        if let Err(payload) = result {
            discard_panic(payload);
        }
    }
    record.forgo();
}

fn start_with(
    record: LateRecord,
    job: impl FnOnce() -> Option<Value> + Send + 'static,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
) {
    let worker_record = record.clone();
    let started = spawn(Box::new(move || {
        // The job releases its host and registration before recording, even
        // on unwind. Audit persistence must not hold up the next front.
        match catch_unwind(AssertUnwindSafe(job)) {
            Ok(outcome) => worker_record.write(outcome),
            Err(payload) => {
                discard_panic(payload);
                worker_record.forgo();
            }
        }
    }));
    if started.is_err() {
        record.forgo();
    }
}

struct Prepared<F> {
    record: LateRecord,
    job: Option<F>,
}

impl<F> Prepared<F> {
    fn start(mut self, run: Run)
    where
        F: FnOnce(Run) -> Option<Value> + Send + 'static,
    {
        let job = self.job.take().expect("only a prepared watch can start");
        start_with(
            self.record.clone(),
            move || job(run),
            |work| std::thread::Builder::new().spawn(work).map(drop),
        );
    }
}

impl<F> Drop for Prepared<F> {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            // An unpolled or aborted waiter still owns its registration and
            // lock. Release both before recording the forgo.
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| drop(job))) {
                discard_panic(payload);
            }
            self.record.forgo();
        }
    }
}

fn launch(
    delivery: Option<Delivery>,
    watch_end: std::time::Instant,
    record: LateRecord,
    job: impl FnOnce(Run) -> Option<Value> + Send + 'static,
) {
    let prepared = Prepared {
        record,
        job: Some(job),
    };
    let Some(Delivery { runtime, flushed }) = delivery else {
        // A worker that finishes without choosing a reply has no flush to await.
        prepared.start(Run::Watch);
        return;
    };
    let cleanup_at = {
        // The restore owner or a picture read may finish on a native thread.
        let _entered = runtime.enter();
        tokio::time::Instant::now()
            + watch_end
                .saturating_duration_since(std::time::Instant::now())
                .saturating_sub(Duration::from_millis(
                    crate::computer::dispatch::RESTORE_WAIT_MS,
                ))
    };
    runtime.spawn(async move {
        if flushed.flushed_before_cleanup(cleanup_at).await {
            prepared.start(Run::Watch);
        } else {
            // A failed send still owes cleanup. A stalled flush also yields
            // to cleanup before the original cutoff: returning the person's
            // focus takes precedence over waiting for the reply. Both paths
            // consume the same job, so a later flush cannot restore again.
            prepared.start(Run::Cleanup);
        }
    });
}

pub(super) fn handoff(
    cell: &Arc<RestoreCell>,
    request: crate::egress::RequestId,
    domain: usize,
    route_namespace: usize,
    cause: Option<TerminalCause>,
    recorder: Option<LateFrontingRecorder>,
    delivery: Option<Delivery>,
) {
    #[cfg(target_os = "linux")]
    let is_x11 = cell.inner().x11_late_pending;
    let (host, lock, since, already_restored) = {
        let mut inner = cell.inner();
        let Some(since) = inner.pending_since.take() else {
            return;
        };
        let already_restored = std::mem::take(&mut inner.pending_restored);
        (
            inner.host.take(),
            inner.lock.take(),
            since,
            already_restored,
        )
    };
    let record = LateRecord::new(cell, recorder);
    let Some(mut host) = host else {
        release_and_forgo(None, lock, &record);
        return;
    };
    let stop = Arc::clone(&cell.pending_watch.stop);
    match cause {
        Some(TerminalCause::RouteClosed) => request_stop(&stop, 2),
        Some(TerminalCause::Cancelled) => request_stop(&stop, 1),
        _ => {}
    }
    let target = cell.target_pid;
    let previous = cell.previous_pid;
    let sampled_at = std::time::Instant::now();
    let watch_end = match catch_unwind(AssertUnwindSafe(|| host.now_ms())) {
        Ok(now) => {
            sampled_at
                + Duration::from_millis(
                    // The host rounds its elapsed clock down to milliseconds.
                    // Do not turn the fractional remainder into extra write time.
                    budgets::LATE_ACTIVATION_WATCH_MS
                        .saturating_sub(now.saturating_sub(since).saturating_add(1)),
                )
        }
        Err(payload) => {
            discard_panic(payload);
            release_and_forgo(Some(host), lock, &record);
            return;
        }
    };
    #[cfg(target_os = "linux")]
    if is_x11 {
        let restore = x11::prepare(
            host,
            lock,
            (domain, target),
            previous,
            request,
            route_namespace,
            &cell.pending_watch,
        );
        // X11 uses one bounded routine for both modes. Its saved state decides
        // whether to issue a restore or only confirm an earlier request.
        launch(delivery, watch_end, record, move |_| restore());
        return;
    }
    let Some(registered) = RegisteredWatch::try_new(
        (domain, target),
        previous,
        request,
        route_namespace,
        &cell.pending_watch,
    ) else {
        release_and_forgo(Some(host), lock, &record);
        return;
    };
    // The prepared watch owns the host and lock even while delivery is pending.
    cell.inner().watch_holds = true;
    #[cfg(all(feature = "desk-probe", target_os = "macos"))]
    let probe_timing = cell.probe_timing.clone();
    launch(delivery, watch_end, record, move |run| {
        #[cfg(windows)]
        subc_os::protect_current_thread().unwrap_or_else(|_| std::process::abort());
        let _lock = lock;
        #[cfg(target_os = "macos")]
        let _ax = cerebellum_macos::ax_budget::bound_messages_until(watch_end);
        let before_end = || std::time::Instant::now() < watch_end;
        let watch_permit = || before_end() && stop.load(Ordering::Acquire) == 0;
        let cleanup_permit = || before_end() && stop.load(Ordering::Acquire) != 1;
        let mut adapter = RestoreDecisionHost {
            host: host.as_mut(),
            _target: target,
            write_deadline: None,
            late_permit: Some(&watch_permit),
            #[cfg(all(feature = "desk-probe", target_os = "macos"))]
            probe_timing: &probe_timing,
        };
        let ended = crate::computer::dispatch::watch_late_activation_ending(
            &mut adapter,
            previous,
            target,
            since,
            budgets::LATE_ACTIVATION_WATCH_MS,
            crate::computer::dispatch::LateWatch::WholeWindow { already_restored },
            &|| run == Run::Cleanup || stop.load(Ordering::Acquire) != 0,
        );
        let (mut restore, latency, mut input) =
            (ended.restore, ended.first_landing_ms, ended.person_input);
        let mut coverage_lost = ended.coverage_lost;
        // Closing the route or cleaning up without a flush does not wait for
        // another landing. Put back a target already in front only if input
        // observation still shows the person has not used it.
        let reason = stop.load(Ordering::Acquire);
        if (reason == 2 || (run == Run::Cleanup && reason == 0))
            && adapter.frontmost_pid() == Some(target)
            && !crate::computer::dispatch::hardware_input_since(
                adapter.hardware_input_snapshot(),
                since,
            )
        {
            adapter.late_permit = Some(&cleanup_permit);
            let last = crate::computer::dispatch::watch_late_activation_ending(
                &mut adapter,
                previous,
                target,
                since,
                budgets::LATE_ACTIVATION_WATCH_MS,
                crate::computer::dispatch::LateWatch::FirstAttempt,
                &|| stop.load(Ordering::Acquire) == 1,
            );
            restore = last.restore;
            coverage_lost = last.coverage_lost;
            input |= last.person_input;
        }
        #[cfg(all(feature = "desk-probe", target_os = "macos"))]
        probe_timing.watch_finished(restore);
        // No focus operation follows these drops. Slow audit persistence must
        // not extend the fronting lock or hold up a new call on this app.
        drop(_lock);
        drop(registered);
        let status = recorded_restore(restore, coverage_lost, input);
        Some(json!({"cleanup": "restore", "target_pid": target,
            "previous_pid": previous, "restore": status,
            "person_input_during_fronting": input,
            "activation_latency_ms": latency}))
    });
}

/// The late watch record's `restore` word. A watch that left focus alone
/// because the input observer lost coverage records `skipped_coverage`,
/// distinct from `skipped_person` (observed input) and `skipped_stale`
/// (focus no longer matches the restore).
fn recorded_restore(
    restore: crate::computer::dispatch::RestoreStatus,
    coverage_lost: bool,
    person_input: bool,
) -> &'static str {
    match restore {
        crate::computer::dispatch::RestoreStatus::Restored => "restored",
        crate::computer::dispatch::RestoreStatus::SkippedPerson { .. } if coverage_lost => {
            "skipped_coverage"
        }
        crate::computer::dispatch::RestoreStatus::SkippedPerson { .. } if person_input => {
            "skipped_person"
        }
        crate::computer::dispatch::RestoreStatus::SkippedPerson { .. } => "skipped_stale",
        _ => "failed",
    }
}

#[cfg(test)]
pub(crate) struct HeldWatchForTest(RegisteredWatch);

#[cfg(test)]
impl HeldWatchForTest {
    pub(crate) fn stopped(&self) -> bool {
        self.0.stop.load(Ordering::Acquire) != 0
    }
}

#[cfg(test)]
pub(crate) fn hold_watch_for_test(domain: usize, pid: u32) -> HeldWatchForTest {
    let pending = register_pending(domain, pid, pid, domain, (0, 0, 0));
    HeldWatchForTest(
        RegisteredWatch::try_new(pending.key, pid, (0, 0, 0), domain, &pending).unwrap(),
    )
}

#[cfg(test)]
pub(crate) fn hold_pending_watch_for_test(
    domain: usize,
    target: u32,
    previous: u32,
) -> impl Fn() -> bool {
    let pending = register_pending(domain, target, previous, domain, (0, 0, target.into()));
    move || pending.stopped()
}

#[cfg(test)]
fn assert_delayed_bind_stops_only_older_watches<W>(
    domain: usize,
    promote: impl Fn(&PendingRegistration, u32) -> W,
    scan: impl FnOnce(usize, u32, WatchGeneration, &mut Vec<WatchDone>, &dyn Fn() -> bool) + Send,
) {
    let pid = 123;
    let older = register_pending(domain, 1, pid, domain, (0, 0, 1));
    let cutoff = capture_watch_generation();
    // Both watches are live when the scan runs, but only the older one was
    // pending when the call was admitted.
    let younger = register_pending(domain, 2, pid, domain, (0, 0, 2));
    let older_live = promote(&older, pid);
    let younger_live = promote(&younger, pid);
    let older_stop = Arc::clone(&older.stop);
    let younger_stop = Arc::clone(&younger.stop);
    drop((older, younger));

    let (checked, check) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let call_stopped = std::sync::atomic::AtomicBool::new(false);
    let matched = std::thread::scope(|scope| {
        let stopped = &call_stopped;
        let binder = scope.spawn(move || {
            let mut matching = Vec::new();
            scan(domain, pid, cutoff, &mut matching, &|| {
                let sampled_stop = stopped.load(Ordering::Acquire);
                checked.send(()).unwrap();
                released
                    .recv_timeout(crate::test_support::HANG_GUARD)
                    .unwrap();
                sampled_stop
            });
            matching
        });
        check.recv_timeout(crate::test_support::HANG_GUARD).unwrap();
        // The binder already sampled its gate as open under the registry
        // lock. A terminal stop now cannot retract that sample.
        call_stopped.store(true, Ordering::Release);
        release.send(()).unwrap();
        binder.join().unwrap()
    });
    assert_eq!(
        older_stop.load(Ordering::Acquire),
        1,
        "missed the older watch"
    );
    assert_eq!(
        younger_stop.load(Ordering::Acquire),
        0,
        "stopped a younger watch"
    );
    assert_eq!(matched.len(), 1, "must wait for only the older watch");
    drop((older_live, younger_live));
    assert!(*matched[0].0.lock().unwrap());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_shared_bind_stops_only_older_watches() {
        assert_delayed_bind_stops_only_older_watches(
            usize::MAX - 21,
            |pending, pid| {
                RegisteredWatch::try_new(pending.key, pid, (0, 0, 1), pending.key.0, pending)
                    .unwrap()
            },
            |domain, pid, cutoff, stopped, expired| {
                assert!(stop_live_for_app(domain, pid, cutoff, stopped, expired));
            },
        );
    }

    #[test]
    fn shutting_down_before_the_waiter_polls_records_the_prepared_watch_as_forgone() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let held = hold_watch_for_test(usize::MAX - 4, u32::MAX - 4);
        let (recorded, outcomes) = std::sync::mpsc::channel();
        let (_ack, receipt) = crate::egress::flush_receipt();
        {
            let _entered = runtime.enter();
            launch(
                Some(Delivery::new(receipt)),
                std::time::Instant::now() + Duration::from_secs(5),
                LateRecord {
                    target: u32::MAX - 4,
                    previous: 100,
                    recorder: Some(Arc::new(move |outcome| {
                        assert!(!WATCHES
                            .lock()
                            .unwrap()
                            .contains_key(&(usize::MAX - 4, u32::MAX - 4)));
                        recorded.send(outcome).unwrap();
                    })),
                },
                move |_| {
                    let _held = held;
                    panic!("a waiter that never polled must not start a watch");
                },
            );
        }
        drop(runtime);
        let outcome = outcomes
            .recv_timeout(crate::test_support::HANG_GUARD)
            .unwrap();
        assert_eq!(outcome["restore"], "failed");
        assert!(outcomes.try_recv().is_err());
    }

    #[test]
    fn late_watch_creation_failure_records_one_forgo_and_drops_registration() {
        assert_watch_failure_is_recorded((usize::MAX - 2, u32::MAX - 2), true);
    }

    #[test]
    fn late_watch_unwind_records_one_forgo_and_drops_registration() {
        assert_watch_failure_is_recorded((usize::MAX - 3, u32::MAX - 3), false);
    }

    fn assert_watch_failure_is_recorded(key: (usize, u32), refuse_creation: bool) {
        let held = hold_watch_for_test(key.0, key.1);
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ran_in_worker = Arc::clone(&ran);
        let (recorded, outcomes) = std::sync::mpsc::channel();
        let before = restore_forgone();
        start_with(
            LateRecord {
                target: key.1,
                previous: 100,
                recorder: Some(Arc::new(move |outcome| {
                    assert!(!WATCHES.lock().unwrap().contains_key(&key));
                    recorded.send(outcome).unwrap();
                })),
            },
            move || {
                let _held = held;
                ran_in_worker.store(true, Ordering::Relaxed);
                panic!("injected panic in late watch");
            },
            |work| {
                if refuse_creation {
                    return Err(std::io::ErrorKind::WouldBlock.into());
                }
                work();
                Ok(())
            },
        );
        assert_eq!(ran.load(Ordering::Relaxed), !refuse_creation);
        assert!(restore_forgone() > before);
        assert_eq!(
            outcomes
                .recv_timeout(crate::test_support::HANG_GUARD)
                .unwrap(),
            json!({"cleanup": "restore",
            "target_pid": key.1, "previous_pid": 100, "restore": "failed",
            "person_input_during_fronting": false, "activation_latency_ms": null})
        );
        assert!(outcomes.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_dropped_waiter_records_forgo_off_the_tokio_worker() {
        let caller = std::thread::current().id();
        let (recorded, outcome) = tokio::sync::oneshot::channel();
        let recorded = Mutex::new(Some(recorded));
        let prepared = Prepared {
            record: LateRecord {
                target: 201,
                previous: 100,
                recorder: Some(Arc::new(move |_| {
                    recorded
                        .lock()
                        .unwrap()
                        .take()
                        .unwrap()
                        .send(std::thread::current().id())
                        .unwrap();
                })),
            },
            job: Some(()),
        };
        drop(prepared);
        let writer = tokio::time::timeout(crate::test_support::HANG_GUARD, outcome)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(
            caller, writer,
            "the waiter ran persistence on the Tokio worker"
        );
    }

    #[test]
    fn a_queued_forgo_holds_the_audit_drain_until_forwarded() {
        let shutdown = Arc::new(cerebellum_computer::audit::AuditShutdown::default());
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let recorder: LateFrontingRecorder = Arc::new(|_| ());
        assert!(queue_forgo(
            &sender,
            &shutdown,
            recorder.clone(),
            Value::Null
        ));
        assert!(!queue_forgo(&sender, &shutdown, recorder, Value::Null));
        shutdown.stop_waiting();
        assert!(!shutdown.drain(Duration::ZERO));
        drop(receiver.try_recv().unwrap());
        assert!(shutdown.drain(Duration::ZERO));
    }

    #[test]
    fn forgo_forwarding_holds_the_audit_drain_inside_the_recorder() {
        use crate::test_support::HANG_GUARD;

        let shutdown = Arc::new(cerebellum_computer::audit::AuditShutdown::default());
        let (sender, worker) = start_forgo_writer().unwrap();
        let (entered, entered_rx) = std::sync::mpsc::channel();
        let (resume, resume_rx) = std::sync::mpsc::channel();
        let resume_rx = std::sync::Mutex::new(resume_rx);
        let recorder: LateFrontingRecorder = Arc::new(move |outcome| {
            entered.send(outcome).unwrap();
            let _ = resume_rx.lock().unwrap().recv_timeout(HANG_GUARD);
        });
        assert!(queue_forgo(&sender, &shutdown, recorder, Value::Bool(true)));
        assert_eq!(
            entered_rx.recv_timeout(HANG_GUARD).unwrap(),
            Value::Bool(true)
        );
        shutdown.stop_waiting();
        let drained_while_forwarding = shutdown.drain(Duration::ZERO);
        resume.send(()).unwrap();
        drop(sender);
        worker.join().unwrap();
        assert!(
            !drained_while_forwarding,
            "drained while the recorder was blocked"
        );
        assert!(shutdown.drain(Duration::ZERO));
    }

    #[test]
    fn late_watch_cancellation_is_scoped_to_request_route_and_fronting_domain() {
        let key = (usize::MAX, u32::MAX);
        let previous = u32::MAX - 10;
        let pending = register_pending(key.0, key.1, previous, usize::MAX, (91, 92, 93));
        let registration =
            RegisteredWatch::try_new(key, previous, (91, 92, 93), usize::MAX, &pending).unwrap();
        let stop = Arc::clone(&registration.stop);
        *registration.done.0.lock().unwrap() = true;
        drop(pending);
        cancel_late_fronting_request(0, (91, 92, 93));
        cancel_late_fronting_route(usize::MAX, 91, 0);
        assert_eq!(stop.load(Ordering::Acquire), 0);
        cancel_late_fronting_request(usize::MAX, (91, 92, 93));
        assert_eq!(stop.swap(0, Ordering::AcqRel), 1);
        cancel_late_fronting_route(usize::MAX, 91, 92);
        assert_eq!(stop.swap(0, Ordering::AcqRel), 2);
        assert!(cancel_late_fronting_target(0, u32::MAX));
        assert_eq!(stop.load(Ordering::Acquire), 0);
        assert!(cancel_late_fronting_target(usize::MAX, u32::MAX - 10));
        assert_eq!(stop.swap(0, Ordering::AcqRel), 1);
        assert!(cancel_late_fronting_target(usize::MAX, u32::MAX));
        assert_eq!(stop.load(Ordering::Acquire), 1);
        drop(registration);
        assert!(!WATCHES.lock().unwrap().contains_key(&key));
    }

    #[test]
    fn cancellation_before_task_start_is_retained_and_outranks_route_close() {
        let namespace = usize::MAX - 1;
        let key = (usize::MAX - 1, u32::MAX - 1);
        let previous = key.1 - 10;
        let pending = register_pending(key.0, key.1, previous, namespace, (41, 42, 43));
        cancel_late_fronting_request(0, (41, 42, 43));
        assert_eq!(pending.stop.load(Ordering::Acquire), 0);
        cancel_late_fronting_route(namespace, 41, 42);
        assert_eq!(pending.stop.load(Ordering::Acquire), 2);
        cancel_late_fronting_request(namespace, (41, 42, 43));
        cancel_late_fronting_route(namespace, 41, 42);
        assert_eq!(pending.stop.swap(2, Ordering::AcqRel), 1);
        assert!(cancel_late_fronting_target(key.0, previous));
        cancel_late_fronting_route(namespace, 41, 42);
        assert_eq!(pending.stop.load(Ordering::Acquire), 1);
        drop(pending);
        assert!(!PENDING.lock().unwrap().watches.contains_key(&key));
    }
}

#[cfg(test)]
mod record_tests {
    use super::*;
    use crate::computer::dispatch::RestoreStatus;

    #[test]
    fn a_watch_stopped_by_lost_coverage_is_recorded_apart_from_a_person() {
        let skipped = RestoreStatus::SkippedPerson { now_front: None };
        assert_eq!(recorded_restore(skipped, true, false), "skipped_coverage");
        assert_eq!(recorded_restore(skipped, false, true), "skipped_person");
        assert_eq!(recorded_restore(skipped, false, false), "skipped_stale");
        assert_eq!(
            recorded_restore(RestoreStatus::Restored, true, false),
            "restored"
        );
        assert_eq!(
            recorded_restore(
                RestoreStatus::Failed {
                    left_in_front: None
                },
                false,
                false,
            ),
            "failed"
        );
    }
}
