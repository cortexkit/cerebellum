//! Give up on identity readings that Windows can't cancel.
//!
//! Signature checks, file opens and Windows' package service can each hang.
//! They run on a thread of their own, and the caller stops waiting for it when
//! its time is up. The abandoned thread finishes whenever Windows answers, and
//! its result is dropped. Only one such thread runs at a time; other callers
//! wait for it, each until its own deadline.

use super::installed_program::{on_local_volume, ProgramNames};
use super::packaged::{
    reprove_package, HandlePackage, PackageCheckError, PackageReads, Registration, FRAME_HOST_IMAGE,
};
use std::collections::VecDeque;
use std::sync::mpsc::{sync_channel, RecvTimeoutError};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Why a reading gave no result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WorkerError {
    Deadline,
    /// An earlier reading that ran out of time has still not returned, and this
    /// worker's callers don't wait behind such a reading.
    Occupied,
    /// The thread could not start, or ended without a result.
    Failed,
}

/// What a new caller does while a reading that ran out of time is still on the
/// thread. Behind any other reading a caller always waits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BehindAbandoned {
    Wait,
    Refuse,
}

/// The reading on the thread, by its caller's place in the queue.
struct Running {
    place: u64,
    /// Its caller stopped waiting for it.
    abandoned: bool,
}

struct Queue {
    running: Option<Running>,
    waiting: VecDeque<u64>,
    next_place: u64,
}

/// Runs one reading at a time. A caller that finds a reading in progress waits
/// on its own thread until its deadline. The worker stays occupied until a
/// reading really returns, so repeated timeouts can't pile up blocked threads.
pub(super) struct Worker {
    queue: Mutex<Queue>,
    changed: Condvar,
    behind_abandoned: BehindAbandoned,
}

struct Occupied(&'static Worker);

impl Drop for Occupied {
    fn drop(&mut self) {
        self.0.lock().running = None;
        self.0.changed.notify_all();
    }
}

fn remaining(deadline: Instant) -> Result<Duration, WorkerError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|time| !time.is_zero())
        .ok_or(WorkerError::Deadline)
}

impl Worker {
    /// A worker whose callers wait behind every reading, also one that ran out
    /// of time: most of those are only slow and still finish.
    pub(super) const fn new() -> Self {
        Self::with(BehindAbandoned::Wait)
    }

    /// A worker for proofs made right before an action. A reading that already
    /// used up one action's time refuses the next action at once instead of
    /// holding it back as well.
    pub(super) const fn refusing_behind_abandoned() -> Self {
        Self::with(BehindAbandoned::Refuse)
    }

