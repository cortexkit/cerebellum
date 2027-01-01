use std::{
    cell::Cell,
    io::{self, Write},
    panic::{self, AssertUnwindSafe, PanicHookInfo},
    sync::{atomic::AtomicU64, mpsc, Arc, Once},
    thread,
    time::Instant,
};

use tokio::{
    sync::{oneshot, Semaphore},
    time::timeout_at,
};

#[cfg(any(test, ability_fixtures, mail_source_reviewed))]
use std::sync::atomic::Ordering;

use super::{MailSource, SourceError};

type Work = Box<dyn FnOnce(&mut dyn MailSource) + Send>;
type PanicHook = Box<dyn Fn(&PanicHookInfo<'_>) + Send + Sync>;

thread_local! {
    /// Whether this thread works on what Mail answers.
    static READS_MAIL: Cell<bool> = const { Cell::new(false) };
}

/// What Rust writes about a panic can quote the text that the code worked on. That
/// goes to standard error, which the daemon keeps in a file. So of a thread that works on
/// mail, `write` only gets the place in the source, which is enough to find the mistake.
fn silent_about_mail(usual: PanicHook, write: fn(&str)) -> PanicHook {
    Box::new(move |panic| {
        if !READS_MAIL.try_with(Cell::get).unwrap_or(false) {
            usual(panic);
        } else if let Some(place) = panic.location() {
            let (file, line) = (place.file(), place.line());
            write(&format!(
                "Reading an email ended in a panic at {file}:{line}.\n"
            ));
        }
    })
}

fn write_error(line: &str) {
    // Nobody could be told of a failure here.
    let _ = io::stderr().write_all(line.as_bytes());
}

/// For the thread that calls this, until it ends.
fn never_quote_mail() {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| panic::set_hook(silent_about_mail(panic::take_hook(), write_error)));
    READS_MAIL.set(true);
}

/// A separate thread keeps a stuck Mail question out of the async executor
/// and out of the shared blocking pool used by other abilities and the browser.
pub struct MailWorker {
    sender: mpsc::Sender<Work>,
    slot: Arc<Semaphore>,
    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    source_slot: Arc<Semaphore>,
    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    pub(super) assigned_reads: super::source::tool::Memory,
    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    pauses: Arc<AtomicU64>,
    /// How many questions have queued so far, answered ones included.
    #[cfg(test)]
    pub(super) queued: std::sync::atomic::AtomicUsize,
}

