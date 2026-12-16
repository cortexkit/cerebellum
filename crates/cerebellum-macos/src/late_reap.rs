//! The late collector: the one remaining waiter for the launcher's own
//! children whose bounded cleanup ran out of time, or could not signal them,
//! before it could reap them.
//!
//! A cleanup that gives up must not keep its caller waiting, but a child it
//! leaves unreaped stays a zombie for the life of the process once it exits,
//! because nothing else waits for it. So a cleanup that gives up after seeing
//! one of its direct children still unreaped hands that child here, and this
//! collector becomes the only thing that waits for it. The collector never
//! signals or resumes anything and never reports back: the cleanup has
//! already returned its failure, and a later reap does not turn that failure
//! into a success.
//!
//! A guardian and the target whose PID it holds are handed over as a pair.
//! The target is waited for only after the guardian has been reaped, because
//! the target's PID cannot be reused until the launcher reaps it, and a
//! guardian still alive after that reap could signal whatever process took
//! the PID next. If the guardian's wait fails outright, such as with
//! `ECHILD`, nothing proves the guardian is gone, so the pair is dropped and
//! the target is never waited for.
//!
//! A hand-off must not be able to fail, or the child it carries would be left
//! with no waiter at all. So the launcher starts the collector's thread before
//! it creates its first child, and refuses to launch while that thread cannot
//! start (`ensure_launcher_collector`). The thread then runs for the rest of
//! the process, and a hand-off only appends to the collector's queue under a
//! short lock and wakes the thread: nothing in it can fail or wait.
//!
//! One thread serves every child. With nothing outstanding it sleeps on the
//! queue's condition variable and sets no timer. Otherwise it looks at every
//! outstanding child once per round with one `waitpid(pid, WNOHANG)` on that
//! exact PID, so a child that never exits costs one call per round and cannot
//! hold up the others. The waits, and the report of each reap, are made with
//! the queue unlocked.
//!
//! The ordering decisions make no system calls of their own, so their tests
//! run on every host with each wait scripted; `launch` supplies the real wait
//! on macOS.

use std::collections::VecDeque;
use std::ffi::c_int;
use std::io;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// The pause between two rounds over the outstanding children. A child that
/// outlived a two-second cleanup is not urgent; this only bounds how long its
/// exit status stays unreaped after it finally exits.
pub(crate) const LATE_REAP_INTERVAL: Duration = Duration::from_millis(250);

/// A direct child of the launcher that a bounded cleanup left unreaped,
/// handed over with the sole remaining duty to wait for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LateChild {
    /// A child whose PID no live child of the launcher holds: a released
    /// target, or a barred target whose guardian is reaped or never existed.
    Alone(c_int),
    /// A guardian that may still signal `target`, and that target.
    Pair { guardian: c_int, target: c_int },
}

impl LateChild {
    /// The PIDs in the order they must be reaped, or `None` when the hand-off
    /// does not name distinct positive PIDs. A PID of zero or below names a
    /// process group or every child, which this collector never waits for.
    fn reap_order(self) -> Option<VecDeque<c_int>> {
        match self {
            Self::Alone(pid) if pid > 0 => Some(VecDeque::from([pid])),
            Self::Pair { guardian, target } if guardian > 0 && target > 0 && guardian != target => {
                Some(VecDeque::from([guardian, target]))
            }
            _ => None,
        }
    }
}

/// One accepted hand-off, numbered in the order a collector accepted them.
///
/// Each report of a reap names the hand-off it belongs to, so it cannot be
/// mistaken for the reap of an earlier child that held the same PID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HandOff(u64);

/// One wait for one exact PID: `waitpid(pid, WNOHANG)`. `Ok(Some(status))`
/// when it reaped the child, `Ok(None)` while the child has not exited.
pub(crate) trait LateWait {
    fn try_reap(&mut self, pid: c_int) -> Result<Option<c_int>, io::ErrorKind>;
}

impl<F: FnMut(c_int) -> Result<Option<c_int>, io::ErrorKind>> LateWait for F {
    fn try_reap(&mut self, pid: c_int) -> Result<Option<c_int>, io::ErrorKind> {
        self(pid)
    }
}

/// One outstanding hand-off: the PIDs still to reap, in the order they must
/// be reaped.
#[derive(Debug)]
struct Record {
    hand_off: HandOff,
    order: VecDeque<c_int>,
}

/// The children outstanding with the collector.
#[derive(Debug, Default)]
pub(crate) struct LateReaper {
    outstanding: Vec<Record>,
}

impl LateReaper {
    /// Take over waiting for `child`, accepted as `hand_off`, reporting
    /// whether it was admitted.
    ///
    /// Refused, and never waited for, when it does not name distinct positive
    /// PIDs or names a PID already outstanding. A PID already outstanding is
    /// waited for by its first record; a second record would be a second
    /// waiter, which could take a status that belongs to the first.
    pub(crate) fn admit(&mut self, hand_off: HandOff, child: LateChild) -> bool {
        let Some(order) = child.reap_order() else {
            return false;
        };
        let held = |pid: &c_int| {
            self.outstanding
                .iter()
                .flat_map(|record| &record.order)
                .any(|held| held == pid)
        };
        if order.iter().any(held) {
            return false;
        }
        self.outstanding.push(Record { hand_off, order });
        true
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.outstanding.is_empty()
    }

