use super::daemon::SdkChild;
use crate::app_state::daemon_launch::{DaemonReap, Reap};
use crate::app_state::suspended_launch::{terminate_and_wait, ExitCleanup, EXIT_WAIT_MS};
use cerebellum_windows::SuspendedProcess;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const MAX_PENDING: usize = 16;
static PENDING: AtomicUsize = AtomicUsize::new(0);

/// Count retained creation handles for rejected launches whose exit was not confirmed.
pub fn pending_reap_count() -> usize {
    PENDING.load(Ordering::Relaxed)
}

#[derive(Default)]
pub(super) struct ReapQueue(Mutex<State>);

struct State {
    pending: Vec<Entry>,
    reserved: usize,
}

impl Default for State {
    fn default() -> Self {
        Self {
            pending: Vec::with_capacity(MAX_PENDING),
            reserved: 0,
        }
    }
}

enum Entry {
    InJob(SuspendedProcess),
    #[allow(dead_code)] // Not yet reachable from open_app.
    Daemon(DaemonReap<SdkChild>),
}

impl ExitCleanup for Entry {
    fn terminate(&self) -> io::Result<()> {
        match self {
            Self::InJob(child) => child.terminate(),
            Self::Daemon(child) => child.terminate(),
        }
    }

    fn wait_for_exit(&mut self, timeout_ms: u32) -> io::Result<bool> {
        match self {
            Self::InJob(child) => ExitCleanup::wait_for_exit(child, timeout_ms),
            Self::Daemon(child) => child.wait_for_exit(timeout_ms),
        }
    }
}

impl ReapQueue {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(all(test, feature = "desk-probe", debug_assertions))]
    pub(super) fn contains_child(&self, pid: u32) -> bool {
        self.state()
            .pending
            .iter()
            .any(|entry| matches!(entry, Entry::InJob(child) if child.process().pid() == pid))
    }

    pub(super) fn reserve(&self) -> Option<ReapSlot<'_>> {
        let mut state = self.state();
        // Check for exits on launch, not on a background poller. Do not spend
        // the next launch's deadline waiting for unrelated children to exit.
        state.pending.retain_mut(|child| {
            let exited = terminate_and_wait(child, 0);
            if exited {
                PENDING.fetch_sub(1, Ordering::Relaxed);
            }
            !exited
        });
        if state.pending.len() + state.reserved >= MAX_PENDING {
            return None;
        }
        // Reserve before creating a child so even concurrent rejections can
        // never leave the launcher with more handles than the queue can own.
        state.reserved += 1;
        Some(ReapSlot(Some(self)))
    }
}

impl Drop for ReapQueue {
    fn drop(&mut self) {
        let state = self.0.get_mut().unwrap_or_else(|err| err.into_inner());
        let end = Instant::now() + Duration::from_millis(u64::from(EXIT_WAIT_MS));
        for mut child in state.pending.drain(..) {
            let remaining = end.saturating_duration_since(Instant::now()).as_millis() as u32;
            terminate_and_wait(&mut child, remaining);
            PENDING.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

pub(super) struct ReapSlot<'a>(Option<&'a ReapQueue>);

impl ReapSlot<'_> {
    pub(super) fn retain(self, child: SuspendedProcess) {
        self.push(Entry::InJob(child));
    }

    fn push(mut self, entry: Entry) {
        let mut state = self.0.unwrap().state();
        state.pending.push(entry);
        state.reserved -= 1;
        self.0 = None;
        PENDING.fetch_add(1, Ordering::Relaxed);
    }
}

impl Reap<SdkChild> for ReapSlot<'_> {
    fn retain(self, child: DaemonReap<SdkChild>) {
        self.push(Entry::Daemon(child));
    }
}

impl Drop for ReapSlot<'_> {
    fn drop(&mut self) {
        if let Some(queue) = self.0 {
            queue.state().reserved -= 1;
        }
    }
}
