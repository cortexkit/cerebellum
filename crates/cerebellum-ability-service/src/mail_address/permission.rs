//! The macOS Automation question shared by callers of the Notes worker.

use std::{sync::Arc, time::Instant};

use super::{automation, State};

/// Reading the permission and asking for it. Neither starts Mail or sends it
/// an event.
pub(crate) trait MailPermission: Send + Sync + 'static {
    /// Never makes macOS ask.
    fn state(&self) -> State;
    /// Makes macOS ask and waits for the person's answer, however long it
    /// takes.
    fn ask(&self);
}

/// Keeps callers from opening duplicate Automation prompts or querying the
/// permission while macOS is waiting for the person.
pub(crate) struct Question {
    mail: Arc<dyn MailPermission>,
    question: Arc<automation::Question>,
    thread_name: &'static str,
}

impl Question {
    pub(crate) fn for_store(mail: Arc<dyn MailPermission>, thread_name: &'static str) -> Self {
        Self {
            mail,
            question: Arc::default(),
            thread_name,
        }
    }

    pub(crate) fn state(&self) -> Arc<automation::Question> {
        Arc::clone(&self.question)
    }

    pub(crate) fn is_pending(&self) -> bool {
        self.question.is_pending()
    }

    /// Waits until the question has an answer. On timeout, the question stays
    /// open so the person can still answer it.
    pub(crate) async fn ask_and_wait(&self, end: Instant) -> bool {
        if let Ok(check) = self.question.check() {
            let mail = Arc::clone(&self.mail);
            if check
                .start(self.thread_name, move |check| {
                    if mail.state() == State::NotAskedYet {
                        check.asking();
                        mail.ask();
                    }
                })
                .is_err()
            {
                return false;
            }
        }
        self.question.wait_until_idle(end.into()).await
    }
}
