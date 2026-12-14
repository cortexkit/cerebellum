use crate::app_state::suspended_launch::{terminate_and_wait, EXIT_WAIT_MS};
use cerebellum_windows::SuspendedProcess;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const MAX_PENDING: usize = 16;
static PENDING: AtomicUsize = AtomicUsize::new(0);

/// Count retained creation handles for rejected launches whose exit was not confirmed.
pub fn pending_reap_count() -> usize {
    PENDING.load(Ordering::Relaxed)
}

#[derive(Default)]
pub(super) struct ReapQueue(Mutex<State>);

#[derive(Default)]
struct State {
    pending: Vec<SuspendedProcess>,
    reserved: usize,
}

impl ReapQueue {
    pub(super) fn reserve(&self) -> Option<ReapSlot<'_>> {
        let mut state = self.0.lock().unwrap();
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
    pub(super) fn retain(mut self, child: SuspendedProcess) {
        let mut state = self.0.take().unwrap().0.lock().unwrap();
        state.reserved -= 1;
        state.pending.push(child);
        PENDING.fetch_add(1, Ordering::Relaxed);
    }
}

impl Drop for ReapSlot<'_> {
    fn drop(&mut self) {
        if let Some(queue) = self.0 {
            queue.0.lock().unwrap().reserved -= 1;
        }
    }
}