    /// One round: each outstanding child gets one wait, in hand-off order.
    ///
    /// A reaped guardian is followed in the same round by its target's wait;
    /// that is the only second wait a record gets, so a round costs at most
    /// two waits per record. A child that has not exited, or whose wait was
    /// interrupted, stays for the next round. A wait that fails outright drops
    /// the whole record unwaited, target included. `reaped` hears each PID the
    /// round reaped, with the hand-off it came in.
    pub(crate) fn sweep(
        &mut self,
        wait: &mut impl LateWait,
        mut reaped: impl FnMut(HandOff, c_int),
    ) {
        self.outstanding.retain_mut(|record| loop {
            let Some(&pid) = record.order.front() else {
                return false;
            };
            match wait.try_reap(pid) {
                Ok(Some(_status)) => {
                    reaped(record.hand_off, pid);
                    record.order.pop_front();
                }
                Ok(None) | Err(io::ErrorKind::Interrupted) => return true,
                Err(_) => return false,
            }
        });
    }
}

/// Hand-offs published to a collector and not yet taken up by its thread.
#[derive(Debug)]
struct Inbox {
    /// The number the next accepted hand-off gets.
    next: u64,
    pending: VecDeque<(HandOff, LateChild)>,
}

/// A collector's queue and the condition its thread sleeps on.
///
/// Publishing holds the lock only to append one entry, so it never waits for
/// the collector's thread and cannot fail. A queue whose lock was poisoned is
/// still used: every change to it is a single push or drain, so a panic
/// elsewhere cannot have left it half-changed.
#[derive(Debug)]
pub(crate) struct Collector {
    inbox: Mutex<Inbox>,
    arrived: Condvar,
}

impl Collector {
    pub(crate) const fn new() -> Self {
        Self {
            inbox: Mutex::new(Inbox {
                next: 0,
                pending: VecDeque::new(),
            }),
            arrived: Condvar::new(),
        }
    }

    /// Publish `child` to this collector's thread and report the hand-off it
    /// became, or `None` for a child that does not name distinct positive
    /// PIDs, which is never waited for.
    ///
    /// A published child is never dropped: if no thread serves this
    /// collector yet, the first one started takes it up. The thread still
    /// refuses a child naming a PID it already waits for, as
    /// `LateReaper::admit` explains.
    pub(crate) fn publish(&self, child: LateChild) -> Option<HandOff> {
        child.reap_order()?;
        let mut inbox = self.lock();
        let hand_off = HandOff(inbox.next);
        inbox.next = inbox.next.wrapping_add(1);
        inbox.pending.push_back((hand_off, child));
        drop(inbox);
        self.arrived.notify_one();
        Some(hand_off)
    }

