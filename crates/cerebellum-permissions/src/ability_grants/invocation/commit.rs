use std::sync::Arc;

use super::CommitRefused;

pub type CommitFacts = cerebellum_core::call::CommitFacts<CommitRefused>;
pub type CommitRefusals = cerebellum_core::call::CommitRefusals<CommitRefused>;

tokio::task_local! {
    pub static BLOCK_COMMIT: Arc<CommitFacts>;
}

pub fn current() -> CommitRefusals {
    CommitRefusals::new(BLOCK_COMMIT.try_with(Arc::clone).ok())
}
