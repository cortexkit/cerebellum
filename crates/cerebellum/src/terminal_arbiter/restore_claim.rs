use super::{RestoreCell, RestoreHost};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

static DECIDING_RESTORES: Mutex<Vec<Instant>> = Mutex::new(Vec::new());

/// Active owner decisions and the monotonic age of the oldest, in milliseconds.
pub(crate) fn deciding_restores() -> (usize, Option<u64>) {
    let active = DECIDING_RESTORES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let oldest_age = active
        .iter()
        .min()
        .map(|at| u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX));
    (active.len(), oldest_age)
}

pub(super) struct DecidingRestore(Instant);

impl DecidingRestore {
    pub(super) fn begin() -> Self {
        let started = Instant::now();
        DECIDING_RESTORES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(started);
        Self(started)
    }
}

impl Drop for DecidingRestore {
    fn drop(&mut self) {
        let mut active = DECIDING_RESTORES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(index) = active.iter().position(|at| *at == self.0) {
            active.swap_remove(index);
        }
    }
}

pub(super) type ClaimedRestore<'a> = (ForgoClaimOnUnwind<'a>, bool, Box<dyn RestoreHost>);

/// The owner has taken the only host. If it unwinds before recording a
/// decision, close the cell without trying another restore write.
pub(super) struct ForgoClaimOnUnwind<'a>(pub(super) &'a RestoreCell);

impl Drop for ForgoClaimOnUnwind<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = catch_unwind(AssertUnwindSafe(|| self.0.forgo()));
        }
    }
}
