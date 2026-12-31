//! Restarts Apple Mail by ourselves when an email that the person allowed waits
//! for it and nobody is at the computer.
//!
//! Mail makes only so many messages for programs before it answers none any more
//! (see `mail_threads`). A restart gives them back, but it may never cost a
//! person their words: Mail is only asked to quit while it holds nothing
//! unsaved, never told to throw something away, and never ended by force.
//!
//! A closed Mail has to come back whatever becomes of the call that wanted it.
//! So a restart runs on a thread of its own, one at a time, and a file says from
//! before Mail is asked to quit until it is open again that this is owed. If the
//! module stops in between, its next start opens Mail.
//!
//! This file knows nothing about Mail's events. The Mail commands bring the
//! [`Mail`] that sends them.

mod store;
#[cfg(any(test, permission_fixtures))]
#[cfg_attr(
    not(test),
    allow(dead_code, unused_imports, reason = "only the tests here use the rest")
)]
pub mod tests;

use std::{
    collections::HashSet,
    future::Future,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex, MutexGuard, OnceLock, TryLockError,
    },
    time::Duration,
};

use cerebellum_core::{
    activity::{ActivityLog, Code, Place, Who},
    format_floor::FormatFloor,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};

use crate::email_rules::mail_threads::Threads;
pub(crate) use store::FILE;
pub use store::FORMAT;
use store::{Document, Duty, Storage};

/// The outcome of a call whose time ended before Mail was back.
pub const RESTARTING: &str = "mail_restarting";
/// The outcome of a call when Mail was closed and couldn't be opened again.
pub const NOT_REOPENED: &str = "mail_not_reopened";

/// Nobody may have touched the computer for this long.
const NOBODY_THERE: Duration = Duration::from_secs(5 * 60);
/// How long a restart waits for Mail commands that are under way.
const OTHERS_LIMIT: Duration = Duration::from_secs(10);
/// After Mail has taken an email, its outbox is still empty for about a second
/// before the email is in it, and the email left after about 10 s. A Mail that ends
/// in between may keep it back, so it isn't asked to quit for this long.
const AFTER_AN_EMAIL: Duration = Duration::from_secs(15);
/// Mail took 1 to 20 s to end.
const QUIT_LIMIT: Duration = Duration::from_secs(30);
/// Mail answered 1.2 to 1.5 s after it was opened.
const ANSWER_LIMIT: Duration = Duration::from_secs(20);
/// The longest that a call can have to wait for a restart.
pub const LONGEST: Duration = OTHERS_LIMIT
    .saturating_add(AFTER_AN_EMAIL)
    .saturating_add(QUIT_LIMIT)
    .saturating_add(ANSWER_LIMIT);
/// Mail can still end after [`QUIT_LIMIT`], because nothing takes the quit event
/// back, and a person can answer a question of Mail much later. So this time begins
/// only when somebody uses the computer again. A Mail that ends within it is opened
/// again. Later it's more likely that the person wants it closed.
const LATE_QUIT: Duration = Duration::from_secs(10 * 60);
/// Mail is asked to quit at most once in this time, also after a restart that
/// worked: a Fonso can make messages faster than a person wants Mail to close.
const BETWEEN_RESTARTS: Duration = Duration::from_secs(60 * 60);
/// After this time nobody waits any more for the Mail that was closed or asked to
/// quit.
const OWED_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// A duty without [`Duty::event_sent`] counts only for this long: if Mail was never
/// asked, it's the person who closed it.
const UNSURE_FOR: Duration = QUIT_LIMIT.saturating_add(LATE_QUIT);
/// The pauses between the tries to open a Mail that didn't open at once. After
/// the last one there is one more try when somebody uses the computer again, and
/// one at the next start of the module, unless Mail ran in between.
const TRY_AGAIN: [Duration; 4] = [
    Duration::from_secs(5),
    Duration::from_secs(30),
    Duration::from_secs(2 * 60),
    Duration::from_secs(5 * 60),
];
const BETWEEN_LOOKS: Duration = Duration::from_millis(100);
const BETWEEN_LATE_LOOKS: Duration = Duration::from_secs(1);
/// Between two looks whether somebody else has opened the Mail that didn't open, or
/// uses the computer again.
const BETWEEN_LOOKS_FOR_ANOTHER: Duration = Duration::from_secs(60);

/// One run of Mail, and the app that it was started from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Process {
    pub pid: u32,
    /// The kernel's start time. A later process can get the same id.
    pub started: u64,
    pub app: PathBuf,
}

