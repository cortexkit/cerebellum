//! Owns the computer journal and custody on a single native thread.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

#[cfg(target_os = "macos")]
use cerebellum_macos::ManualAccessibilityScope;

use super::{
    note_reservation_cleanup_failure, ComputerAudit, ComputerAuditError, ComputerPlaneDescriptor,
};
use cerebellum_core::journal::{
    ActionObligationId, DispatchCommitmentToken, JournalError, JournalIdentity, JournalStorage,
    Redactor, ReservationHandle, SeverityTaxonomy,
};

const MAX_SLOTS: usize = 128;
const UNAVAILABLE: ComputerAuditError = ComputerAuditError::BindingUnavailable;
static WRITER_FAILURES: AtomicU64 = AtomicU64::new(0);
static PROCESS_SHUTDOWN: LazyLock<Arc<AuditShutdown>> = LazyLock::new(Arc::default);

pub fn process_audit_shutdown() -> Arc<AuditShutdown> {
    PROCESS_SHUTDOWN.clone()
}

pub fn audit_writer_failures() -> u64 {
    WRITER_FAILURES.load(Ordering::Relaxed)
}

/// Wakes native reply waiters at process shutdown, independently of storage.
/// The queued work does not belong to the waiters and is not cancelled.
#[derive(Default)]
pub struct AuditShutdown {
    stopped: AtomicBool,
    pending: AtomicUsize,
    lock: Mutex<()>,
    change: Condvar,
}

impl AuditShutdown {
    /// Include accepted work on a separate native queue in the same drain.
    pub fn track(self: &Arc<Self>) -> AuditPending {
        self.pending.fetch_add(1, Ordering::AcqRel);
        AuditPending(self.clone())
    }

    pub fn stop_waiting(&self) {
        self.stopped.store(true, Ordering::Release);
        self.wake();
    }

    pub fn drain(&self, bound: Duration) -> bool {
        let (_lock, _) = self
            .change
            .wait_timeout_while(self.lock.lock().unwrap(), bound, |_| {
                self.pending.load(Ordering::Acquire) != 0
            })
            .unwrap();
        self.pending.load(Ordering::Acquire) == 0
    }

    fn expired(&self, deadline: Option<Instant>) -> bool {
        self.stopped.load(Ordering::Acquire) || deadline.is_some_and(|end| Instant::now() >= end)
    }

    fn wake(&self) {
        let _lock = self.lock.lock().unwrap();
        self.change.notify_all();
    }
}

#[must_use = "keep the guard until the accepted work has finished or been refused"]
pub struct AuditPending(Arc<AuditShutdown>);

impl Drop for AuditPending {
    fn drop(&mut self) {
        self.0.pending.fetch_sub(1, Ordering::AcqRel);
        self.0.wake();
    }
}

type Job<R, T, S> = Box<dyn FnOnce(&mut ComputerAudit<R, T, S>) + Send>;
type Final<R, T, S, X> =
    Box<dyn FnOnce(&mut ComputerAudit<R, T, S>, X) -> Result<(), ComputerAuditError> + Send>;

struct CommitCleanup {
    rejected: Vec<u8>,
    abandoned: Vec<u8>,
    context: Vec<u8>,
    use_reserved_slot: bool,
}

/// Holds one queue slot through completion, even if the caller goes away.
struct Slot {
    occupied: Arc<AtomicUsize>,
    // A native call can still own the reservation, with no request queued.
    // Bounded shutdown also gives it a chance to submit the final.
    _pending: AuditPending,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.occupied.fetch_sub(1, Ordering::AcqRel);
    }
}

pub type SharedAudit<R, T, S> = Arc<AuditWriter<R, T, S>>;

pub struct AuditWriter<R: Redactor, T: SeverityTaxonomy, S: JournalStorage> {
    jobs: mpsc::Sender<Job<R, T, S>>,
    shutdown: Arc<AuditShutdown>,
    failed: Arc<AtomicBool>,
    occupied: Arc<AtomicUsize>,
    finals: Mutex<BTreeMap<ActionObligationId, Slot>>,
}

