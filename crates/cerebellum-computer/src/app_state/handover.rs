//! Whether an element action reached its application.
//!
//! Sending an action can be followed by more checks (is the window still
//! there, is the process still the same one, did the answer come in time), and
//! the action itself can make them fail: Send closes its own window. Once the
//! application has the action, such a failure must never read as "nothing was
//! done", because the agent would then send the message or the order twice.
//! So an action runs inside [`Handover::act`], and every error it ends with
//! passes through there.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::source::ElementActionError;

#[derive(Default)]
struct Progress {
    sent: AtomicBool,
    accepted: AtomicBool,
}

/// How far one action got. Only [`Handover::act`] makes one, so code that
/// needs one to send an action cannot return its errors any other way. Clones
/// share the progress: the caller can stop waiting for the thread that sends.
#[derive(Clone)]
pub struct Handover(Arc<Progress>);

impl Handover {
    /// Run one action, from its checks before sending to its checks after.
    ///
    /// An error from before the application was given the action is returned
    /// as it is. After that it becomes [`ElementActionError::Indeterminate`],
    /// unless the platform had already said that the application accepted the
    /// action: a later check that fails does not take that back.
    pub fn act(
        action: impl FnOnce(&Self) -> Result<(), ElementActionError>,
    ) -> Result<(), ElementActionError> {
        let handover = Self(Arc::default());
        action(&handover).or_else(|error| {
            if handover.0.accepted.load(Ordering::SeqCst) {
                Ok(())
            } else if handover.0.sent.load(Ordering::SeqCst) {
                Err(ElementActionError::Indeterminate)
            } else {
                Err(error)
            }
        })
    }

    /// Give the application the action. `call` runs its argument after the last
    /// check that can still refuse, and in any case before it returns an error
    /// of the platform call that sends the action. It returns `Ok` only when
    /// that platform call reported success.
    pub fn send<E>(&self, call: impl FnOnce(&dyn Fn()) -> Result<(), E>) -> Result<(), E> {
        call(&|| self.0.sent.store(true, Ordering::SeqCst))?;
        self.0.accepted.store(true, Ordering::SeqCst);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ElementActionError::{Failed, Gone, Indeterminate, NotPermitted, Unsupported};

    #[test]
    fn only_an_error_from_before_the_handover_keeps_its_own_words() {
        for error in [Gone, NotPermitted, Unsupported, Failed] {
            assert_eq!(Handover::act(|_| Err(error)), Err(error));
            // The last check before the platform call refused.
            assert_eq!(
                Handover::act(|handover| handover.send(|_| Err(error))),
                Err(error)
            );
            // The platform call itself failed, or its answer never came.
            assert_eq!(
                Handover::act(|handover| handover.send(|sending| {
                    sending();
                    Err(error)
                })),
                Err(Indeterminate),
                "{error:?}"
            );
        }
    }

    #[test]
    fn an_accepted_action_stays_done_when_its_window_is_gone_afterwards() {
        assert_eq!(
            Handover::act(|handover| {
                handover.send(|sending| {
                    sending();
                    Ok::<_, ElementActionError>(())
                })?;
                Err(Gone)
            }),
            Ok(())
        );
    }

    #[test]
    fn a_wait_that_ends_while_another_thread_is_sending_is_indeterminate() {
        let (sent, was_sent) = std::sync::mpsc::channel();
        let (answer, answered) = std::sync::mpsc::channel::<()>();
        let result = Handover::act(|handover| {
            let handover = handover.clone();
            std::thread::spawn(move || {
                let _ = handover.send(|sending| {
                    sending();
                    sent.send(()).unwrap();
                    // The application answers only after the caller gave up.
                    answered.recv().map_err(|_| ())
                });
            });
            was_sent.recv().unwrap();
            Err(Failed)
        });
        assert_eq!(result, Err(Indeterminate));
        answer.send(()).unwrap();
    }
}
