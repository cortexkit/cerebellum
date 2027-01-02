//! Coordinates Apple's blocking Automation questions with passive permission reads.

use std::{sync::Arc, thread};

use tokio::sync::{oneshot, watch};
#[cfg(any(
    mail_command_worker,
    all(any(test, ability_fixtures), mail_reviewed),
    target_os = "macos",
    all(
        unix,
        photoshop_export_reviewed,
        any(test, ability_fixtures, app_commands_test_support)
    )
))]
use tokio::time::{timeout_at, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Busy {
    Checking,
    Asking,
}

#[derive(Default)]
pub struct Question(watch::Sender<Option<Busy>>);

impl Question {
    pub fn check(self: &Arc<Self>) -> Result<Check, Busy> {
        let mut previous = None;
        self.0.send_if_modified(|busy| {
            previous = *busy;
            if busy.is_some() {
                return false;
            }
            *busy = Some(Busy::Checking);
            true
        });
        previous.map_or_else(
            || {
                Ok(Check {
                    question: Arc::clone(self),
                })
            },
            Err,
        )
    }

    #[cfg(all(target_os = "macos", notes_reviewed))]
    pub(crate) fn is_pending(&self) -> bool {
        self.0.borrow().is_some()
    }

    #[cfg(any(mail_command_worker, all(any(test, ability_fixtures), mail_reviewed)))]
    pub(crate) fn is_asking(&self) -> bool {
        *self.0.borrow() == Some(Busy::Asking)
    }

    #[cfg(any(
        all(any(test, ability_fixtures), mail_reviewed),
        all(
            unix,
            photoshop_export_reviewed,
            any(test, ability_fixtures, app_commands_test_support)
        )
    ))]
    pub fn waiters(&self) -> usize {
        self.0.receiver_count()
    }

    /// Dropping or timing out this wait doesn't close the person's question.
    #[cfg(any(
        mail_command_worker,
        all(any(test, ability_fixtures), mail_reviewed),
        target_os = "macos",
        all(
            unix,
            photoshop_export_reviewed,
            any(test, ability_fixtures, app_commands_test_support)
        )
    ))]
    pub(crate) async fn wait_until_idle(&self, end: Instant) -> bool {
        let mut phase = self.0.subscribe();
        timeout_at(end, phase.wait_for(Option::is_none))
            .await
            .is_ok_and(|ready| ready.is_ok())
    }
}

pub struct Check {
    question: Arc<Question>,
}

impl Check {
    pub fn asking(&self) {
        self.question.0.send_replace(Some(Busy::Asking));
    }

    pub fn start<T: Send + 'static>(
        self,
        name: &str,
        run: impl FnOnce(&Self) -> T + Send + 'static,
    ) -> std::io::Result<oneshot::Receiver<T>> {
        let (answer, result) = oneshot::channel();
        // macOS may wait forever for the person's answer. Keep the question
        // slot on this thread without keeping the caller or connection alive.
        thread::Builder::new().name(name.into()).spawn(move || {
            let _ = answer.send(run(&self));
        })?;
        Ok(result)
    }
}

impl Drop for Check {
    fn drop(&mut self) {
        self.question.0.send_replace(None);
    }
}