/// What Mail says about its windows, as it was read. A list is `None` when Mail
/// answered that it can't find the objects. It says that when there is none, but
/// the same error can mean something else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contents {
    /// The ids of all windows.
    pub windows: Option<Vec<i32>>,
    /// The ids of the windows that belong to a main window, the one with the list
    /// of mails.
    pub viewer_windows: Option<Vec<i32>>,
    /// How many windows there are, asked apart from the lists.
    pub window_count: usize,
    pub outbox: usize,
}

impl Contents {
    /// Whether each window is a main one, because a person can write in any
    /// other. Equal numbers wouldn't say that: Mail can count a main window that
    /// was closed, and a message beside it makes up for it.
    fn only_main_windows(&self) -> bool {
        let windows = self.windows.as_deref().unwrap_or_default();
        let main = self.viewer_windows.as_deref().unwrap_or_default();
        tell_windows_apart(windows)
            && tell_windows_apart(main)
            && windows.len() == self.window_count
            && windows.iter().all(|window| main.contains(window))
    }
}

/// macOS can give several windows that aren't on the screen the same id, such as -1.
/// Then a message could pass for a main window.
fn tell_windows_apart(ids: &[i32]) -> bool {
    let different: HashSet<_> = ids.iter().filter(|id| **id > 0).collect();
    different.len() == ids.len()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quit {
    /// Mail may have got the event. Whether it ends shows only its process.
    Asked,
    /// Mail said no. Its question to the person can still be open, and the answer
    /// can end Mail.
    Declined,
    /// Mail never got the event.
    NotSent,
}

/// The real Mail and the computer around it, or those of a test. Everything
/// here blocks. `None` always means that it couldn't be read.
pub trait Mail: Send + Sync {
    /// The lock that every Mail command holds while it makes a message.
    fn lock(&self) -> Arc<Mutex<()>>;
    /// The Mail that runs now. Its signature and that of its app were checked.
    fn running(&self) -> Option<Process>;
    fn threads(&self, mail: &Process) -> Option<Threads>;
    /// How long ago a person last used the computer.
    fn idle(&self) -> Option<Duration>;
    /// The process of the app in front.
    fn in_front(&self) -> Option<u32>;
    /// `None` also when Mail doesn't answer.
    fn contents(&self, mail: &Process) -> Option<Contents>;
    /// Ask this process, and no other, to quit. Never by force, and never with a
    /// word about unsaved text.
    fn quit(&self, mail: &Process) -> Quit;
    fn runs(&self, mail: &Process) -> bool;
    /// Check the signature of this app once more and open it without bringing it
    /// to the front.
    fn open(&self, app: &Path) -> bool;
    /// Whether the Mail that runs now names its accounts.
    fn answers(&self) -> bool;
    fn sleep(&self, time: Duration);
    /// Time since any fixed moment.
    fn clock(&self) -> Duration;
    fn wall_ms(&self) -> u64;
}

/// Why Mail isn't restarted now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unmet {
    /// This program never got a [`Mail`], or no Mail is open.
    NoMail,
    /// The file couldn't be read or written.
    NoRecord,
    /// Mail was asked to quit less than an hour ago.
    AskedLately,
    OthersUnderWay,
    NotAtTheLimit,
    PersonThere,
    MailInFront,
    NoAnswer,
    /// A window that isn't a main one, such as a message that the person writes.
    OtherWindow,
    MailInOutbox,
    /// No call wants to send its email any more.
    NotWanted,
}

/// How a restart ended, for the calls that waited for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    Restarted,
    /// Mail wasn't asked to quit.
    NotAllowed,
    /// Mail is still open.
    NotQuit,
    /// Mail is open again, but doesn't answer yet.
    Slow,
    NotReopened,
}

/// Asks a call whether it still wants its email sent.
type Question = oneshot::Sender<bool>;

/// The end of a restart that is under way.
pub struct Wait {
    ended: watch::Receiver<Option<Ended>>,
    /// Only a call that wants Mail restarted is asked.
    questions: Option<mpsc::Receiver<Question>>,
}

impl Wait {
    /// For a call that didn't ask for the restart.
    pub async fn ended(mut self) -> Ended {
        self.questions = None;
        match self
            .unless(|| async { Ok::<_, std::convert::Infallible>(()) })
            .await
        {
            Ok(ended) => ended,
            Err(never) => match never {},
        }
    }