    const fn with(behind_abandoned: BehindAbandoned) -> Self {
        Self {
            queue: Mutex::new(Queue {
                running: None,
                waiting: VecDeque::new(),
                next_place: 0,
            }),
            changed: Condvar::new(),
            behind_abandoned,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wait for the thread until `deadline`. Callers are served in the order
    /// they came, so none can be passed over again and again.
    fn occupy(&'static self, deadline: Instant) -> Result<(u64, Occupied), WorkerError> {
        let mut queue = self.lock();
        if self.behind_abandoned == BehindAbandoned::Refuse
            && queue.running.as_ref().is_some_and(|read| read.abandoned)
        {
            return Err(WorkerError::Occupied);
        }
        let place = queue.next_place;
        queue.next_place += 1;
        queue.waiting.push_back(place);
        loop {
            let left = match remaining(deadline) {
                Ok(left) => left,
                Err(error) => {
                    queue.waiting.retain(|&waiting| waiting != place);
                    drop(queue);
                    // The caller behind this one may now be the first.
                    self.changed.notify_all();
                    return Err(error);
                }
            };
            if queue.running.is_none() && queue.waiting.front() == Some(&place) {
                queue.waiting.pop_front();
                queue.running = Some(Running {
                    place,
                    abandoned: false,
                });
                return Ok((place, Occupied(self)));
            }
            queue = self
                .changed
                .wait_timeout(queue, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Note that the caller at `place` stopped waiting. Its reading may have
    /// ended in the same moment, and then another one can be on the thread.
    fn abandon(&self, place: u64) {
        if let Some(read) = &mut self.lock().running {
            read.abandoned |= read.place == place;
        }
    }

    /// Run `work` on its own thread and wait for it until `deadline`, which
    /// also covers the time spent waiting for the thread. `track_worker` gets
    /// the thread's handle.
    pub(super) fn run<T: Send + 'static>(
        &'static self,
        deadline: Instant,
        work: impl FnOnce() -> T + Send + 'static,
        track_worker: impl FnOnce(std::thread::JoinHandle<()>),
    ) -> Result<T, WorkerError> {
        let (place, occupied) = self.occupy(deadline)?;
        let (send, receive) = sync_channel(1);
        let worker = move || {
            #[cfg(windows)]
            subc_os::protect_current_thread().unwrap_or_else(|_| std::process::abort());
            let result = work();
            drop(occupied);
            let _ = send.send(result);
        };
        #[cfg(all(windows, feature = "desk-probe", debug_assertions))]
        let worker = cerebellum_windows::desk_trace::carry(worker);
        let worker = std::thread::Builder::new()
            .name("windows-image-identity".into())
            .spawn(worker)
            .map_err(|_| WorkerError::Failed)?;
        track_worker(worker);
        let result = remaining(deadline).and_then(|left| {
            receive.recv_timeout(left).map_err(|error| match error {
                RecvTimeoutError::Timeout => WorkerError::Deadline,
                RecvTimeoutError::Disconnected => WorkerError::Failed,
            })
        });
        if matches!(result, Err(WorkerError::Deadline)) {
            self.abandon(place);
        }
        let result = result?;
        remaining(deadline)?;
        Ok(result)
    }
}

type Compare = fn(&ProgramNames) -> Option<String>;

/// The two package readings that can hang. They are plain functions of names,
/// so a reading that is abandoned holds no handle of the process.
#[derive(Clone, Copy)]
pub(super) struct RecordReads {
    /// See [`PackageReads::registration`].
    pub registration: fn(&str) -> Result<Registration, PackageCheckError>,
    /// See [`PackageReads::compare_program`].
    pub compare_program: fn(&str, &str, Compare) -> Result<Option<String>, PackageCheckError>,
}

/// Prove a packaged process again, right before an action uses it, and take no
/// longer than until `deadline`.
///
/// `process` reads the handle that the action holds, on the action's own
/// thread. Those readings only ask the kernel about an open process and don't
/// hang. `records` runs on `worker`.
pub(super) fn reprove_until(
    process: &mut impl PackageReads,
    records: RecordReads,
    worker: &'static Worker,
    deadline: Instant,
) -> Result<(), PackageCheckError> {
    reprove_package(&mut BoundedReads {
        process,
        records,
        worker,
        deadline,
    })
}

/// The program's kernel name when it is Windows' own frame host.
pub(super) fn frame_host(names: &ProgramNames) -> Option<String> {
    names
        .is_file_in_folder(FRAME_HOST_IMAGE)
        .then(|| names.program.clone())
}

/// Whether the program started as `start` is Windows' own frame host in
/// `system32`, answered by `deadline`. A reading that fails or runs out of
/// time proves nothing and answers no, and so does one that can't start
/// in time because `worker` is occupied.
pub(super) fn runs_frame_host_until(
    start: String,
    system32: String,
    records: RecordReads,
    worker: &'static Worker,
    deadline: Instant,
) -> bool {
    let read = records.compare_program;
    on_local_volume(&start)
        && matches!(
            worker.run(deadline, move || read(&system32, &start, frame_host), drop),
            Ok(Ok(Some(_)))
        )
}

struct BoundedReads<'a, P> {
    process: &'a mut P,
    records: RecordReads,
    worker: &'static Worker,
    deadline: Instant,
}

impl<P> BoundedReads<'_, P> {
    fn run<T: Send + 'static>(
        &self,
        read: impl FnOnce() -> Result<T, PackageCheckError> + Send + 'static,
    ) -> Result<T, PackageCheckError> {
        self.worker
            .run(self.deadline, read, drop)
            .map_err(|error| match error {
                WorkerError::Deadline => PackageCheckError::Deadline,
                WorkerError::Occupied | WorkerError::Failed => PackageCheckError::Unreadable,
            })?
    }
}

impl<P: PackageReads> PackageReads for BoundedReads<'_, P> {
    fn start_time(&mut self) -> Result<u64, PackageCheckError> {
        self.process.start_time()
    }

    fn handle_package(&mut self) -> Result<Option<HandlePackage>, PackageCheckError> {
        self.process.handle_package()
    }

    fn registration(&mut self, full_name: &str) -> Result<Registration, PackageCheckError> {
        let (read, full_name) = (self.records.registration, full_name.to_owned());
        self.run(move || read(&full_name))
    }

    fn start_name(&mut self) -> Result<String, PackageCheckError> {
        self.process.start_name()
    }

    fn compare_program(
        &mut self,
        folder: &str,
        start: &str,
        compare: Compare,
    ) -> Result<Option<String>, PackageCheckError> {
        let read = self.records.compare_program;
        let (folder, start) = (folder.to_owned(), start.to_owned());
        self.run(move || read(&folder, &start, compare))
    }

    fn console_logon(&mut self) -> Result<(), PackageCheckError> {
        self.process.console_logon()
    }
}

#[cfg(test)]
#[path = "bounded_tests.rs"]
mod tests;
