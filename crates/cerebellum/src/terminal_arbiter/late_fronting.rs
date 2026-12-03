//! Bounded cleanup of one OS activation that outlived its action's reply.
//! The original reply stays failed: this task can restore focus, never finish
//! or retry the refused action. The fronting lock moves here with the host.

use super::*;
use crate::computer::dispatch::FrontingBracketHost;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{LazyLock, Mutex};

struct PendingWatch {
    request: crate::egress::RequestId,
    route_namespace: usize,
    stop: std::sync::Weak<AtomicU8>,
}

static PENDING: LazyLock<Mutex<BTreeMap<(usize, u32), PendingWatch>>> =
    LazyLock::new(Mutex::default);

/// Covers the gap between obligation registration and late-task startup.
/// Weak registry entries cannot extend the lifetime of a completed call.
pub(super) struct PendingRegistration {
    key: (usize, u32),
    stop: Arc<AtomicU8>,
}

pub(super) fn register_pending(
    domain: usize,
    target: u32,
    namespace: usize,
    request: crate::egress::RequestId,
) -> PendingRegistration {
    let stop = Arc::new(AtomicU8::new(0));
    let key = (domain, target);
    PENDING.lock().unwrap().insert(
        key,
        PendingWatch {
            request,
            route_namespace: namespace,
            stop: Arc::downgrade(&stop),
        },
    );
    PendingRegistration { key, stop }
}

impl Drop for PendingRegistration {
    fn drop(&mut self) {
        let mut pending = PENDING.lock().unwrap();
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

#[cfg(all(test, windows))]
mod windows_restore_tests {
    use super::*;
    use crate::computer::dispatch::{self, HardwareInputSnapshot, LateWatch, RestoreStatus};
    use crate::computer::platform::{FrontingRestoreHost, RestoreInputRefusal, RestoreWriteCheck};
    use crate::computer_capability::PlatformRestoreHost;
    use cerebellum_computer::fronting_clock::{advance, FakeClock};
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;

    struct Host<'a> {
        now: u64,
        front: u32,
        fronted_read: bool,
        snapshot: HardwareInputSnapshot,
        snapshots: VecDeque<Option<HardwareInputSnapshot>>,
        stop_in_preparation: Option<&'a AtomicU8>,
        advance_in_preparation: Option<Duration>,
        input_at_write: Option<RestoreInputRefusal>,
        writes: Arc<AtomicUsize>,
    }

    impl RestoreHost for Host<'_> {
        fn windows_read_requires_quiet_restore(&self) -> bool {
            self.fronted_read
        }

        fn now_ms(&mut self) -> u64 {
            self.now
        }
        fn pause_ms(&mut self, ms: u64) {
            self.now += ms;
        }
        fn frontmost_pid(&mut self) -> Option<u32> {
            Some(self.front)
        }
        fn request_front(&mut self, pid: u32) -> bool {
            self.writes.fetch_add(1, Ordering::Relaxed);
            self.front = pid;
            true
        }
        fn request_front_while(&mut self, pid: u32, check: &mut dyn RestoreWriteCheck) -> bool {
            if let Some(stop) = self.stop_in_preparation.take() {
                request_stop(stop, 1);
            }
            if let Some(elapsed) = self.advance_in_preparation.take() {
                assert!(advance(elapsed));
                self.now += elapsed.as_millis() as u64;
            }
            if let Some(reason) = self.input_at_write.take() {
                check.input_refused(reason);
                return false;
            }
            check.permit() && self.request_front(pid)
        }
        fn hardware_input_snapshot(&mut self) -> Option<HardwareInputSnapshot> {
            self.snapshots.pop_front().unwrap_or(Some(self.snapshot))
        }
    }

