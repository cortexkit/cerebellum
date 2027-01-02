//! Mail's process-wide Automation question.

pub use crate::automation_question::{Busy, Check, Question};

#[cfg(all(
    target_os = "macos",
    any(
        mail_source_reviewed,
        mail_command_worker,
        all(any(test, ability_fixtures), mail_reviewed)
    )
))]
pub static QUESTION: std::sync::LazyLock<std::sync::Arc<Question>> =
    std::sync::LazyLock::new(std::sync::Arc::default);
