use std::sync::{Arc, RwLock};

use super::records::AppliedSnapshot;

// Instead of a lock-free pointer, a private lock protects only cloning or replacing an
// immutable Arc. A guard cannot reach a caller or span any other lock, I/O or await, so
// even readers holding the grant-store lock cannot invert the lock order.
pub(super) struct PublishedSnapshot(RwLock<Arc<AppliedSnapshot>>);

impl PublishedSnapshot {
    pub(super) fn new(snapshot: AppliedSnapshot) -> Self {
        Self(RwLock::new(Arc::new(snapshot)))
    }

    pub(super) fn get(&self) -> Arc<AppliedSnapshot> {
        Arc::clone(
            &self
                .0
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    pub(super) fn publish(&self, snapshot: Arc<AppliedSnapshot>) {
        *self
            .0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }
}