impl MailWorker {
    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    pub(super) async fn assigned_read(
        &self,
        query: super::source::tool::Question,
        deadline: Instant,
    ) -> super::assigned::Result<super::source::tool::Reading> {
        self.run(deadline, move |source, deadline| {
            Ok(source.assigned_read(query, deadline))
        })
        .await?
    }

    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    pub(super) async fn source_inventory(
        &self,
        open: super::source::checks::Gate,
        deadline: Instant,
    ) -> super::assigned::Result<super::assigned::accounts::Inventory> {
        self.run(deadline, move |source, deadline| {
            Ok(source.source_inventory(open, deadline))
        })
        .await?
    }

    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    pub(super) async fn source_reread(
        &self,
        query: super::source::checks::Reread,
        deadline: Instant,
        authorize: impl FnOnce() -> bool + Send + 'static,
    ) -> super::assigned::Result<Option<Vec<super::batches::Item>>> {
        // Share admission with the background pieces so there is never a
        // queue of notice rereads ahead of the Fonso's own Mail call.
        let piece = timeout_at(
            tokio::time::Instant::from_std(deadline),
            self.source_slot.clone().acquire_owned(),
        )
        .await
        .map_err(|_| SourceError::Deadline)?
        .map_err(|_| SourceError::Internal)?;
        self.run(deadline, move |source, deadline| {
            let _piece = piece;
            if !(query.open)() || !authorize() {
                return Ok(None);
            }
            let deadline = deadline.min(Instant::now() + std::time::Duration::from_secs(10));
            Ok(Some(source.source_reread(query, deadline)))
        })
        .await?
        .transpose()
    }

    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    pub(super) async fn source_piece(
        &self,
        query: super::source::checks::Question,
        deadline: Instant,
        authorize: impl FnOnce() -> bool + Send + 'static,
    ) -> super::assigned::Result<Option<super::source::checks::Piece>> {
        // Only one source piece may line up for the shared thread. A queued
        // foreground call can then be behind at most one source piece, even
        // if several assignments want to scan at once.
        let piece = timeout_at(
            tokio::time::Instant::from_std(deadline),
            self.source_slot.clone().acquire_owned(),
        )
        .await
        .map_err(|_| SourceError::Deadline)?
        .map_err(|_| SourceError::Internal)?;
        self.run(deadline, move |source, deadline| {
            // Hold the source slot until the blocking work returns, even if
            // the async caller has timed out and no longer wants the answer.
            let _piece = piece;
            // The assignment may have changed while waiting for the thread.
            if !(query.open)() || !authorize() {
                return Ok(None);
            }
            let deadline = deadline.min(Instant::now() + std::time::Duration::from_secs(4));
            Ok(Some(source.source_piece(query, deadline)))
        })
        .await?
        .transpose()
    }

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    pub(super) async fn assigned_picker(
        &self,
        loopback: super::assigned::accounts::Loopback,
        deadline: Instant,
    ) -> Result<super::assigned::Result<super::assigned::accounts::Inventory>, SourceError> {
        self.run(deadline, move |source, deadline| {
            Ok(source.assigned_picker(loopback, deadline))
        })
        .await
    }

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    pub(super) async fn assigned_page(
        &self,
        scan: super::assigned::scan::Scan,
        loopback: super::assigned::accounts::Loopback,
        deadline: Instant,
    ) -> Result<super::assigned::Result<super::assigned::scan::ScanPage>, SourceError> {
        self.run(deadline, move |source, deadline| {
            Ok(source.assigned_page(scan, loopback, deadline))
        })
        .await
    }

    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    pub(super) async fn assigned_open(
        &self,
        open: super::assigned::open::Open,
        loopback: super::assigned::accounts::Loopback,
        deadline: Instant,
    ) -> Result<super::assigned::open::OpenResult, SourceError> {
        self.run(deadline, move |source, deadline| {
            Ok(source.assigned_open(open, loopback, deadline))
        })
        .await
    }

    #[cfg(test)]
    pub(super) async fn assigned_check(
        &self,
        check: super::assigned::Check,
        deadline: Instant,
    ) -> Result<super::assigned::Result<usize>, SourceError> {
        self.run(deadline, move |source, deadline| {
            Ok(source.assigned_check(check, deadline))
        })
        .await
    }

    #[cfg(test)]
    pub(super) async fn panic_in_question_for_test(
        &self,
        deadline: Instant,
    ) -> Result<(), SourceError> {
        self.run(deadline, |_, _| panic!("a question panicked"))
            .await
    }

    pub(crate) fn start(mut source: impl MailSource) -> Result<Self, SourceError> {
        let (sender, jobs) = mpsc::channel::<Work>();
        thread::Builder::new()
            .name("mail-reader".into())
            .spawn(move || {
                never_quote_mail();
                for job in jobs {
                    // This thread works on what strangers write. A panic ends only the
                    // question that caused it: its caller gets `Internal`, because the
                    // sender of the answer is dropped with the question.
                    if panic::catch_unwind(AssertUnwindSafe(|| job(&mut source))).is_err() {
                        source.start_anew();
                    }
                }
            })
            .map_err(|_| SourceError::Internal)?;
        Ok(Self {
            sender,
            slot: Arc::new(Semaphore::new(1)),
            #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
            source_slot: Arc::new(Semaphore::new(1)),
            #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
            assigned_reads: Default::default(),
            #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
            pauses: Arc::default(),
            #[cfg(test)]
            queued: Default::default(),
        })
    }

    /// Reads the Mail that runs on this computer.
    #[cfg(all(mail_source_reviewed, target_os = "macos"))]
    pub fn for_apple_mail() -> Result<Self, SourceError> {
        use super::apple::{AppleMail, Native};

        let pauses = Arc::default();
        let source = AppleMail::new(Arc::new(Native::default()), Arc::clone(&pauses));
        Self::start(source).map(|worker| worker.counting(pauses))
    }

