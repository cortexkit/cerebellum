use std::{
    cell::Cell,
    panic::{self, AssertUnwindSafe},
    sync::{mpsc, Once},
    thread,
    time::Instant,
};

use crate::{ability::Refusal, mail_address::apple::pause::Pause};

type Work<S> = Box<dyn FnOnce(&mut S, &mut Pause) + Send>;

pub(super) struct Worker<S>(mpsc::Sender<Work<S>>);

pub(super) enum Failure {
    Refused(Refusal),
    Unanswered,
}

impl From<Refusal> for Failure {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

thread_local! {
    static READS_NOTES: Cell<bool> = const { Cell::new(false) };
}

fn shield_notes_text() {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let usual = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            // Panic messages can quote what the thread was reading. Suppress
            // Notes panics on this thread without affecting other workers.
            if !READS_NOTES.try_with(Cell::get).unwrap_or(false) {
                usual(info);
            }
        }));
    });
    READS_NOTES.set(true);
}

impl<S: Send + 'static> Worker<S> {
    pub(super) fn start(mut source: S) -> Result<Self, Refusal> {
        let (sender, jobs) = mpsc::channel::<Work<S>>();
        thread::Builder::new()
            .name("notes".into())
            .spawn(move || {
                shield_notes_text();
                let mut pause = Pause::new(Default::default());
                for job in jobs {
                    if panic::catch_unwind(AssertUnwindSafe(|| job(&mut source, &mut pause)))
                        .is_err()
                    {
                        // A panic may have interrupted a send. Don't immediately
                        // ask Notes again while its answer could still be pending.
                        pause.begin(Instant::now());
                    }
                }
            })
            .map_err(|_| Refusal::SourceFailed)?;
        Ok(Self(sender))
    }

    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    pub(super) fn submit(
        &self,
        work: impl FnOnce(&mut S, &mut Pause) + Send + 'static,
    ) -> Result<(), Refusal> {
        self.0
            .send(Box::new(work))
            .map_err(|_| Refusal::SourceFailed)
    }

    /// The caller holds its source lease until the question really returns,
    /// even if the outer request hits its deadline or is stopped.
    pub(super) fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut S) -> Result<T, Failure> + Send + 'static,
    ) -> Result<T, Refusal> {
        let (answer, receive) = mpsc::sync_channel(1);
        self.0
            .send(Box::new(move |source, pause| {
                let _ = answer.send(if pause.holds(Instant::now()) {
                    Err(Refusal::NotesUnresponsive)
                } else {
                    match work(source) {
                        Ok(value) => {
                            pause.answered();
                            Ok(value)
                        }
                        Err(Failure::Refused(refusal)) => {
                            if matches!(refusal, Refusal::ItemNotFound | Refusal::ScopeStale) {
                                pause.answered();
                            }
                            Err(refusal)
                        }
                        Err(Failure::Unanswered) => {
                            pause.begin(Instant::now());
                            Err(Refusal::NotesUnresponsive)
                        }
                    }
                });
            }))
            .map_err(|_| Refusal::SourceFailed)?;
        receive.recv().map_err(|_| Refusal::SourceFailed)?
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use super::*;

    #[test]
    fn notes_worker_queues_two_reads_and_does_not_repeat_an_unanswered_event() {
        let worker = Arc::new(Worker::start(0usize).unwrap());
        let (entered, began) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let wait = Duration::from_secs(3);
        let first = {
            let worker = worker.clone();
            thread::spawn(move || {
                worker.run(move |events| {
                    *events += 1;
                    entered.send(()).unwrap();
                    blocked.recv_timeout(wait).unwrap();
                    Err::<(), _>(Failure::Unanswered)
                })
            })
        };
        let first_entered = began.recv_timeout(wait);
        let (answer, replies) = mpsc::channel();
        let second = thread::spawn(move || {
            let reply = worker.run(|events| {
                *events += 1;
                Ok(*events)
            });
            let _ = answer.send(reply);
        });
        let early = replies.recv_timeout(Duration::from_millis(50));
        let _ = release.send(());
        let first = first.join().unwrap();
        let second_reply = replies.recv_timeout(wait);
        second.join().unwrap();
        first_entered.unwrap();
        assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
        assert!(matches!(first, Err(Refusal::NotesUnresponsive)));
        assert!(matches!(second_reply, Ok(Err(Refusal::NotesUnresponsive))));
    }
}
