use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, OnceLock,
};

use super::CommitRefused;

tokio::task_local! {
    pub(crate) static BLOCK_COMMIT: Arc<CommitFacts>;
}

#[derive(Default)]
pub(crate) struct CommitFacts {
    refusal: OnceLock<CommitRefused>,
    mutation_committed: AtomicBool,
}

impl CommitFacts {
    pub(crate) fn refusal(&self) -> Option<CommitRefused> {
        self.refusal.get().copied()
    }

    pub(crate) fn mutation_committed(&self) -> bool {
        self.mutation_committed.load(Ordering::Acquire)
    }
}

/// A guarded dispatch's typed refusal, carried into the blocking job that
/// checks the live target. The plane still returns its normal reply.
pub(crate) struct CommitRefusals(Option<Arc<CommitFacts>>);

impl CommitRefusals {
    pub(crate) fn current() -> Self {
        Self(BLOCK_COMMIT.try_with(Arc::clone).ok())
    }

    pub(crate) fn record_before_input(&self, refusal: CommitRefused) {
        if let Some(slot) = &self.0 {
            let _ = slot.refusal.set(refusal);
        }
    }

    pub(crate) fn record_mutation_commit(&self) {
        if let Some(slot) = &self.0 {
            slot.mutation_committed.store(true, Ordering::Release);
        }
    }
}