    fn lock(&self) -> MutexGuard<'_, Inbox> {
        self.inbox.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Serve this collector's hand-offs for the rest of the process.
    fn serve(
        &self,
        mut wait: impl LateWait,
        interval: Duration,
        mut reaped: impl FnMut(HandOff, c_int),
    ) {
        let mut reaper = LateReaper::default();
        // When the next round is due, or `None` while nothing is outstanding,
        // so an idle collector sleeps until a hand-off arrives, with no timer.
        let mut next_round: Option<Instant> = None;
        loop {
            let mut inbox = self.lock();
            loop {
                for (hand_off, child) in inbox.pending.drain(..) {
                    if reaper.admit(hand_off, child) && next_round.is_none() {
                        next_round = Some(Instant::now() + interval);
                    }
                }
                // A steady stream of hand-offs must not postpone a round that
                // is already due, so the deadline is checked after every wake.
                let Some(due) = next_round else {
                    inbox = self
                        .arrived
                        .wait(inbox)
                        .unwrap_or_else(PoisonError::into_inner);
                    continue;
                };
                let now = Instant::now();
                if now >= due {
                    break;
                }
                inbox = self
                    .arrived
                    .wait_timeout(inbox, due - now)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            // The waits and their reports run with the queue unlocked, so a
            // slow wait or a report that hands off another child never holds
            // up, or deadlocks with, a cleanup publishing to this queue.
            drop(inbox);
            reaper.sweep(&mut wait, &mut reaped);
            next_round = (!reaper.is_empty()).then(|| Instant::now() + interval);
        }
    }
}

/// Start the thread that serves `collector` for the rest of the process.
/// `wait` makes its exact-PID waits, `interval` paces its rounds and `reaped`
/// hears each PID it reaps, with the hand-off it came in.
pub(crate) fn start(
    collector: &'static Collector,
    wait: impl LateWait + Send + 'static,
    interval: Duration,
    reaped: impl FnMut(HandOff, c_int) + Send + 'static,
) -> io::Result<()> {
    std::thread::Builder::new()
        .name("cerebellum-late-reap".to_owned())
        .spawn(move || collector.serve(wait, interval, reaped))
        .map(drop)
}

/// Run `start` unless `started` records that an earlier call succeeded, and
/// record its success. A failed start leaves `started` unset, so the next
/// call tries again.
fn start_once(started: &Mutex<bool>, start: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let mut started = started.lock().unwrap_or_else(PoisonError::into_inner);
    if !*started {
        start()?;
        *started = true;
    }
    Ok(())
}

/// The launcher's one collector.
static LAUNCHER: Collector = Collector::new();

/// Whether the launcher's collector has its thread. Set once that thread has
/// started and never cleared, because the thread never ends.
static LAUNCHER_STARTED: Mutex<bool> = Mutex::new(false);

/// Make sure the launcher's collector has its thread, starting it with `wait`
/// as its exact-PID wait if it has none yet.
///
/// The launcher calls this before it creates any child and does not launch
/// when it fails, so every child it might later hand off has a running
/// collector to go to. A failure is not remembered: the next launch tries
/// again.
pub(crate) fn ensure_launcher_collector(
    wait: fn(c_int) -> Result<Option<c_int>, io::ErrorKind>,
) -> io::Result<()> {
    #[cfg(test)]
    if receipts::start_refused_on_this_thread() {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    start_once(&LAUNCHER_STARTED, || {
        start(&LAUNCHER, wait, LATE_REAP_INTERVAL, record_receipt)
    })
}

/// Hand `child` to the launcher's collector, which from then on is its only
/// waiter, and report the hand-off it became.
///
/// Every child handed off comes from a launch that started the collector
/// first, so this only publishes the child and wakes the collector's thread:
/// it never starts a thread, waits or fails. `None` means the child does not
/// name distinct positive PIDs and is left as it was.
pub(crate) fn hand_off(child: LateChild) -> Option<HandOff> {
    let hand_off = LAUNCHER.publish(child)?;
    #[cfg(test)]
    receipts::note_hand_off(hand_off, child);
    Some(hand_off)
}

/// What the launcher's collector does with each PID it reaps: nothing in a
/// shipped build. Tests keep a short record of them, so a test can confirm a
/// deferred reap happened instead of waiting for the child itself and
/// competing with the collector.
fn record_receipt(hand_off: HandOff, pid: c_int) {
    #[cfg(test)]
    receipts::record(hand_off, pid);
    #[cfg(not(test))]
    let _ = (hand_off, pid);
}

/// Wait at most `timeout` for the launcher's collector to report reaping
/// `pid` as part of `hand_off`, and consume that report.
#[cfg(test)]
pub(crate) fn await_late_reap(hand_off: HandOff, pid: c_int, timeout: Duration) -> bool {
    receipts::await_reaped(hand_off, pid, timeout)
}

/// The hand-offs this thread made to the launcher's collector since it last
/// asked, oldest first.
#[cfg(test)]
pub(crate) fn take_hand_offs() -> Vec<(HandOff, LateChild)> {
    receipts::HANDED_OFF.with(|handed_off| std::mem::take(&mut *handed_off.borrow_mut()))
}

/// While `refuse` is set, `ensure_launcher_collector` fails on this thread as
/// if the collector's thread could not be started, whether or not it is
/// already running. Other threads are unaffected.
#[cfg(test)]
pub(crate) fn refuse_collector_start_on_this_thread(refuse: bool) {
    receipts::REFUSE_START.with(|refused| refused.set(refuse));
}

#[cfg(test)]
mod receipts {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// The most reports kept. A report nobody claims is dropped, oldest
    /// first, so the record stays bounded however many tests run.
    const KEPT: usize = 64;

    static REAPED: Mutex<VecDeque<(HandOff, c_int)>> = Mutex::new(VecDeque::new());
    static CHANGED: Condvar = Condvar::new();

    thread_local! {
        pub(super) static HANDED_OFF: RefCell<Vec<(HandOff, LateChild)>> =
            const { RefCell::new(Vec::new()) };
        pub(super) static REFUSE_START: Cell<bool> = const { Cell::new(false) };
    }

    pub(super) fn note_hand_off(hand_off: HandOff, child: LateChild) {
        HANDED_OFF.with(|handed_off| handed_off.borrow_mut().push((hand_off, child)));
    }

    pub(super) fn start_refused_on_this_thread() -> bool {
        REFUSE_START.with(Cell::get)
    }

    pub(super) fn record(hand_off: HandOff, pid: c_int) {
        let mut reaped = REAPED.lock().unwrap_or_else(PoisonError::into_inner);
        if reaped.len() == KEPT {
            reaped.pop_front();
        }
        reaped.push_back((hand_off, pid));
        CHANGED.notify_all();
    }

    pub(super) fn await_reaped(hand_off: HandOff, pid: c_int, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut reaped = REAPED.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(index) = reaped.iter().position(|&held| held == (hand_off, pid)) {
                reaped.remove(index);
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            reaped = CHANGED
                .wait_timeout(reaped, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

#[cfg(test)]
mod tests;