    /// `pauses` is where the source counts its pauses.
    #[cfg(any(
        any(test, ability_fixtures),
        all(mail_source_reviewed, target_os = "macos")
    ))]
    pub(super) fn counting(mut self, pauses: Arc<AtomicU64>) -> Self {
        self.pauses = pauses;
        self
    }

    /// How often Mail was left alone for a while because it didn't answer.
    #[cfg(any(test, ability_fixtures, mail_source_reviewed))]
    pub fn pauses(&self) -> u64 {
        self.pauses.load(Ordering::Relaxed)
    }

    /// Wait until `count` questions have queued since the start.
    #[cfg(test)]
    pub(crate) async fn wait_for_queued(&self, count: usize) {
        timeout_at(
            tokio::time::Instant::now() + crate::test_support::HANG_GUARD,
            async {
                while self.queued.load(std::sync::atomic::Ordering::SeqCst) < count {
                    tokio::task::yield_now().await;
                }
            },
        )
        .await
        .expect("the question must queue behind the held one");
    }

    /// Use the same absolute deadline for waiting, running, and accepting the
    /// answer. The caller chooses it no later than its own call deadline.
    async fn run<T: Send + 'static>(
        &self,
        deadline: Instant,
        question: impl FnOnce(&mut dyn MailSource, Instant) -> Result<T, SourceError> + Send + 'static,
    ) -> Result<T, SourceError> {
        if Instant::now() >= deadline {
            return Err(SourceError::Deadline);
        }
        let at = tokio::time::Instant::from_std(deadline);
        #[cfg(test)]
        self.queued.fetch_add(1, Ordering::SeqCst);
        let permit = timeout_at(at, self.slot.clone().acquire_owned())
            .await
            .map_err(|_| SourceError::Deadline)?
            .map_err(|_| SourceError::Internal)?;
        let (reply, result) = oneshot::channel();
        self.sender
            .send(Box::new(move |source| {
                // Hold the only permit until the blocking question really returns,
                // even if its async caller timed out or was cancelled long ago.
                if reply.is_closed() {
                    return;
                }
                let answer = if Instant::now() >= deadline {
                    Err(SourceError::Deadline)
                } else {
                    question(source, deadline)
                };
                drop(permit);
                let _ = reply.send(answer);
            }))
            .map_err(|_| SourceError::Internal)?;
        let answer = timeout_at(at, result)
            .await
            .map_err(|_| SourceError::Deadline)?
            .map_err(|_| SourceError::Internal)?;
        if Instant::now() >= deadline {
            return Err(SourceError::Deadline);
        }
        answer
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::test_support::HANG_GUARD;

    #[tokio::test]
    async fn the_thread_that_reads_mail_is_the_silent_one() {
        let worker =
            MailWorker::start(super::super::apple::for_tests::silent_worker_fixture()).unwrap();
        let deadline = Instant::now() + HANG_GUARD;
        let silent = worker.run(deadline, |_, _| Ok(READS_MAIL.get()));
        assert_eq!(silent.await, Ok(true));
        assert!(!READS_MAIL.get());
    }

    #[test]
    fn a_panic_of_a_silent_thread_writes_only_where_it_happened() {
        const MARK: &str = "a planted panic that quotes a mail";
        fn planted() {
            panic!("{MARK}");
        }
        const PLACE: u32 = line!() - 2;
        static WRITTEN: AtomicU64 = AtomicU64::new(0);
        static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let usual = |panic: &PanicHookInfo<'_>| {
            if panic.to_string().contains(MARK) {
                WRITTEN.fetch_add(1, Ordering::SeqCst);
            }
        };
        let write = |line: &str| LINES.lock().unwrap().push(line.into());
        let hook = silent_about_mail(Box::new(usual), write);
        let told = format!(
            "Reading an email ended in a panic at {}:{PLACE}.\n",
            file!()
        );
        let usual = panic::take_hook();
        panic::set_hook(Box::new(move |panic| {
            hook(panic);
            usual(panic);
        }));
        for (reads_mail, written) in [(true, 0), (false, 1)] {
            let panics = thread::spawn(move || {
                READS_MAIL.set(reads_mail);
                planted();
            });
            assert!(panics.join().is_err());
            assert_eq!(WRITTEN.load(Ordering::SeqCst), written);
            // Other tests let such a thread panic, too, but never here.
            let lines = LINES.lock().unwrap();
            assert_eq!(lines.iter().filter(|line| **line == told).count(), 1);
            assert!(!lines.iter().any(|line| line.contains(MARK)), "{lines:?}");
        }
    }
}