    /// `still_wanted` is asked right before Mail is asked to quit. Its error ends
    /// this wait. Dropping this wait also means that the email isn't wanted.
    pub async fn unless<E, Asked>(self, still_wanted: impl Fn() -> Asked) -> Result<Ended, E>
    where
        Asked: Future<Output = Result<(), E>>,
    {
        self.answer_with(|question| {
            let wanted = still_wanted();
            async move {
                let wanted = wanted.await;
                let _ = question.send(wanted.is_ok());
                wanted
            }
        })
        .await
    }

    /// The caller can give its answer in the same step as its final authority
    /// check. Dropping the sender is also a negative answer.
    pub async fn answer_with<E, Asked>(
        self,
        answer: impl Fn(oneshot::Sender<bool>) -> Asked,
    ) -> Result<Ended, E>
    where
        Asked: Future<Output = Result<(), E>>,
    {
        let Self {
            mut ended,
            mut questions,
        } = self;
        loop {
            let ended = async {
                let ended = ended.wait_for(Option::is_some).await;
                // Without a word the thread is gone, and nobody knows how far it
                // came.
                ended.ok().and_then(|ended| *ended).unwrap_or(Ended::Slow)
            };
            let question = async {
                match &mut questions {
                    Some(questions) => questions.recv().await,
                    None => None,
                }
            };
            tokio::select! {
                biased;
                ended = ended => return Ok(ended),
                Some(question) = question => {
                    answer(question).await?;
                }
            }
        }
    }
}

struct Connected {
    mail: Arc<dyn Mail>,
    activity: ActivityLog,
}

struct State {
    storage: Storage,
    running: Option<UnderWayNow>,
}

/// A restart that hasn't told the calls yet how it ended.
struct UnderWayNow {
    ended: watch::Receiver<Option<Ended>>,
    /// The calls that want Mail restarted for their email.
    wanted_by: Vec<mpsc::Sender<Question>>,
}

impl UnderWayNow {
    fn wait(&mut self, wanted: bool) -> Wait {
        let questions = wanted.then(|| {
            let (ask, questions) = mpsc::channel(1);
            self.wanted_by.push(ask);
            questions
        });
        Wait {
            ended: self.ended.clone(),
            questions,
        }
    }
}

/// The wait for something that is over already.
fn over(ended: Ended) -> Wait {
    Wait {
        ended: watch::channel(Some(ended)).1,
        questions: None,
    }
}

pub struct MailRestarts {
    state: Mutex<State>,
    connected: OnceLock<Connected>,
    /// How many runs of Mail this ended. A call that found its Mail before that
    /// has to look for the new one.
    ended_runs: AtomicU64,
    /// How many runs of Mail this asked to quit. Only the last event is waited for.
    events: AtomicU64,
    /// When Mail was last asked to quit, by [`Mail::clock`], which nobody can set.
    asked_at: Mutex<Option<Duration>>,
    /// When Mail last took an email of ours, by the same clock. Nobody knows what an
    /// earlier run of the module sent, so the start of this one counts as well.
    last_email: Mutex<Option<Duration>>,
    /// Calls that make, save or send a message now.
    under_way: AtomicUsize,
    #[cfg(all(any(test, permission_fixtures), app_commands_reviewed, mail_reviewed))]
    pause_restart: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    #[cfg(feature = "desk-probe")]
    nobody_there_ms: AtomicU64,
}

impl Default for MailRestarts {
    fn default() -> Self {
        Self::new(Storage::Memory(Document::default()))
    }
}

/// Held by a call from before it makes a message until Mail has no more work
/// for it.
pub struct UnderWay(Arc<MailRestarts>);

impl Drop for UnderWay {
    fn drop(&mut self) {
        self.0.under_way.fetch_sub(1, Ordering::AcqRel);
    }
}

impl MailRestarts {
    fn new(storage: Storage) -> Self {
        Self {
            state: Mutex::new(State {
                storage,
                running: None,
            }),
            connected: OnceLock::new(),
            ended_runs: AtomicU64::new(0),
            events: AtomicU64::new(0),
            asked_at: Mutex::default(),
            last_email: Mutex::default(),
            under_way: AtomicUsize::new(0),
            #[cfg(all(any(test, permission_fixtures), app_commands_reviewed, mail_reviewed))]
            pause_restart: Mutex::default(),
            #[cfg(feature = "desk-probe")]
            nobody_there_ms: AtomicU64::new(NOBODY_THERE.as_millis() as u64),
        }
    }

    pub(crate) fn unavailable() -> Self {
        Self::new(Storage::Unavailable)
    }

