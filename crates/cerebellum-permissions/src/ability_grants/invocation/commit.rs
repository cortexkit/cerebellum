use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, OnceLock,
};

use super::CommitRefused;

tokio::task_local! {
    pub static BLOCK_COMMIT: Arc<CommitFacts>;
}

#[derive(Default)]
pub struct CommitFacts {
    refusal: OnceLock<CommitRefused>,
    mutation_committed: AtomicBool,
}

impl CommitFacts {
    pub fn refusal(&self) -> Option<CommitRefused> {
        self.refusal.get().copied()
    }

    pub fn mutation_committed(&self) -> bool {
        self.mutation_committed.load(Ordering::Acquire)
    }
}

/// A guarded dispatch's typed refusal, carried into the blocking job that
/// checks the live target. The plane still returns its normal reply.
pub struct CommitRefusals(Option<Arc<CommitFacts>>);

impl CommitRefusals {
    pub fn current() -> Self {
        Self(BLOCK_COMMIT.try_with(Arc::clone).ok())
    }

    pub fn record_before_input(&self, refusal: CommitRefused) {
        if let Some(slot) = &self.0 {
            let _ = slot.refusal.set(refusal);
        }
    }

    pub fn record_mutation_commit(&self) {
        if let Some(slot) = &self.0 {
            slot.mutation_committed.store(true, Ordering::Release);
        }
    }
}