    #[test]
    fn windows_confirmed_read_restore_leaves_focus_after_person_input() {
        for (index, (fronted_read, expected)) in [
            (true, RestoreStatus::SkippedPerson { now_front: Some(2) }),
            (false, RestoreStatus::Restored),
        ]
        .into_iter()
        .enumerate()
        {
            let cell = RestoreCell::new(
                RestoreObligation {
                    previous_pid: 1,
                    target_pid: 2,
                    target_name: "fixture".into(),
                    mode: FrontingMode::Background,
                    purpose: FrontingPurpose::NeedsFront,
                    lock: Box::new(()),
                    host: Box::new(Host {
                        now: 10,
                        front: 2,
                        fronted_read,
                        writes: Arc::default(),
                        stop_in_preparation: None,
                        advance_in_preparation: None,
                        input_at_write: None,
                        snapshots: VecDeque::new(),
                        snapshot: HardwareInputSnapshot {
                            coverage_start_ms: 0,
                            last_input_ms: Some(6),
                        },
                    }),
                    gate: None,
                },
                usize::MAX,
                index,
                (0, 0, index as u64),
            );
            assert!(cell.begin_front_attempt(5));
            cell.front_attempt_returned();
            cell.front_confirmed();
            let outcome = cell.decide();
            assert_eq!(outcome.restore, expected, "fronted_read={fronted_read}");
            assert!(outcome.person_input_during_fronting);
        }
    }

    #[test]
    fn windows_late_restore_rechecks_stop_at_the_focus_write() {
        let stop = AtomicU8::new(0);
        let stopped = || stop.load(Ordering::Acquire) != 0;
        let mut host = Host {
            now: 10,
            front: 2,
            fronted_read: false,
            writes: Arc::default(),
            stop_in_preparation: Some(&stop),
            advance_in_preparation: None,
            input_at_write: None,
            snapshots: VecDeque::new(),
            snapshot: HardwareInputSnapshot {
                coverage_start_ms: 0,
                last_input_ms: None,
            },
        };
        let mut adapter = RestoreDecisionHost {
            host: &mut host,
            _target: 2,
            write_deadline: None,
            quiet_since_ms: Some(5),
            stopped: Some(&stopped),
            input_refusal: None,
        };
        let _ = dispatch::watch_late_activation_ending(
            &mut adapter,
            1,
            2,
            5,
            300,
            LateWatch::WholeWindow {
                already_restored: false,
            },
            &stopped,
        );
        assert!(stopped());
        assert_eq!(host.writes.load(Ordering::Relaxed), 0);
        assert_eq!(host.front, 2);
    }

    #[test]
    fn windows_late_restore_rechecks_expiry_at_the_focus_write() {
        FakeClock::frozen().run(|| {
            for watch in [
                LateWatch::FirstAttempt,
                LateWatch::WholeWindow {
                    already_restored: false,
                },
            ] {
                let mut host = quiet_host();
                host.advance_in_preparation = Some(Duration::from_millis(100));
                let deadline = late_write_deadline(&mut host, 5, 50);
                let mut adapter = RestoreDecisionHost {
                    host: &mut host,
                    _target: 2,
                    write_deadline: Some(deadline),
                    quiet_since_ms: Some(5),
                    stopped: None,
                    input_refusal: None,
                };
                let end = dispatch::watch_late_activation_ending(
                    &mut adapter,
                    1,
                    2,
                    5,
                    50,
                    watch,
                    &|| false,
                );
                assert!(matches!(end.restore, RestoreStatus::Failed { .. }));
                assert_eq!(host.writes.load(Ordering::Relaxed), 0, "{watch:?}");
                assert_eq!(host.front, 2);
            }
        });
    }

    #[test]
    fn windows_late_restore_noop_fallback_cannot_latch_the_write_permit() {
        struct NoFallback {
            start: std::time::Instant,
            front: u32,
            attempts: usize,
            writes: Arc<AtomicUsize>,
        }

        impl FrontingRestoreHost for NoFallback {
            fn now_ms(&mut self) -> u64 {
                fronting_now().duration_since(self.start).as_millis() as u64
            }
            fn pause_ms(&mut self, ms: u64) {
                assert!(advance(Duration::from_millis(ms)));
            }
            fn frontmost_pid(&mut self) -> Option<u32> {
                Some(self.front)
            }
            fn request_front(&mut self, pid: u32) -> bool {
                self.writes.fetch_add(1, Ordering::Relaxed);
                self.front = pid;
                true
            }
            fn request_front_while(&mut self, pid: u32, check: &mut dyn RestoreWriteCheck) -> bool {
                self.attempts += 1;
                if self.attempts == 1 {
                    // The target may briefly lose foreground before the native write check.
                    return false;
                }
                assert_eq!(self.attempts, 2);
                assert!(self.now_ms() < 1_000, "retry must start before expiry");
                self.pause_ms(1_000);
                check.permit() && self.request_front(pid)
            }
            fn hardware_input_snapshot(&mut self) -> Option<HardwareInputSnapshot> {
                Some(HardwareInputSnapshot {
                    coverage_start_ms: 0,
                    last_input_ms: None,
                })
            }
        }

        FakeClock::frozen().run(|| {
            let writes = Arc::new(AtomicUsize::new(0));
            let mut host = PlatformRestoreHost {
                host: Box::new(NoFallback {
                    start: fronting_now(),
                    front: 2,
                    attempts: 0,
                    writes: Arc::clone(&writes),
                }),
                fallback: true,
            };
            let mut adapter = RestoreDecisionHost {
                write_deadline: Some(late_write_deadline(&mut host, 0, 1_000)),
                host: &mut host,
                _target: 2,
                quiet_since_ms: Some(0),
                stopped: None,
                input_refusal: None,
            };
            let end = dispatch::watch_late_activation_ending(
                &mut adapter,
                1,
                2,
                0,
                1_000,
                LateWatch::WholeWindow {
                    already_restored: false,
                },
                &|| false,
            );
            assert_eq!(writes.load(Ordering::Relaxed), 0, "write after expiry");
            assert!(matches!(end.restore, RestoreStatus::Failed { .. }));
            assert_eq!(host.frontmost_pid(), Some(2));
            assert!(host.now_ms() > 1_000, "retry must cross expiry");
        });
    }

