//! macOS's question to the person whether this program may control Mail.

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

/// Asks at most one question at a time for the whole process.
///
/// Two actions may cause it, and both do:
/// - The save of an address in settings, if it was made in the desktop app on
///   this computer. The person sits here and expects the question then. Without
///   it most people would never be asked: an automation's check doesn't ask,
///   so no notice would come, and the Fonso would have no reason to read.
/// - A Fonso's `messages.list` and `messages.get`, because the person may have
///   saved the address on a phone, or while Mail was closed.
///
/// For this ability nothing else asks. A save from a phone or another computer would show the
/// question where maybe nobody sits. Settings pages and the automation's check
/// come by themselves, and nobody waits for them.
///
/// Sending email has actions of its own that can cause the same question: a Fonso's
/// draft or email, but never an automation's.
///
/// Mail has to run for the question. It is never started for that; if it is
/// closed, a later save or read asks. After a "no" macOS doesn't ask again.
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
    pub(super) fn new(mail: Arc<dyn MailPermission>) -> Self {
        Self::for_store(mail, "mail-permission")
    }

    pub(crate) fn for_store(mail: Arc<dyn MailPermission>, thread_name: &'static str) -> Self {
        Self {
            mail,
            phase: Arc::new(watch::Sender::new(Phase::Idle)),
            thread_name,
        }
    }

    /// Whether macOS is waiting for the person's answer. The permission isn't
    /// read then, because macOS may not answer that either.
    pub(super) fn is_open(&self) -> bool {
        *self.phase.borrow() == Phase::Asking
    }

    #[cfg(notes_reviewed)]
    pub(crate) fn is_pending(&self) -> bool {
        *self.phase.borrow() != Phase::Idle
    }

    /// Makes macOS ask if it never did and Mail runs. Returns at once. The
    /// question gets a thread of its own, because it can stay open for days.
    pub(super) fn ask_if_needed(&self) {
        self.start(None, None);
    }

    fn start(
        &self,
        guard: Option<Arc<crate::ability_grants::InvocationGuard>>,
        flight: Option<crate::ability_grants::mail_limit::Flight>,
    ) {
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
                let _flight = flight;
                if mail.state() == State::NotAskedYet {
                    // This is a separate native question. An ending during
                    // the state check must not open the permission prompt.
                    let _ask = match guard.as_ref().map(|guard| guard.reserve_source()) {
                        Some(Ok(flight)) => flight,
                        Some(Err(_)) => return,
                        None => None,
                    };
                    ends.0.send_replace(Phase::Asking);
                    mail.ask();
                }
            });
    }

    #[cfg(test)]
    pub(super) async fn ended(&self) {
        let mut phase = self.phase.subscribe();
        let _ = phase.wait_for(|phase| *phase == Phase::Idle).await;
    }

    /// Like `ask_if_needed`, and waits until the question has an answer. False
    /// if `end` comes first; the question stays open then.
    pub(crate) async fn ask_and_wait(
        &self,
        end: Option<Instant>,
        guard: Option<Arc<crate::ability_grants::InvocationGuard>>,
        flight: Option<crate::ability_grants::mail_limit::Flight>,
    ) -> bool {
        let mut phase = self.phase.subscribe();
        self.start(guard, flight);
        let answered = phase.wait_for(|phase| *phase == Phase::Idle);
        match end {
            Some(end) => tokio::time::timeout_at(end.into(), answered)
                .await
                .is_ok_and(|answered| answered.is_ok()),
            None => answered.await.is_ok(),
        }
    }
}
