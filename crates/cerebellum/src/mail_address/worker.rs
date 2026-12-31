use std::{
    cell::Cell,
    io::{self, Write},
    panic::{self, AssertUnwindSafe, PanicHookInfo},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Once,
    },
    thread,
    time::Instant,
};

use tokio::{
    sync::{oneshot, Semaphore, TryAcquireError},
    time::timeout_at,
};

use super::{
    cursor::ListCursors,
    permission::{MailPermission, Question},
    visible::ReadError,
    Details, Found, FullMail, Lookup, MailKey, MailSource, Original, Page, PageQuery, SourceError,
    State,
};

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

/// Whether a panic of this thread never quotes a mail.
#[cfg(all(test, mail_address_reviewed))]
pub(crate) fn never_quotes_mail() -> bool {
    READS_MAIL.get()
}

/// For the thread that calls this, until it ends.
fn never_quote_mail() {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| panic::set_hook(silent_about_mail(panic::take_hook(), write_error)));
    READS_MAIL.set(true);
}

/// A separate thread keeps a stuck Mail question out of the async executor
/// and out of the shared blocking pool used by other abilities and the browser.
pub(crate) struct MailWorker {
    sender: mpsc::Sender<Work>,
    slot: Arc<Semaphore>,
    #[cfg(any(test, mail_source_reviewed))]
    source_slot: Arc<Semaphore>,
    #[cfg(any(test, mail_source_reviewed))]
    pub(super) assigned_reads: super::source::tool::Memory,
    /// None in tests that don't ask macOS for the permission.
    permission: Option<Question>,
    pauses: Arc<AtomicU64>,
    /// Shared by all calls, like the thread.
    pub(super) list_cursors: ListCursors,
    /// How many questions have queued so far, answered ones included.
    #[cfg(test)]
    pub(super) queued: std::sync::atomic::AtomicUsize,
}

impl MailWorker {
    #[cfg(any(test, mail_source_reviewed))]
    pub(super) async fn assigned_read(
        &self,
        query: super::source::tool::Question,
        deadline: Instant,
    ) -> super::assigned::Result<super::source::tool::Reading> {
        self.run(deadline, true, move |source, deadline| {
            Ok(source.assigned_read(query, deadline))
        })
        .await?
    }

    #[cfg(any(test, mail_source_reviewed))]
    pub(super) async fn source_inventory(
        &self,
        open: super::source::checks::Gate,
        deadline: Instant,
    ) -> super::assigned::Result<super::assigned::accounts::Inventory> {
        self.run(deadline, true, move |source, deadline| {
            Ok(source.source_inventory(open, deadline))
        })
        .await?
    }

