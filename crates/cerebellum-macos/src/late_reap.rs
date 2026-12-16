//! The late collector: the one remaining waiter for the launcher's own
//! children whose bounded cleanup ran out of time before it could reap them.
//!
//! A cleanup that gives up must not keep its caller waiting, but a child it
//! leaves unreaped stays a zombie for the life of the process once it exits,
//! because nothing else waits for it. So a cleanup that times out after seeing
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
//! One thread, started on the first hand-off, serves every child through one
//! channel. With nothing outstanding it blocks on that channel and sets no
//! timer. Otherwise it looks at every outstanding child once per round with
//! one `waitpid(pid, WNOHANG)` on that exact PID, so a child that never exits
//! costs one call per round and cannot hold up the others.
//!
//! The ordering decisions make no system calls of their own, so their tests
//! run on every host with each wait scripted; `launch` supplies the real wait
//! on macOS.

use std::collections::VecDeque;
use std::ffi::c_int;
use std::io;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, PoisonError};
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

/// The children outstanding with the collector, each held as the PIDs still
/// to reap, in the order they must be reaped.
#[derive(Debug, Default)]
pub(crate) struct LateReaper {
    outstanding: Vec<VecDeque<c_int>>,
}

impl LateReaper {
    /// Take over waiting for `child`, reporting whether it was accepted.
    ///
    /// Refused, and never waited for, when it does not name distinct positive
    /// PIDs or names a PID already outstanding. A PID already outstanding is
    /// waited for by its first record; a second record would be a second
    /// waiter, which could take a status that belongs to the first.
    pub(crate) fn admit(&mut self, child: LateChild) -> bool {
        let Some(order) = child.reap_order() else {
            return false;
        };
        let held = |pid: &c_int| self.outstanding.iter().flatten().any(|held| held == pid);
        if order.iter().any(held) {
            return false;
        }
        self.outstanding.push(order);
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
    /// round reaped.
    pub(crate) fn sweep(&mut self, wait: &mut impl LateWait, mut reaped: impl FnMut(c_int)) {
        self.outstanding.retain_mut(|order| loop {
            let Some(&pid) = order.front() else {
                return false;
            };
            match wait.try_reap(pid) {
                Ok(Some(_status)) => {
                    reaped(pid);
                    order.pop_front();
                }
                Ok(None) | Err(io::ErrorKind::Interrupted) => return true,
                Err(_) => return false,
            }
        });
    }
}

/// Start a collector on a thread of its own and return the sending end of its
/// one channel. `wait` makes its exact-PID waits, `interval` paces its rounds
/// and `reaped` hears each PID it reaps.
///
/// The thread ends once every sender is gone and nothing is outstanding.
pub(crate) fn start(
    wait: impl LateWait + Send + 'static,
    interval: Duration,
    reaped: impl FnMut(c_int) + Send + 'static,
) -> io::Result<Sender<LateChild>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("cerebellum-late-reap".to_owned())
        .spawn(move || serve(receiver, wait, interval, reaped))?;
    Ok(sender)
}

fn serve(
    receiver: Receiver<LateChild>,
    mut wait: impl LateWait,
    interval: Duration,
    mut reaped: impl FnMut(c_int),
) {
    let mut reaper = LateReaper::default();
    // When the next round is due, or `None` while nothing is outstanding, so an
    // idle collector blocks on its channel with no timer.
    let mut next_round: Option<Instant> = None;
    loop {
        let received = match next_round {
            None => receiver.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(due) => receiver.recv_timeout(due.saturating_duration_since(Instant::now())),
        };
        match received {
            Ok(child) => {
                if reaper.admit(child) && next_round.is_none() {
                    next_round = Some(Instant::now() + interval);
                }
                // A steady stream of hand-offs must not postpone a round that
                // is already due.
                if next_round.is_none_or(|due| Instant::now() < due) {
                    continue;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                // No more hand-offs can arrive: serve what is outstanding, then
                // end.
                let Some(due) = next_round else {
                    return;
                };
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
            }
        }
        reaper.sweep(&mut wait, &mut reaped);
        next_round = (!reaper.is_empty()).then(|| Instant::now() + interval);
    }
}

/// The launcher's one collector, started by the first hand-off.
static COLLECTOR: Mutex<Option<Sender<LateChild>>> = Mutex::new(None);

/// Hand `child` to the launcher's collector, starting it on first use with
/// `wait` as its exact-PID wait, and report whether the hand-off was sent.
///
/// The caller's cleanup has already failed and reports that failure either
/// way. So a collector that cannot be started or reached only leaves the child
/// unreaped, as it was before the hand-off: this never panics and never waits
/// for the collector.
pub(crate) fn hand_off(
    child: LateChild,
    wait: fn(c_int) -> Result<Option<c_int>, io::ErrorKind>,
) -> bool {
    let mut collector = COLLECTOR.lock().unwrap_or_else(PoisonError::into_inner);
    if collector.is_none() {
        *collector = start(wait, LATE_REAP_INTERVAL, record_receipt).ok();
    }
    let Some(sender) = collector.as_ref() else {
        return false;
    };
    if sender.send(child).is_ok() {
        return true;
    }
    // The collector's thread has ended, which only a panic in it could cause.
    // Forget it so a later hand-off can start another.
    *collector = None;
    false
}

/// What the launcher's collector does with each PID it reaps: nothing in a
/// shipped build. Tests keep a short record of them, so a test can confirm a
/// deferred reap happened instead of waiting for the child itself and
/// competing with the collector.
fn record_receipt(pid: c_int) {
    #[cfg(test)]
    receipts::record(pid);
    #[cfg(not(test))]
    let _ = pid;
}

/// Wait at most `timeout` for the launcher's collector to report reaping
/// `pid`, and consume that report.
#[cfg(test)]
pub(crate) fn await_late_reap(pid: c_int, timeout: Duration) -> bool {
    receipts::await_reaped(pid, timeout)
}

#[cfg(test)]
mod receipts {
    use super::*;
    use std::sync::Condvar;

    /// The most reports kept. A report nobody claims is dropped, oldest
    /// first, so the record stays bounded however many tests run.
    const KEPT: usize = 64;

    static REAPED: Mutex<VecDeque<c_int>> = Mutex::new(VecDeque::new());
    static CHANGED: Condvar = Condvar::new();

    pub(super) fn record(pid: c_int) {
        let mut reaped = REAPED.lock().unwrap_or_else(PoisonError::into_inner);
        if reaped.len() == KEPT {
            reaped.pop_front();
        }
        reaped.push_back(pid);
        CHANGED.notify_all();
    }

    pub(super) fn await_reaped(pid: c_int, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut reaped = REAPED.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(index) = reaped.iter().position(|&held| held == pid) {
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
