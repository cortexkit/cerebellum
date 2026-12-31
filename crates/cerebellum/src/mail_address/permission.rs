//! The macOS Automation question shared by callers of the Notes worker.

use std::{sync::Arc, thread, time::Instant};

use tokio::sync::watch;

use super::State;

/// Reading the permission and asking for it. Neither starts Mail or sends it
/// an event.
pub(crate) trait MailPermission: Send + Sync + 'static {
    /// Never makes macOS ask.
    fn state(&self) -> State;
    /// Makes macOS ask and waits for the person's answer, however long it
    /// takes.
    fn ask(&self);
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Phase {
    Idle,
    /// Reading whether macOS has to ask at all.
    Checking,
    /// The question may be on the person's screen.
    Asking,
}

/// Keeps callers from opening duplicate Automation prompts or querying the
/// permission while macOS is waiting for the person.
pub(crate) struct Question {
    mail: Arc<dyn MailPermission>,
    phase: Arc<watch::Sender<Phase>>,
    thread_name: &'static str,
}

/// Ends the question however its thread ends.
struct Ends(Arc<watch::Sender<Phase>>);

impl Drop for Ends {
    fn drop(&mut self) {
        self.0.send_replace(Phase::Idle);
    }
}

impl Question {
    pub(crate) fn for_store(mail: Arc<dyn MailPermission>, thread_name: &'static str) -> Self {
        Self {
            mail,
            phase: Arc::new(watch::Sender::new(Phase::Idle)),
            thread_name,
        }
    }

    pub(crate) fn is_pending(&self) -> bool {
        *self.phase.borrow() != Phase::Idle
    }

    fn start(&self) {
        let begins = self.phase.send_if_modified(|phase| {
            let idle = *phase == Phase::Idle;
            if idle {
                *phase = Phase::Checking;
            }
            idle
        });
        if !begins {
            return;
        }
        let ends = Ends(Arc::clone(&self.phase));
        let mail = Arc::clone(&self.mail);
        // If no thread can start, dropping `ends` lets a later call try again.
        let _ = thread::Builder::new()
            .name(self.thread_name.into())
            .spawn(move || {
                if mail.state() == State::NotAskedYet {
                    ends.0.send_replace(Phase::Asking);
                    mail.ask();
                }
            });
    }

    /// Waits until the question has an answer. On timeout, the question stays
    /// open so the person can still answer it.
    pub(crate) async fn ask_and_wait(&self, end: Instant) -> bool {
        let mut phase = self.phase.subscribe();
        self.start();
        let answered = phase.wait_for(|phase| *phase == Phase::Idle);
        tokio::time::timeout_at(end.into(), answered)
            .await
            .is_ok_and(|answered| answered.is_ok())
    }
}