    /// The file lies in the same folder as the email rules at `rules`, which
    /// also share the format floor.
    pub(crate) fn beside(rules: &Path, floor: FormatFloor) -> Self {
        Self::new(Storage::File {
            path: rules.with_file_name(FILE),
            floor,
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Each change is complete before the next one can panic.
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn asked_at(&self) -> MutexGuard<'_, Option<Duration>> {
        let asked_at = self.asked_at.lock();
        asked_at.unwrap_or_else(|error| error.into_inner())
    }

    fn last_email(&self) -> MutexGuard<'_, Option<Duration>> {
        let last_email = self.last_email.lock();
        last_email.unwrap_or_else(|error| error.into_inner())
    }

    /// Without this, Mail is never restarted.
    pub fn connect(&self, mail: Arc<dyn Mail>, activity: ActivityLog) {
        let _ = self.connected.set(Connected { mail, activity });
        self.mail_took_an_email();
    }

    /// Mail has got a Send, or may have. Call this once its answer is there or the
    /// time for it is over, and before [`UnderWay`] is given back.
    pub fn mail_took_an_email(&self) {
        if let Some(connected) = self.connected.get() {
            *self.last_email() = Some(connected.mail.clock());
        }
    }

    /// How long Mail has to be left open yet for the last email that it took.
    pub fn left_for_the_last_email(&self) -> Duration {
        let connected = self.connected.get();
        let left = connected.map(|connected| self.left_for_an_email(&*connected.mail));
        left.unwrap_or_default()
    }

    fn left_for_an_email(&self, mail: &dyn Mail) -> Duration {
        let since = |last| mail.clock().saturating_sub(last);
        let left = |last| AFTER_AN_EMAIL.saturating_sub(since(last));
        self.last_email().map(left).unwrap_or_default()
    }

    /// Let an attended program count less time as "nobody is there". The time
    /// since the last input can't be faked, and the person has to start the
    /// program.
    #[cfg(feature = "desk-probe")]
    pub fn shorten_for_attended_check(&self, nobody_there: Duration) {
        let time = nobody_there.min(NOBODY_THERE).as_millis() as u64;
        self.nobody_there_ms.store(time, Ordering::Relaxed);
    }

    #[cfg(all(
        feature = "desk-probe",
        target_os = "macos",
        mail_address_reviewed,
        not(test)
    ))]
    pub fn requested_ms_for_probe(&self) -> std::io::Result<Option<u64>> {
        Ok(self.state().storage.load()?.asked_at_ms)
    }

    fn nobody_there(&self) -> Duration {
        #[cfg(feature = "desk-probe")]
        return Duration::from_millis(self.nobody_there_ms.load(Ordering::Relaxed));
        #[cfg(not(feature = "desk-probe"))]
        NOBODY_THERE
    }

    pub fn ended_runs(&self) -> u64 {
        self.ended_runs.load(Ordering::Acquire)
    }

    /// Take this while holding [`Mail::lock`]: a restart holds that lock and
    /// then sees everything that is under way.
    pub fn under_way(self: &Arc<Self>) -> UnderWay {
        self.under_way.fetch_add(1, Ordering::AcqRel);
        UnderWay(Arc::clone(self))
    }

    /// The restart that is under way, if there is one.
    pub fn running(&self) -> Option<Wait> {
        let mut state = self.state();
        state.running.as_mut().map(|running| running.wait(false))
    }

    #[cfg(all(any(test, permission_fixtures), app_commands_reviewed, mail_reviewed))]
    pub fn waiting_to_vote_for_test(&self) -> usize {
        self.state()
            .running
            .as_ref()
            .map_or(0, |running| running.wanted_by.len())
    }

    #[cfg(all(any(test, permission_fixtures), app_commands_reviewed, mail_reviewed))]
    pub fn pause_restart_for_test(&self) -> std::sync::mpsc::Sender<()> {
        let (resume, wait) = std::sync::mpsc::channel();
        *self.pause_restart.lock().unwrap() = Some(wait);
        resume
    }

    /// Whether Mail could be restarted at this moment, or as soon as the last email
    /// that it took has left. It asks Mail, so it blocks. A restart checks everything
    /// again itself.
    pub fn possible(&self) -> Result<(), Unmet> {
        let Connected { mail, .. } = self.connected.get().ok_or(Unmet::NoMail)?;
        let lock = mail.lock();
        let _held = free(&lock).ok_or(Unmet::OthersUnderWay)?;
        if self.under_way.load(Ordering::Acquire) > 0 {
            return Err(Unmet::OthersUnderWay);
        }
        self.not_lately(&**mail)?;
        let process = mail.running().ok_or(Unmet::NoMail)?;
        match self.met(&**mail, &process) {
            // This can be the email that a restart waits for anyway.
            Err(Unmet::MailInOutbox) if !self.left_for_an_email(&**mail).is_zero() => Ok(()),
            met => met,
        }
    }

    /// What is saved, unless Mail was asked to quit less than an hour ago. The person
    /// can set the clock that the saved time goes by, so while the module runs the
    /// other one counts as well.
    fn not_lately(&self, mail: &dyn Mail) -> Result<Document, Unmet> {
        let document = self.state().storage.load().map_err(|_| Unmet::NoRecord)?;
        let saved = document.asked_at_ms.map(|asked| since(mail, asked));
        let asked_at = *self.asked_at();
        let own = asked_at.map(|asked| mail.clock().saturating_sub(asked));
        if saved
            .into_iter()
            .chain(own)
            .any(|ago| ago < BETWEEN_RESTARTS)
        {
            Err(Unmet::AskedLately)
        } else {
            Ok(document)
        }
    }

    /// Everything that has to be true of the computer and of Mail. What a person
    /// can change in a moment is read last. It is also read first, so that Mail
    /// gets no event while somebody is there.
    fn met(&self, mail: &dyn Mail, process: &Process) -> Result<(), Unmet> {
        if !mail.threads(process).is_some_and(Threads::nearly_used_up) {
            return Err(Unmet::NotAtTheLimit);
        }
        self.nobody_uses_mail(mail, process)?;
        let contents = mail.contents(process).ok_or(Unmet::NoAnswer)?;
        if !contents.only_main_windows() {
            return Err(Unmet::OtherWindow);
        }
        if contents.outbox != 0 {
            return Err(Unmet::MailInOutbox);
        }
        self.nobody_uses_mail(mail, process)
    }

    fn nobody_uses_mail(&self, mail: &dyn Mail, process: &Process) -> Result<(), Unmet> {
        if !mail.idle().is_some_and(|idle| idle >= self.nobody_there()) {
            return Err(Unmet::PersonThere);
        }
        if mail.in_front().is_none_or(|front| front == process.pid) {
            return Err(Unmet::MailInFront);
        }
        Ok(())
    }

    /// Restart Mail for a call that found its Mail when [`Self::ended_runs`] was
    /// `seen`, or join the restart that is under way. Mail is asked to quit only
    /// if a call that waits with [`Wait::unless`] still wants its email sent.
    pub fn restart(self: &Arc<Self>, seen: u64) -> Wait {
        self.start(Some(seen), |this, connected| {
            this.restart_now(connected);
        })
    }

    /// Open Mail again if an earlier run of the module owes it.
    pub fn resume(self: &Arc<Self>) {
        let owed = self.state().storage.load();
        let Some(duty) = owed.ok().and_then(|document| document.open_again) else {
            return;
        };
        self.start(None, |this, connected| this.go_on(connected, duty));
    }

    fn start(
        self: &Arc<Self>,
        seen: Option<u64>,
        work: impl FnOnce(&Running, &Connected) + Send + 'static,
    ) -> Wait {
        // Only the module's start restarts Mail for nobody.
        let wanted = seen.is_some();
        let mut state = self.state();
        if let Some(running) = &mut state.running {
            return running.wait(wanted);
        }
        if seen.is_some_and(|seen| seen != self.ended_runs()) {
            return over(Ended::Restarted);
        }
        if self.connected.get().is_none() {
            return over(Ended::NotAllowed);
        }
        let (tell, ended) = watch::channel(None);
        let running = state.running.insert(UnderWayNow {
            ended,
            wanted_by: Vec::new(),
        });
        let wait = running.wait(wanted);
        drop(state);
        let running = Running {
            restarts: Arc::clone(self),
            tell,
        };
        // Not a task of the runtime: its shutdown would wait for this, and the
        // next start of the module goes on with it anyway.
        let spawned = std::thread::Builder::new()
            .name("mail-restart".into())
            .spawn(crate::thread_entry::protect(move || {
                let connected = running.restarts.connected.get();
                work(
                    &running,
                    connected.expect("checked before the thread began"),
                );
            }));
        if spawned.is_err() {
            // The thread's work was dropped and with it `Running`, which has
            // told the calls that nothing is under way any more.
            return over(Ended::NotAllowed);
        }
        wait
    }
}