    #[cfg(any(test, mail_source_reviewed))]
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
        self.run(deadline, true, move |source, deadline| {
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

    #[cfg(any(test, mail_source_reviewed))]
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
        self.run(deadline, true, move |source, deadline| {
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
        self.run(deadline, true, move |source, deadline| {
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
        self.run(deadline, true, move |source, deadline| {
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
        self.run(deadline, true, move |source, deadline| {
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
        self.run(deadline, true, move |source, deadline| {
            Ok(source.assigned_check(check, deadline))
        })
        .await
    }

    pub(crate) fn start(mut source: impl MailSource) -> Result<Self, SourceError> {
        let (sender, jobs) = mpsc::channel::<Work>();
        thread::Builder::new()
            .name("mail-address".into())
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
            #[cfg(any(test, mail_source_reviewed))]
            source_slot: Arc::new(Semaphore::new(1)),
            #[cfg(any(test, mail_source_reviewed))]
            assigned_reads: Default::default(),
            permission: None,
            pauses: Arc::default(),
            list_cursors: ListCursors::default(),
            #[cfg(test)]
            queued: Default::default(),
        })
    }

    /// Reads the Mail that runs on this computer.
    #[cfg(target_os = "macos")]
    pub(crate) fn for_apple_mail() -> Result<Self, SourceError> {
        use super::apple::{AppleMail, Native};

        let pauses = Arc::<AtomicU64>::default();
        let source = AppleMail::new(Arc::new(Native), Arc::clone(&pauses));
        Ok(Self::start(source)?
            .asking_with(Arc::new(Native))
            .counting(pauses))
    }

    /// Lets reads and the save of an address ask for the permission.
    pub(crate) fn asking_with(mut self, permission: Arc<dyn MailPermission>) -> Self {
        self.permission = Some(Question::new(permission));
        self
    }

    /// `pauses` is where the source counts its pauses.
    pub(super) fn counting(mut self, pauses: Arc<AtomicU64>) -> Self {
        self.pauses = pauses;
        self
    }

    /// How often Mail was left alone for a while because it didn't answer.
    pub(crate) fn pauses(&self) -> u64 {
        self.pauses.load(Ordering::Relaxed)
    }

    /// Makes macOS ask the person whether this program may control Mail, if it
    /// never did and Mail runs. Returns at once. Only the actions named at
    /// [`Question`] may call this or `ask_permission_and_wait`.
    pub(crate) fn ask_permission(&self) {
        if let Some(permission) = &self.permission {
            permission.ask_if_needed();
        }
    }

    #[cfg(test)]
    pub(super) async fn ask_permission_and_wait(&self, end: Option<Instant>) -> bool {
        self.questions(None)
            .ask_permission_and_wait(end)
            .await
            .unwrap()
    }

    /// Wait until macOS isn't asking and nothing is about to make it ask.
    #[cfg(test)]
    pub(crate) async fn wait_for_no_question(&self) {
        let ended = self.permission.as_ref().unwrap().ended();
        tokio::time::timeout(crate::test_support::HANG_GUARD, ended)
            .await
            .expect("the question must end");
    }

    fn permission_is_open(&self) -> bool {
        self.permission.as_ref().is_some_and(Question::is_open)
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

    /// Settings never queue behind other Mail questions.
    pub(crate) async fn try_state(&self, deadline: Instant) -> Option<State> {
        if self.permission_is_open() {
            return Some(State::NotAskedYet);
        }
        self.run(deadline, false, |source, deadline| source.state(deadline))
            .await
            .ok()
    }

    pub(crate) fn questions<'a>(
        &'a self,
        guard: Option<&'a Arc<crate::ability_grants::InvocationGuard>>,
    ) -> Questions<'a> {
        Questions {
            worker: self,
            guard,
        }
    }

    #[cfg(test)]
    pub(crate) async fn state(&self, deadline: Instant) -> Result<State, SourceError> {
        self.questions(None)
            .state(deadline)
            .await
            .map_err(ReadError::unguarded_source_error)
    }

    #[cfg(test)]
    pub(crate) async fn page(
        &self,
        query: PageQuery,
        deadline: Instant,
    ) -> Result<Page, SourceError> {
        self.questions(None)
            .page(query, deadline)
            .await
            .map_err(ReadError::unguarded_source_error)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Questions<'a> {
    worker: &'a MailWorker,
    guard: Option<&'a Arc<crate::ability_grants::InvocationGuard>>,
}

impl Questions<'_> {
    pub(super) async fn state(self, deadline: Instant) -> Result<State, ReadError> {
        if self.worker.permission_is_open() {
            return Ok(State::NotAskedYet);
        }
        self.worker
            .run_question(deadline, true, self.guard, |source, deadline| {
                source.state(deadline)
            })
            .await
    }

    pub(super) async fn ask_permission_and_wait(
        self,
        end: Option<Instant>,
    ) -> Result<bool, ReadError> {
        let Some(permission) = &self.worker.permission else {
            return Ok(false);
        };
        let flight = match self.guard {
            Some(guard) => guard
                .reserve_read(end.map(Into::into))
                .await
                .map_err(ReadError::Guard)?,
            None => None,
        };
        Ok(permission
            .ask_and_wait(end, self.guard.cloned(), flight)
            .await)
    }

    pub(super) async fn page(self, query: PageQuery, deadline: Instant) -> Result<Page, ReadError> {
        self.worker
            .run_question(deadline, true, self.guard, move |source, deadline| {
                let page = source.page(query, deadline)?;
                if !page.answers(query) {
                    return Err(SourceError::Internal);
                }
                Ok(page)
            })
            .await
    }

    pub(super) async fn details(
        self,
        keys: Vec<MailKey>,
        address: String,
        deadline: Instant,
    ) -> Result<Vec<Found<Details>>, ReadError> {
        self.worker
            .run_question(deadline, true, self.guard, move |source, deadline| {
                let details = source.details(&keys, &address, deadline)?;
                // An answer without a mail would let its caller ask the same forever.
                if details.len() > keys.len() || details.is_empty() != keys.is_empty() {
                    return Err(SourceError::Internal);
                }
                Ok(details)
            })
            .await
    }

    pub(super) async fn one(
        self,
        lookup: Lookup,
        address: String,
        deadline: Instant,
    ) -> Result<Option<FullMail>, ReadError> {
        self.worker
            .run_question(deadline, true, self.guard, move |source, deadline| {
                Ok(source.one(lookup, &address, deadline))
            })
            .await?
    }

    /// `take` works on what the sender of the mail wrote, so it runs on this worker's
    /// thread, whose panics never quote a mail. It gets the original and `address`.
    pub(super) async fn original<T: Send + 'static>(
        self,
        lookup: Lookup,
        address: String,
        deadline: Instant,
        take: impl FnOnce(&Original, &str) -> T + Send + 'static,
    ) -> Result<Option<(Original, T)>, ReadError> {
        self.worker
            .run_question(deadline, true, self.guard, move |source, deadline| {
                let found = source.original(lookup, &address, deadline);
                Ok(found.map(|found| {
                    found.map(|original| {
                        let taken = take(&original, &address);
                        (original, taken)
                    })
                }))
            })
            .await?
    }
}

impl MailWorker {
    /// Use the same absolute deadline for waiting, running, and accepting the
    /// answer. The caller chooses it no later than its own call deadline.
    async fn run<T: Send + 'static>(
        &self,
        deadline: Instant,
        wait: bool,
        question: impl FnOnce(&mut dyn MailSource, Instant) -> Result<T, SourceError> + Send + 'static,
    ) -> Result<T, SourceError> {
        self.run_question(deadline, wait, None, question)
            .await
            .map_err(|error| match error {
                ReadError::Source(error) => error,
                _ => unreachable!("unguarded source question"),
            })
    }

    async fn run_question<T: Send + 'static>(
        &self,
        deadline: Instant,
        wait: bool,
        guard: Option<&Arc<crate::ability_grants::InvocationGuard>>,
        question: impl FnOnce(&mut dyn MailSource, Instant) -> Result<T, SourceError> + Send + 'static,
    ) -> Result<T, ReadError> {
        if Instant::now() >= deadline {
            return Err(SourceError::Deadline.into());
        }
        let at = tokio::time::Instant::from_std(deadline);
        let permit = if wait {
            #[cfg(test)]
            self.queued
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            timeout_at(at, self.slot.clone().acquire_owned())
                .await
                .map_err(|_| SourceError::Deadline)?
                .map_err(|_| SourceError::Internal)?
        } else {
            self.slot
                .clone()
                .try_acquire_owned()
                .map_err(|error| match error {
                    TryAcquireError::NoPermits => SourceError::Deadline,
                    TryAcquireError::Closed => SourceError::Internal,
                })?
        };
        let flight = match guard {
            Some(guard) => guard
                .reserve_read(Some(at))
                .await
                .map_err(ReadError::Guard)?,
            None => None,
        };
        let (reply, result) = oneshot::channel();
        self.sender
            .send(Box::new(move |source| {
                let _flight = flight;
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
            return Err(SourceError::Deadline.into());
        }
        answer.map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::{
        super::fake::{FakeMail, Message},
        *,
    };
    use crate::test_support::HANG_GUARD;

    #[tokio::test]
    async fn the_thread_that_reads_mail_is_the_silent_one() {
        let mail = Message::new("account-a", 1, 10, "billing@example.com");
        let lookup = Lookup::Number {
            account: "account-a".into(),
            number: 1,
            received_second: 10,
        };
        let worker = MailWorker::start(FakeMail::new(vec![mail])).unwrap();
        let deadline = Instant::now() + HANG_GUARD;
        let silent = worker.run(deadline, true, |_, _| Ok(READS_MAIL.get()));
        assert_eq!(silent.await, Ok(true));
        // What a reply takes from the email's headers is worked out there, too.
        let address = "billing@example.com".to_owned();
        let taken = worker
            .questions(None)
            .original(lookup, address, deadline, |_, _| READS_MAIL.get());
        let (_, silent) = taken.await.unwrap().unwrap();
        assert!(silent);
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