fn fail(failed: &AtomicBool) {
    if !failed.swap(true, Ordering::AcqRel) {
        WRITER_FAILURES.fetch_add(1, Ordering::Relaxed);
    }
}

pub struct AuditReply<X> {
    reply: oneshot::Receiver<Result<X, ComputerAuditError>>,
    shutdown: Arc<AuditShutdown>,
}

impl<X> AuditReply<X> {
    pub async fn receive(self) -> Result<X, ComputerAuditError> {
        self.reply.await.unwrap_or(Err(UNAVAILABLE))
    }

    /// Detached reporting threads wait for the real result even during drain.
    /// Do not use this from a runtime thread or a runtime-owned blocking task.
    pub fn wait_for_completion(self) -> Result<X, ComputerAuditError> {
        self.reply.blocking_recv().unwrap_or(Err(UNAVAILABLE))
    }

    pub fn wait(mut self, deadline: Option<Instant>) -> Result<X, ComputerAuditError> {
        let shutdown = &self.shutdown;
        let mut lock = shutdown.lock.lock().unwrap();
        loop {
            if shutdown.expired(deadline) {
                return Err(UNAVAILABLE);
            }
            match self.reply.try_recv() {
                Ok(result) => return result,
                Err(oneshot::error::TryRecvError::Closed) => return Err(UNAVAILABLE),
                Err(oneshot::error::TryRecvError::Empty) => {}
            }
            lock = if let Some(end) = deadline {
                shutdown
                    .change
                    .wait_timeout(lock, end.saturating_duration_since(Instant::now()))
                    .unwrap()
                    .0
            } else {
                shutdown.change.wait(lock).unwrap()
            };
        }
    }
}

/// A buffered acknowledgement still has an owner. Dropping it without taking
/// the value submits the row's terminal transition back to the same FIFO.
pub struct Claim<X> {
    release: Option<Box<dyn FnOnce() + Send>>,
    value: Option<X>,
}

impl<X> Claim<X> {
    pub fn take(mut self) -> X {
        self.release = None;
        self.value.take().unwrap()
    }
}