/// Whether no command holds this lock now.
fn free(lock: &Mutex<()>) -> Option<MutexGuard<'_, ()>> {
    match lock.try_lock() {
        Ok(held) => Some(held),
        // The lock guards no value.
        Err(TryLockError::Poisoned(held)) => Some(held.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Counted in both directions, so that a clock that was set back can't make a
/// moment stay near for years.
fn since(mail: &dyn Mail, moment_ms: u64) -> Duration {
    Duration::from_millis(mail.wall_ms().abs_diff(moment_ms))
}

fn wait_until(
    mail: &dyn Mail,
    limit: Duration,
    between_looks: Duration,
    done: impl Fn() -> bool,
) -> bool {
    let end = mail.clock() + limit;
    loop {
        if done() {
            return true;
        }
        if mail.clock() >= end {
            return false;
        }
        mail.sleep(between_looks);
    }
}

/// An event that asked Mail to quit.
struct Asked {
    duty: Duty,
    /// How long ago the event was when `at` was read from [`Mail::clock`].
    ago: Duration,
    at: Duration,
    /// The value of [`MailRestarts::events`] while this is the last one.
    number: u64,
}

impl Asked {
    /// How long ago the event is now.
    fn ago(&self, mail: &dyn Mail) -> Duration {
        self.ago + mail.clock().saturating_sub(self.at)
    }
}

/// How the wait for a Mail that ends late is over.
enum Late {
    Ended,
    /// If Mail ends now, it isn't because of the event.
    Over,
    /// Another restart has asked Mail to quit and waits for it.
    AskedAgain,
}

/// The restart that is under way. Dropping it lets the next one begin.
struct Running {
    restarts: Arc<MailRestarts>,
    tell: watch::Sender<Option<Ended>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.over();
    }
}

impl Running {
    fn over(&self) {
        let mut state = self.restarts.state();
        let own = |running: &UnderWayNow| self.tell.subscribe().same_channel(&running.ended);
        if state.running.as_ref().is_some_and(own) {
            state.running = None;
        }
    }

    /// Tell the calls. Only the first end counts: what this thread still does
    /// comes too late for them, also for one that hasn't looked yet.
    fn end(&self, ended: Ended) {
        self.over();
        self.tell.send_if_modified(|told| {
            let first = told.is_none();
            if first {
                *told = Some(ended);
            }
            first
        });
    }

    fn save(&self, document: Document) -> std::io::Result<()> {
        self.restarts.state().storage.save(document)
    }

    /// Mail is open, or nobody waits for it any more. The time of the restart
    /// stays. A later restart may owe Mail again, and that isn't forgotten here.
    fn no_longer_owed(&self, duty: &Duty) {
        let mut state = self.restarts.state();
        let Ok(mut document) = state.storage.load() else {
            return;
        };
        if document
            .open_again
            .as_ref()
            .is_some_and(|owed| owed.is(duty))
        {
            document.open_again = None;
            let _ = state.storage.save(document);
        }
    }

    /// Ask the calls that wait for this restart. One that has ended, or that
    /// stopped waiting, doesn't want it.
    fn wanted(&self) -> bool {
        let calls = match &mut self.restarts.state().running {
            Some(running) => std::mem::take(&mut running.wanted_by),
            None => Vec::new(),
        };
        calls.into_iter().any(|call| {
            let (question, answer) = oneshot::channel();
            call.blocking_send(question).is_ok() && answer.blocking_recv() == Ok(true)
        })
    }

    fn restart_now(&self, connected: &Connected) {
        #[cfg(all(any(test, permission_fixtures), app_commands_reviewed, mail_reviewed))]
        if let Some(wait) = self.restarts.pause_restart.lock().unwrap().take() {
            wait.recv_timeout(crate::test_support::HANG_GUARD).unwrap();
        }
        let mail = &*connected.mail;
        let lock = mail.lock();
        let asked = self.ask_to_quit(mail, &lock);
        match asked {
            Ok((held, asked, quit)) => {
                let first = match quit {
                    Quit::Asked => QUIT_LIMIT,
                    Quit::Declined => Duration::ZERO,
                    // Mail goes on running. If it is closed all the same, the
                    // person closed it.
                    Quit::NotSent => {
                        drop(held);
                        self.end(Ended::NotQuit);
                        Self::note(connected, "not_quit");
                        return;
                    }
                };
                let outcomes = ["restarted", "quit_late"];
                self.after_quit(connected, Some(held), &asked, first, outcomes);
            }
            Err(_) => self.end(Ended::NotAllowed),
        }
    }

    fn ask_to_quit<'a>(
        &self,
        mail: &dyn Mail,
        lock: &'a Mutex<()>,
    ) -> Result<(MutexGuard<'a, ()>, Asked, Quit), Unmet> {
        let restarts = &self.restarts;
        let before = restarts.not_lately(mail)?;
        let held = self
            .wait_for_others(mail, lock, || restarts.left_for_an_email(mail).is_zero())
            .ok_or(Unmet::OthersUnderWay)?;
        let process = mail.running().ok_or(Unmet::NoMail)?;
        restarts.met(mail, &process)?;
        let mut duty = Duty {
            process,
            asked_at_ms: mail.wall_ms(),
            event_sent: false,
        };
        // From here on the next start of the module would open Mail again.
        self.save(Document::owing(duty.clone()))
            .map_err(|_| Unmet::NoRecord)?;
        if let Err(unmet) = self.last_look(mail, &duty.process) {
            let _ = self.save(before);
            return Err(unmet);
        }
        let at = mail.clock();
        *restarts.asked_at() = Some(at);
        let quit = mail.quit(&duty.process);
        if quit == Quit::NotSent {
            // An earlier event can still end this Mail, and that stays owed.
            let _ = self.save(before.asked_at(duty.asked_at_ms));
        } else {
            restarts.events.fetch_add(1, Ordering::AcqRel);
            duty.event_sent = true;
            // Without this mark the next start of the module only opens Mail for
            // a shorter time.
            let _ = self.save(Document::owing(duty.clone()));
        }
        let asked = Asked {
            duty,
            ago: Duration::ZERO,
            at,
            number: restarts.events.load(Ordering::Acquire),
        };
        Ok((held, asked, quit))
    }

    /// Once more, because the disk may have been slow. Nothing comes between this
    /// and the event.
    fn last_look(&self, mail: &dyn Mail, process: &Process) -> Result<(), Unmet> {
        self.restarts.met(mail, process)?;
        // The person can have taken the email back while other commands were
        // waited for. Then Mail isn't closed for it.
        if !self.wanted() {
            return Err(Unmet::NotWanted);
        }
        // The answer can take a moment, in which somebody comes back.
        self.restarts.nobody_uses_mail(mail, process)
    }

    /// The lock, once no command works in Mail and `ready` says yes. With the lock
    /// held none can begin.
    fn wait_for_others<'a>(
        &self,
        mail: &dyn Mail,
        lock: &'a Mutex<()>,
        ready: impl Fn() -> bool,
    ) -> Option<MutexGuard<'a, ()>> {
        let others_end = mail.clock() + OTHERS_LIMIT;
        loop {
            let mut end = others_end;
            if let Some(held) = free(lock) {
                if self.restarts.under_way.load(Ordering::Acquire) == 0 {
                    if ready() {
                        return Some(held);
                    }
                    // The command that was waited for may have sent an email.
                    end += AFTER_AN_EMAIL;
                }
            }
            if mail.clock() >= end {
                return None;
            }
            mail.sleep(BETWEEN_LOOKS);
        }
    }

    /// `first` is how long the calls wait for the end of Mail. `outcomes` are what
    /// the log says if Mail ends in time, and if it ends late.
    fn after_quit(
        &self,
        connected: &Connected,
        held: Option<MutexGuard<'_, ()>>,
        asked: &Asked,
        first: Duration,
        [in_time, late]: [&str; 2],
    ) {
        let mail = &*connected.mail;
        let duty = &asked.duty;
        if wait_until(mail, first, BETWEEN_LOOKS, || !mail.runs(&duty.process)) {
            self.open_again(connected, held, duty, in_time);
            return;
        }
        drop(held);
        self.end(Ended::NotQuit);
        match self.wait_for_late_end(mail, asked) {
            Late::Ended => return self.open_again(connected, None, duty, late),
            Late::Over => self.no_longer_owed(duty),
            Late::AskedAgain => {}
        }
        Self::note(connected, "not_quit");
    }

    /// Nobody is at the computer when Mail is asked, so its question to the person
    /// can stay open for hours. The time in which Mail ends because of the answer is
    /// counted from when somebody is there again.
    fn wait_for_late_end(&self, mail: &dyn Mail, asked: &Asked) -> Late {
        let duty = &asked.duty;
        let mut somebody_there = None;
        loop {
            // In this order: if Mail ended because another restart asked it, that
            // restart is still under way behind this look, or it has counted its
            // event.
            let ended = !mail.runs(&duty.process);
            let another = self.restarts.state().running.is_some();
            if self.restarts.events.load(Ordering::Acquire) != asked.number {
                return Late::AskedAgain;
            }
            // A restart that is under way may be about to ask the same Mail. If it
            // does, it also waits for its end.
            if !another {
                if ended {
                    return Late::Ended;
                }
                let ago = asked.ago(mail);
                let since_event = |idle: &Duration| *idle < ago;
                let input = || mail.idle().filter(since_event).map(|idle| ago - idle);
                somebody_there = somebody_there.or_else(input);
                let late = if duty.event_sent {
                    somebody_there.is_some_and(|there| ago >= there + LATE_QUIT)
                } else {
                    ago >= UNSURE_FOR
                };
                // This clock stands still while the computer sleeps, the other one
                // doesn't.
                let ago = ago.max(since(mail, duty.asked_at_ms));
                if late || ago >= OWED_FOR {
                    return Late::Over;
                }
            }
            mail.sleep(BETWEEN_LATE_LOOKS);
        }
    }

    /// What an earlier run of the module left. It may have stopped right before
    /// Mail got the event. Without the mark that it did, Mail is opened only if it
    /// is known to have ended shortly after that.
    fn go_on(&self, connected: &Connected, duty: Duty) {
        let mail = &*connected.mail;
        let passed = since(mail, duty.asked_at_ms);
        let owed_for = if duty.event_sent {
            OWED_FOR
        } else {
            UNSURE_FOR
        };
        if passed >= owed_for {
            self.no_longer_owed(&duty);
            self.end(Ended::NotAllowed);
            let open = mail.runs(&duty.process);
            let outcome = if open { "not_quit" } else { "not_reopened" };
            Self::note(connected, outcome);
            return;
        }
        let first = QUIT_LIMIT.saturating_sub(passed);
        let asked = Asked {
            duty,
            ago: passed,
            at: mail.clock(),
            number: self.restarts.events.load(Ordering::Acquire),
        };
        let lock = mail.lock();
        let held = self.wait_for_others(mail, &lock, || true);
        self.after_quit(connected, held, &asked, first, ["module_stopped"; 2]);
    }

    /// Mail is closed. `outcome` describes the restart if it opens again.
    fn open_again(
        &self,
        connected: &Connected,
        held: Option<MutexGuard<'_, ()>>,
        duty: &Duty,
        outcome: &str,
    ) {
        let mail = &*connected.mail;
        self.restarts.ended_runs.fetch_add(1, Ordering::AcqRel);
        // The person or macOS may have opened it meanwhile.
        let open = || mail.running().is_some() || mail.open(&duty.process.app);
        if open() {
            self.no_longer_owed(duty);
            let answers = wait_until(mail, ANSWER_LIMIT, BETWEEN_LOOKS, || mail.answers());
            drop(held);
            if answers {
                self.end(Ended::Restarted);
                Self::note(connected, outcome);
            } else {
                self.end(Ended::Slow);
                Self::note(connected, "no_answer");
            }
            return;
        }
        drop(held);
        self.end(Ended::NotReopened);
        for pause in TRY_AGAIN {
            mail.sleep(pause);
            if open() {
                self.no_longer_owed(duty);
                Self::note(connected, "reopened_late");
                return;
            }
        }
        Self::note(connected, "not_reopened");
        // Once somebody else has opened Mail, it isn't ours to open any more,
        // also when they close it again.
        let mut last_try = Some(mail.clock());
        while since(mail, duty.asked_at_ms) < OWED_FOR && mail.running().is_none() {
            // What kept Mail from opening may be over once somebody is there, and
            // now they miss it.
            let somebody_there = |tried: &mut Duration| {
                let passed = mail.clock().saturating_sub(*tried);
                mail.idle().is_some_and(|idle| idle < passed)
            };
            if last_try.take_if(somebody_there).is_some() && mail.open(&duty.process.app) {
                self.no_longer_owed(duty);
                Self::note(connected, "reopened_late");
                return;
            }
            mail.sleep(BETWEEN_LOOKS_FOR_ANOTHER);
        }
        self.no_longer_owed(duty);
    }

    fn note(connected: &Connected, outcome: &str) {
        connected.activity.note(
            Who::module(None),
            Code::new("mail_restart"),
            Place::app("com.apple.mail"),
            Code::new(outcome),
        );
    }
}