    #[test]
    fn windows_restore_reports_input_refused_at_the_focus_write() {
        for (refusal, person) in [
            (RestoreInputRefusal::Person, true),
            (RestoreInputRefusal::Coverage, false),
        ] {
            let mut host = quiet_host();
            host.input_at_write = Some(refusal);
            let mut adapter = RestoreDecisionHost {
                host: &mut host,
                _target: 2,
                write_deadline: None,
                quiet_since_ms: Some(5),
                stopped: None,
                input_refusal: None,
            };
            let outcome = dispatch::restore_after_front_attempt(&mut adapter, 1, 2, 5, 50, true);
            assert_eq!(
                outcome.restore,
                RestoreStatus::SkippedPerson { now_front: Some(2) }
            );
            assert_eq!(outcome.person_input_during_fronting, person);
            assert_eq!(outcome.input_coverage_unavailable, !person);
            assert_eq!(host.writes.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn windows_route_close_records_input_seen_only_in_the_last_precheck() {
        let record = route_close_record(
            16,
            Some(HardwareInputSnapshot {
                coverage_start_ms: 0,
                last_input_ms: Some(6),
            }),
        );
        assert_eq!(record["person_input_during_fronting"], true);
        assert_eq!(record["restore"], "skipped_person");
    }

    #[test]
    fn windows_route_close_records_lost_coverage_without_person_input() {
        for (index, snapshot) in [
            None,
            Some(HardwareInputSnapshot {
                coverage_start_ms: 6,
                last_input_ms: None,
            }),
        ]
        .into_iter()
        .enumerate()
        {
            let record = route_close_record(17 + index, snapshot);
            assert_eq!(
                record["person_input_during_fronting"], false,
                "{snapshot:?}"
            );
            assert_eq!(record["restore"], "skipped_coverage", "{snapshot:?}");
        }
    }

    fn route_close_record(
        fixture: usize,
        precheck: Option<HardwareInputSnapshot>,
    ) -> serde_json::Value {
        let mut host = quiet_host();
        // Only the route-close precheck sees the supplied sample. If it
        // lets the retry through, the host reverts to quiet coverage.
        host.snapshots.extend([Some(host.snapshot), precheck]);
        let writes = Arc::clone(&host.writes);
        let domain = usize::MAX - fixture;
        let request = (0, 0, fixture as u64);
        let cell = Arc::new(RestoreCell::new(
            RestoreObligation {
                previous_pid: 1,
                target_pid: 2,
                target_name: "fixture".into(),
                mode: FrontingMode::Background,
                purpose: FrontingPurpose::NeedsFront,
                lock: Box::new(()),
                host: Box::new(host),
                gate: None,
            },
            domain,
            domain,
            request,
        ));
        cell.inner().pending_since = Some(5);
        let (send, receive) = std::sync::mpsc::channel();
        start(
            &cell,
            request,
            domain,
            domain,
            Some(TerminalCause::RouteClosed),
            Some(Arc::new(move |record| send.send(record).unwrap())),
        );
        let record = receive
            .recv_timeout(crate::test_support::HANG_GUARD)
            .unwrap();
        assert_eq!(writes.load(Ordering::Relaxed), 0, "{precheck:?}");
        record
    }

    fn quiet_host() -> Host<'static> {
        Host {
            now: 10,
            front: 2,
            fronted_read: false,
            snapshots: VecDeque::new(),
            snapshot: HardwareInputSnapshot {
                coverage_start_ms: 0,
                last_input_ms: None,
            },
            stop_in_preparation: None,
            advance_in_preparation: None,
            input_at_write: None,
            writes: Arc::default(),
        }
    }
}

struct Watch {
    request: crate::egress::RequestId,
    route_namespace: usize,
    stop: Arc<AtomicU8>,
    done: Arc<(Mutex<bool>, std::sync::Condvar)>,
}

static WATCHES: LazyLock<Mutex<BTreeMap<(usize, u32), Watch>>> = LazyLock::new(Mutex::default);

struct RegisteredWatch {
    key: (usize, u32),
    stop: Arc<AtomicU8>,
    done: Arc<(Mutex<bool>, std::sync::Condvar)>,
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
        *self.done.0.lock().unwrap() = true;
        self.done.1.notify_all();
    }
}

pub(crate) fn cancel_late_fronting_target(domain: usize, pid: u32) -> bool {
    if let Some(stop) = PENDING
        .lock()
        .unwrap()
        .get(&(domain, pid))
        .and_then(|watch| watch.stop.upgrade())
    {
        request_stop(&stop, 1);
    }
    let done = {
        let watches = WATCHES.lock().unwrap();
        let Some(watch) = watches.get(&(domain, pid)) else {
            return true;
        };
        request_stop(&watch.stop, 1);
        Arc::clone(&watch.done)
    };
    // A new app call must not race a restore already in flight. If native
    // cleanup cannot finish, its caller closes the new dispatch gate.
    let (lock, changed) = &*done;
    let (finished, _) = changed
        .wait_timeout_while(
            lock.lock().unwrap(),
            Duration::from_millis(budgets::LATE_ACTIVATION_WATCH_MS),
            |done| !*done,
        )
        .unwrap();
    *finished
}

pub(crate) fn cancel_late_fronting_request(namespace: usize, request: crate::egress::RequestId) {
    for watch in PENDING.lock().unwrap().values() {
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
}

pub(crate) fn cancel_late_fronting_route(namespace: usize, channel: u16, epoch: u32) {
    for watch in PENDING.lock().unwrap().values() {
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
}

pub(crate) fn cancel_late_fronting_all(namespace: usize) {
    for watch in PENDING.lock().unwrap().values() {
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

#[cfg(windows)]
fn late_write_deadline(
    host: &mut dyn RestoreHost,
    since: u64,
    watch_ms: u64,
) -> restore_preparation::WriteDeadline {
    let started = fronting_now();
    let left = since.saturating_add(watch_ms).saturating_sub(host.now_ms());
    // The host rounds its clock down to milliseconds. Do not extend the
    // watch by the fraction lost when translating to an absolute deadline.
    let end = started + Duration::from_millis(left.saturating_sub(1));
    restore_preparation::WriteDeadline::new(end, None, started, None)
}

pub(super) fn start(
    cell: &Arc<RestoreCell>,
    request: crate::egress::RequestId,
    domain: usize,
    route_namespace: usize,
    cause: Option<TerminalCause>,
    recorder: Option<LateFrontingRecorder>,
) {
    let (mut host, lock, since, already_restored) = {
        let mut inner = cell.inner();
        let Some(since) = inner.pending_since.take() else {
            return;
        };
        let Some(host) = inner.host.take() else {
            return;
        };
        let already_restored = std::mem::take(&mut inner.pending_restored);
        (host, inner.lock.take(), since, already_restored)
    };
    let stop = Arc::clone(&cell.pending_watch.stop);
    match cause {
        Some(TerminalCause::RouteClosed) => request_stop(&stop, 2),
        Some(TerminalCause::Cancelled) => request_stop(&stop, 1),
        _ => {}
    }
    let done = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    {
        let mut watches = WATCHES.lock().unwrap();
        // The process-wide fronting lock is still held. A previous task for
        // this target cannot be running under a different obligation.
        if watches.contains_key(&(domain, cell.target_pid)) {
            return;
        }
        watches.insert(
            (domain, cell.target_pid),
            Watch {
                request,
                route_namespace,
                stop: Arc::clone(&stop),
                done: Arc::clone(&done),
            },
        );
    }
    // The watch now holds the host and the fronting lock: from here, and
    // not before, a reply may say the restore was handed off to it.
    cell.inner().watch_holds = true;
    let target = cell.target_pid;
    let previous = cell.previous_pid;
    #[cfg(all(feature = "desk-probe", target_os = "macos"))]
    let probe_timing = cell.probe_timing.clone();
    let registered = RegisteredWatch {
        key: (domain, target),
        stop: Arc::clone(&stop),
        done,
    };
    std::thread::spawn(move || {
        #[cfg(windows)]
        subc_os::protect_current_thread().unwrap_or_else(|_| std::process::abort());
        let _lock = lock;
        #[cfg(target_os = "macos")]
        let _ax = cerebellum_macos::ax_budget::bound_messages_until(
            std::time::Instant::now()
                + Duration::from_millis(
                    budgets::LATE_ACTIVATION_WATCH_MS
                        .saturating_sub(host.now_ms().saturating_sub(since)),
                ),
        );
        let stopped = || stop.load(Ordering::Acquire) != 0;
        #[cfg(windows)]
        let route_close_no_longer_permits_restore = || stop.load(Ordering::Acquire) != 2;
        #[cfg(windows)]
        let write_deadline = Some(late_write_deadline(
            host.as_mut(),
            since,
            budgets::LATE_ACTIVATION_WATCH_MS,
        ));
        let mut adapter = RestoreDecisionHost {
            host: host.as_mut(),
            _target: target,
            #[cfg(windows)]
            write_deadline,
            #[cfg(not(windows))]
            write_deadline: None,
            #[cfg(windows)]
            quiet_since_ms: Some(since),
            #[cfg(windows)]
            stopped: Some(&stopped),
            #[cfg(windows)]
            input_refusal: None,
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
            &stopped,
        );
        let (mut restore, latency, input) =
            (ended.restore, ended.first_landing_ms, ended.person_input);
        #[cfg(windows)]
        let mut input = input;
        let mut coverage_lost = ended.coverage_lost;
        // Route close ends the task too, but first puts back a target that
        // has already landed if observation still proves no person input.
        let route_close_on_target =
            stop.load(Ordering::Acquire) == 2 && adapter.frontmost_pid() == Some(target);
        #[cfg(not(windows))]
        let route_close_blocked = route_close_on_target
            && crate::computer::dispatch::hardware_input_since(
                adapter.hardware_input_snapshot(),
                since,
            );
        #[cfg(windows)]
        let route_close_blocked = route_close_on_target && {
            use crate::computer::dispatch::{restore_input_refusal, RestoreStatus};
            use crate::computer::platform::RestoreInputRefusal;
            match restore_input_refusal(adapter.hardware_input_snapshot(), since) {
                Some(RestoreInputRefusal::Person) => {
                    input = true;
                    restore = RestoreStatus::SkippedPerson {
                        now_front: Some(target),
                    };
                    true
                }
                Some(RestoreInputRefusal::Coverage) => {
                    coverage_lost = true;
                    restore = RestoreStatus::SkippedPerson {
                        now_front: Some(target),
                    };
                    true
                }
                None => false,
            }
        };
        if route_close_on_target && !route_close_blocked {
            #[cfg(windows)]
            {
                adapter.stopped = Some(&route_close_no_longer_permits_restore);
            }
            let last = crate::computer::dispatch::watch_late_activation_ending(
                &mut adapter,
                previous,
                target,
                since,
                budgets::LATE_ACTIVATION_WATCH_MS,
                crate::computer::dispatch::LateWatch::FirstAttempt,
                &|| false,
            );
            restore = last.restore;
            coverage_lost = last.coverage_lost;
            #[cfg(windows)]
            {
                input |= last.person_input;
            }
        }
        #[cfg(all(feature = "desk-probe", target_os = "macos"))]
        probe_timing.watch_finished(restore);
        // No focus operation follows these drops. Slow audit persistence must
        // not extend the fronting lock or hold up a new call on this app.
        drop(_lock);
        drop(registered);
        if let Some(record) = recorder {
            let status = recorded_restore(restore, coverage_lost);
            record(json!({"cleanup": "restore", "target_pid": target,
                "previous_pid": previous, "restore": status,
                "person_input_during_fronting": input,
                "activation_latency_ms": latency}));
        }
    });
}

/// The late watch record's `restore` word. A watch that left focus alone
/// because the input observer lost coverage records `skipped_coverage`,
/// distinct from `skipped_person` (person input, or a third application in
/// front). The record is open completion JSON in the journal, read as
/// opaque bytes, so a new word needs no journal format change and an older
/// reader reads it like any other.
fn recorded_restore(
    restore: crate::computer::dispatch::RestoreStatus,
    coverage_lost: bool,
) -> &'static str {
    match restore {
        crate::computer::dispatch::RestoreStatus::Restored => "restored",
        crate::computer::dispatch::RestoreStatus::SkippedPerson { .. } if coverage_lost => {
            "skipped_coverage"
        }
        crate::computer::dispatch::RestoreStatus::SkippedPerson { .. } => "skipped_person",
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
    let stop = Arc::new(AtomicU8::new(0));
    let done = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let key = (domain, pid);
    WATCHES.lock().unwrap().insert(
        key,
        Watch {
            request: (0, 0, 0),
            route_namespace: domain,
            stop: Arc::clone(&stop),
            done: Arc::clone(&done),
        },
    );
    HeldWatchForTest(RegisteredWatch { key, stop, done })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_watch_cancellation_is_scoped_to_request_route_and_fronting_domain() {
        let key = (usize::MAX, u32::MAX);
        let stop = Arc::new(AtomicU8::new(0));
        let done = Arc::new((Mutex::new(true), std::sync::Condvar::new()));
        let registration = RegisteredWatch {
            key,
            stop: Arc::clone(&stop),
            done: Arc::clone(&done),
        };
        WATCHES.lock().unwrap().insert(
            key,
            Watch {
                request: (91, 92, 93),
                route_namespace: usize::MAX,
                stop: Arc::clone(&stop),
                done,
            },
        );
        cancel_late_fronting_request(0, (91, 92, 93));
        cancel_late_fronting_route(usize::MAX, 91, 0);
        assert_eq!(stop.load(Ordering::Acquire), 0);
        cancel_late_fronting_request(usize::MAX, (91, 92, 93));
        assert_eq!(stop.swap(0, Ordering::AcqRel), 1);
        cancel_late_fronting_route(usize::MAX, 91, 92);
        assert_eq!(stop.swap(0, Ordering::AcqRel), 2);
        assert!(cancel_late_fronting_target(0, u32::MAX));
        assert_eq!(stop.load(Ordering::Acquire), 0);
        assert!(cancel_late_fronting_target(usize::MAX, u32::MAX));
        assert_eq!(stop.load(Ordering::Acquire), 1);
        drop(registration);
        assert!(!WATCHES.lock().unwrap().contains_key(&key));
    }

    #[test]
    fn cancellation_before_task_start_is_retained_and_outranks_route_close() {
        let namespace = usize::MAX - 1;
        let key = (usize::MAX - 1, u32::MAX - 1);
        let pending = register_pending(key.0, key.1, namespace, (41, 42, 43));
        cancel_late_fronting_request(0, (41, 42, 43));
        assert_eq!(pending.stop.load(Ordering::Acquire), 0);
        cancel_late_fronting_route(namespace, 41, 42);
        assert_eq!(pending.stop.load(Ordering::Acquire), 2);
        cancel_late_fronting_request(namespace, (41, 42, 43));
        cancel_late_fronting_route(namespace, 41, 42);
        assert_eq!(pending.stop.load(Ordering::Acquire), 1);
        drop(pending);
        assert!(!PENDING.lock().unwrap().contains_key(&key));
    }
}

#[cfg(test)]
mod record_tests {
    use super::*;
    use crate::computer::dispatch::RestoreStatus;

    #[test]
    fn a_watch_stopped_by_lost_coverage_is_recorded_apart_from_a_person() {
        let skipped = RestoreStatus::SkippedPerson { now_front: None };
        assert_eq!(recorded_restore(skipped, true), "skipped_coverage");
        assert_eq!(recorded_restore(skipped, false), "skipped_person");
        assert_eq!(recorded_restore(RestoreStatus::Restored, true), "restored");
        assert_eq!(
            recorded_restore(
                RestoreStatus::Failed {
                    left_in_front: None
                },
                false
            ),
            "failed"
        );
    }
}