impl<X> Drop for Claim<X> {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

impl<R, T, S> AuditWriter<R, T, S>
where
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
{
    pub fn start(audit: ComputerAudit<R, T, S>) -> SharedAudit<R, T, S> {
        Self::with_shutdown(audit, process_audit_shutdown())
    }

    #[doc(hidden)]
    pub fn with_shutdown(
        mut audit: ComputerAudit<R, T, S>,
        shutdown: Arc<AuditShutdown>,
    ) -> SharedAudit<R, T, S> {
        let (jobs, queue) = mpsc::channel::<Job<R, T, S>>();
        let failed = Arc::new(AtomicBool::new(false));
        let status = failed.clone();
        let wake = shutdown.clone();
        let thread = std::thread::Builder::new()
            .name("computer-audit".into())
            .spawn(move || {
                #[cfg(windows)]
                subc_os::protect_current_thread().unwrap_or_else(|_| std::process::abort());
                for job in queue {
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut audit)))
                        .is_err()
                    {
                        fail(&status);
                        wake.wake();
                    }
                }
            });
        if thread.is_err() {
            fail(&failed);
        }
        Arc::new(Self {
            jobs,
            shutdown,
            failed,
            occupied: Arc::default(),
            finals: Mutex::default(),
        })
    }

    fn slot(&self) -> Option<Slot> {
        self.occupied
            .try_update(Ordering::AcqRel, Ordering::Relaxed, |count| {
                (count < MAX_SLOTS).then_some(count + 1)
            })
            .ok()?;
        Some(Slot {
            occupied: self.occupied.clone(),
            _pending: self.shutdown.track(),
        })
    }

    fn submit<X: Send + 'static>(
        &self,
        slot: Option<Slot>,
        step: impl FnOnce(
                &mut ComputerAudit<R, T, S>,
                &dyn Fn() -> bool,
                Slot,
            ) -> Result<X, ComputerAuditError>
            + Send
            + 'static,
        deadline: Option<Instant>,
    ) -> AuditReply<X> {
        let (send, reply) = oneshot::channel();
        if let Some(slot) = slot {
            let shutdown = self.shutdown.clone();
            let status = self.failed.clone();
            let pending = shutdown.track();
            // The codec reads scoped evidence, but the platform read ran on
            // the submitting thread. Give each job only its own evidence.
            #[cfg(target_os = "macos")]
            let accessibility = ManualAccessibilityScope::current_with_pid();
            let job = move |audit: &mut ComputerAudit<R, T, S>| {
                let _pending = pending;
                #[cfg(target_os = "macos")]
                let _accessibility = accessibility
                    .map(|(pid, status)| ManualAccessibilityScope::new(pid, Some(status)));
                let live = || !send.is_closed() && !shutdown.expired(deadline);
                let result = step(audit, &live, slot);
                if matches!(
                    result,
                    Err(ComputerAuditError::Journal(
                        JournalError::StorageUnavailable | JournalError::FinalizationPending
                    ))
                ) {
                    fail(&status);
                }
                // Sending an unclaimed value drops it here if the waiter left.
                let _ = send.send(result);
            };
            if self.jobs.send(Box::new(job)).is_err() {
                fail(&self.failed);
            }
        }
        AuditReply {
            reply,
            shutdown: self.shutdown.clone(),
        }
    }

    /// Bounded work that creates no obligation for a later request. The
    /// closure can read or write, but must settle any rows it opens itself.
    pub fn request<X: Send + 'static>(
        &self,
        step: impl FnOnce(&mut ComputerAudit<R, T, S>) -> Result<X, ComputerAuditError> + Send + 'static,
    ) -> AuditReply<X> {
        self.submit(self.slot(), move |audit, _, _slot| step(audit), None)
    }

    /// Run self-contained work only while a new reservation or custody step
    /// can still be accepted. If it starts, its own terminal write runs even
    /// if the acknowledgment is abandoned.
    pub fn transaction<X: Send + 'static>(
        &self,
        deadline: Option<Instant>,
        step: impl FnOnce(&mut ComputerAudit<R, T, S>) -> Result<X, ComputerAuditError> + Send + 'static,
    ) -> AuditReply<X> {
        let failed = self.failed.clone();
        self.submit(
            self.slot(),
            move |audit, live, _slot| {
                if !live() || failed.load(Ordering::Acquire) {
                    return Err(UNAVAILABLE);
                }
                step(audit)
            },
            deadline,
        )
    }

    pub fn finalize<X: Send + 'static>(
        &self,
        id: ActionObligationId,
        deadline: Option<Instant>,
        step: impl FnOnce(&mut ComputerAudit<R, T, S>, &dyn Fn() -> bool) -> Result<X, ComputerAuditError>
            + Send
            + 'static,
    ) -> AuditReply<X> {
        let slot = self.finals.lock().unwrap().remove(&id);
        self.submit(
            slot,
            move |audit, live, _slot| {
                step(audit, live).inspect_err(|_| note_reservation_cleanup_failure())
            },
            deadline,
        )
    }

    fn claim<X: Copy + Send + 'static>(
        self: &Arc<Self>,
        value: X,
        id: ActionObligationId,
        release: Final<R, T, S, X>,
    ) -> Claim<X> {
        let writer = self.clone();
        Claim {
            value: Some(value),
            release: Some(Box::new(move || {
                writer.finalize(id, None, move |audit, _| release(audit, value));
            })),
        }
    }

    pub fn reserve(
        self: &Arc<Self>,
        deadline: Option<Instant>,
        identity: JournalIdentity,
        descriptor: ComputerPlaneDescriptor,
        release: impl FnOnce(&mut ComputerAudit<R, T, S>, ReservationHandle) -> Result<(), ComputerAuditError>
            + Send
            + 'static,
    ) -> AuditReply<Claim<ReservationHandle>> {
        let slot = (!self.failed.load(Ordering::Acquire) && !self.shutdown.expired(deadline))
            .then(|| self.slot())
            .flatten();
        let writer = self.clone();
        self.submit(
            slot,
            move |audit, live, slot| {
                if !live() || writer.failed.load(Ordering::Acquire) {
                    return Err(UNAVAILABLE);
                }
                let handle = audit.reserve(identity, descriptor)?;
                let id = handle.action_obligation_id();
                writer.finals.lock().unwrap().insert(id, slot);
                let claim = writer.claim(handle, id, Box::new(release));
                if !live() {
                    drop(claim);
                    return Err(UNAVAILABLE);
                }
                Ok(claim)
            },
            deadline,
        )
    }

    pub fn commit_intent(
        self: &Arc<Self>,
        deadline: Option<Instant>,
        handle: ReservationHandle,
        step: impl FnOnce(
                &mut ComputerAudit<R, T, S>,
            ) -> Result<DispatchCommitmentToken, ComputerAuditError>
            + Send
            + 'static,
        rejected: Vec<u8>,
        abandoned: Vec<u8>,
    ) -> AuditReply<Claim<DispatchCommitmentToken>> {
        self.commit(
            deadline,
            handle,
            step,
            CommitCleanup {
                rejected,
                abandoned,
                context: Vec::new(),
                use_reserved_slot: false,
            },
        )
    }

    /// Mark an app-granted dispatch before its platform effect. The marker
    /// borrows the reservation's terminal slot, even when the queue is full.
    pub fn commit_app_grant_dispatch(
        self: &Arc<Self>,
        deadline: Option<Instant>,
        handle: ReservationHandle,
        dispatch: super::TypedDispatchMaterial,
        abandoned: Vec<u8>,
        context: Vec<u8>,
    ) -> AuditReply<Claim<DispatchCommitmentToken>> {
        self.commit(
            deadline,
            handle,
            move |audit| audit.commit_dispatched(handle, &dispatch, b"app_grant".to_vec(), None),
            CommitCleanup {
                rejected: br#"{"outcome":"dispatch_stopped"}"#.to_vec(),
                abandoned,
                context,
                use_reserved_slot: true,
            },
        )
    }

    fn commit(
        self: &Arc<Self>,
        deadline: Option<Instant>,
        handle: ReservationHandle,
        step: impl FnOnce(
                &mut ComputerAudit<R, T, S>,
            ) -> Result<DispatchCommitmentToken, ComputerAuditError>
            + Send
            + 'static,
        cleanup: CommitCleanup,
    ) -> AuditReply<Claim<DispatchCommitmentToken>> {
        let CommitCleanup {
            rejected,
            abandoned,
            context,
            use_reserved_slot,
        } = cleanup;
        let id = handle.action_obligation_id();
        let writer = self.clone();
        let reject = move || {
            writer.finalize(id, None, move |audit, _| {
                audit.finalize_rejected(handle, rejected).map(drop)
            });
        };
        let slot = if use_reserved_slot {
            self.finals.lock().unwrap().remove(&id)
        } else {
            self.slot()
        };
        if slot.is_none() {
            if !use_reserved_slot {
                reject();
            }
            return self.submit(None, |_, _, _| unreachable!(), deadline);
        }
        let writer = self.clone();
        self.submit(
            slot,
            move |audit, live, slot| {
                // An app-granted dispatch may borrow its terminal slot for the marker.
                // Return ownership before any result can enqueue a terminal step.
                let _ordinary_slot = if use_reserved_slot {
                    writer.finals.lock().unwrap().insert(id, slot);
                    None
                } else {
                    Some(slot)
                };
                if !live() || writer.failed.load(Ordering::Acquire) {
                    reject();
                    return Err(UNAVAILABLE);
                }
                match step(audit) {
                    Ok(token) => {
                        let claim = writer.claim(
                            token,
                            id,
                            Box::new(move |audit, token| {
                                audit
                                    .finalize_dispatched(token, abandoned, context)
                                    .map(drop)
                            }),
                        );
                        if !live() {
                            drop(claim);
                            return Err(UNAVAILABLE);
                        }
                        Ok(claim)
                    }
                    Err(error) => {
                        // Persistence may have changed state before returning an
                        // error. Don't guess which transition can follow it.
                        writer.finals.lock().unwrap().remove(&id);
                        Err(error)
                    }
                }
            },
            deadline,
        )
    }
}
